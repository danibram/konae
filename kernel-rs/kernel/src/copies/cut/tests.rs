use super::*;
use crate::file_store::{BoxFuture, FileStore, StoredObject};
use rusqlite::Connection;
use std::{ops::Range, sync::Arc};
use tokio::sync::Notify;

#[test]
fn cut_uses_private_blob_references_when_files_is_off() {
    let inventories = std::collections::BTreeMap::from([
        ("files".to_owned(), "file-index".to_owned()),
        ("private-test".to_owned(), "private-test".to_owned()),
    ]);
    let references = crate::modules::blob_references_with(
        Path::new("."),
        "app",
        &inventories,
        |provider, _, _| match provider {
            "file-index" => Ok(Vec::new()),
            "private-test" => Ok(vec![("00000000-0000-4000-8000-000000000002".into(), 9)]),
            _ => unreachable!(),
        },
).unwrap();
    assert!(!crate::modules::is_on(&crate::modules::defaults(), "files"));
    let files = attachments("app", b"[]", &std::collections::HashMap::new(), references).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].id, "00000000-0000-4000-8000-000000000002");
    assert_eq!(files[0].size, 9);
}

#[test]
fn confirmed_file_index_requires_the_blob_from_the_same_cut() -> Result<()> {
    use konae_backup::database_log::ConfirmedAppCutFile;

    let scratch = crate::temporary::TemporaryDirectory::create(&std::env::temp_dir(), "konae-copy-files-")?;
    let app = "file_fixture";
    let id = uuid::Uuid::new_v4().to_string();
    let digest = "a".repeat(64);
    let bytes = serde_json::to_vec(&serde_json::json!([{"id":id, "size":9, "sha256":digest}]))?;
    let directory = layout::files(&scratch.0, app);
    fs::create_dir_all(&directory)?;
    fs::write(directory.join("index.json"), &bytes)?;
    let index = ConfirmedAppCutFile {
        path: format!("apps/{app}/data/files/index.json"),
        size: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(&bytes)),
        blocks: Vec::new(),
    };
    let mut blob = ConfirmedAppCutFile {
        path: format!("apps/{app}/data/files/{id}.blob"),
        size: 9,
        sha256: "b".repeat(64),
        blocks: Vec::new(),
    };
    assert!(checked_cut_files(&scratch.0, app, &[index.clone()]).err().unwrap().to_string().contains("missing"));
    assert!(checked_cut_files(&scratch.0, app, &[index.clone(), blob.clone()]).err().unwrap().to_string().contains("SHA-256"));
    blob.sha256 = digest.clone();
    let files = checked_cut_files(&scratch.0, app, &[index, blob])?;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].digest, digest);
    assert!(!files[0].legacy);
    Ok(())
}

#[test]
fn durable_pin_refuses_a_catalog_change_or_import_started_after_preparation() -> Result<()> {
    let scratch = crate::temporary::TemporaryDirectory::create(&std::env::temp_dir(), "konae-copy-pin-")?;
    let app = "durable_fixture";
    let state = AppState::for_test(&scratch.0);
    state.app_recovery.mark_dormant(app);
    let db = Connection::open(crate::installation::database::path(&scratch.0))?;
    db.execute_batch(
        "CREATE TABLE installation_storage_apps(app_id TEXT PRIMARY KEY NOT NULL);
         INSERT INTO installation_storage_apps VALUES('durable_fixture');
         CREATE TABLE installation_app_imports(app_id TEXT PRIMARY KEY, pending TEXT NOT NULL);",
    )?;
    let cut = DurableCut {
        drafts: Default::default(),
        apps: durable_bindings(&db, vec![app.into()])?,
        files: Vec::new(),
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    cut.verify(&state, deadline)?;
    db.execute("INSERT INTO installation_app_imports VALUES(?1,'{}')", [app])?;
    assert!(cut.verify(&state, deadline).unwrap_err().to_string().contains("pending cross-store import"));
    db.execute("DELETE FROM installation_app_imports", [])?;
    db.execute("INSERT INTO installation_storage_apps VALUES('new_app')", [])?;
    assert!(cut.verify(&state, deadline).unwrap_err().to_string().contains("confirmed app catalog changed"));
    Ok(())
}

#[tokio::test]
async fn confirmed_app_history_refuses_a_pending_cross_store_import() -> Result<()> {
    use crate::app_recovery::StorageConfig;
    use crate::file_store::S3Settings;
    use konae_backup::CopyKey;

    let scratch = crate::temporary::TemporaryDirectory::create(
        &std::env::temp_dir(),
        ".konae-pending-copy-",
    )?;
    let root = scratch.0.join("live");
    fs::create_dir_all(&root)?;
    let database = Connection::open(root.join("konae.sqlite"))?;
    database.execute_batch(
        "CREATE TABLE installation_app_imports(app_id TEXT PRIMARY KEY, pending TEXT NOT NULL);
         INSERT INTO installation_app_imports VALUES('pending_fixture','{}');",
    )?;
    drop(database);
    let state = AppState::for_test(&root);
    state.app_recovery.mark_dormant("pending_fixture");
    let storage = StorageConfig {
        bootstrap: false,
        s3: S3Settings {
            endpoint: "http://127.0.0.1:9000".into(),
            region: "us-east-1".into(),
            path_style: true,
            bucket: "unused".into(),
            access_key: "unused".into(),
            secret_key: "unused".into(),
        },
        key: Arc::new(CopyKey::derive("pending copy fixture secret")),
        copy_objects: None,
    };
    let failure = confirmed_app_histories_with_storage(&state, "pending_fixture", &storage)
        .await
        .err()
        .context("The copy accepted a pending cross-store import.")?;
    assert!(failure.to_string().contains("pending cross-store import"));
    Ok(())
}

struct Fixture {
    root: PathBuf,
    state: AppState,
    file: String,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("cut-{}", uuid::Uuid::new_v4()));
        let live = root.join("live");
        let app = layout::folder(&live, "app");
        for dir in ["app", "dist", "data/files"] {
            fs::create_dir_all(app.join(dir)).unwrap();
        }
        fs::write(app.join("app/code"), "draft one").unwrap();
        fs::write(app.join("dist/index.html"), "release one").unwrap();
        let file = uuid::Uuid::new_v4().to_string();
        fs::write(app.join(format!("data/files/{file}.blob")), b"old").unwrap();
        fs::write(app.join("data/files/index.json"), serde_json::json!([{"id": file, "size": 3}]).to_string()).unwrap();
        for (path, mode) in [
            (live.join("calls.sqlite"), "DELETE"),
            (app.join("data/database.sqlite"), "WAL"),
        ] {
            Connection::open(path)
.unwrap().execute_batch(&format!("PRAGMA journal_mode={mode}; CREATE TABLE seq(n); INSERT INTO seq VALUES(1)")).unwrap();
        }
        fs::create_dir_all(root.join("stage/apps")).unwrap();
        Self {
            root,
            state: AppState::for_test(&live),
            file,
        }
    }

    fn stage(&self) -> PathBuf {
        self.root.join("stage")
    }

    fn released(&self) {
        assert!(self.state.copies.operations.try_write().is_ok());
        assert!(self.state.copies.generations.try_read().is_ok());
        for path in [
            self.state.data_root.clone(),
            layout::apps(&self.state.data_root),
        ] {
            File::open(&path).unwrap().try_lock().unwrap_or_else(|error| panic!("Copy left {} locked: {error}", path.display()));
        }
        let writer = Connection::open(layout::database(&self.state.data_root, "app")).unwrap();
        writer.busy_timeout(Duration::ZERO).unwrap();
        let busy: i64 = writer.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0)).unwrap();
        assert_eq!(busy, 0);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn seq(path: PathBuf) -> i64 {
    Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row("SELECT n FROM seq", [], |r| r.get(0))
        .unwrap()
}

#[tokio::test]
async fn common_cut_keeps_wal_rollback_journal_and_reused_file_id() {
    let f = Fixture::new();
    let stage = f.stage();
    let app = layout::folder(&f.state.data_root, "app");
    let before: i64 = 1;
    let writer = Connection::open(app.join("data/database.sqlite")).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE; UPDATE seq SET n=2").unwrap();
    let views = pin(
        &f.state,
        &stage,
        &HashMap::new(),
        u64::MAX,
        32,
        None,
        &stage,
        vec![],
        None,
        false,
        PAUSE,
).await.unwrap().unwrap();
    assert!(f.state.copies.operations.try_read().is_ok());
    assert!(f.state.copies.generations.try_read().is_err());
    assert!(File::open(layout::apps(&f.state.data_root)).unwrap().try_lock_shared().is_err());
    writer.execute_batch("COMMIT").unwrap();
    Connection::open(f.state.data_root.join("calls.sqlite")).unwrap().execute("UPDATE seq SET n=2", []).unwrap();
    let blob = app.join(format!("data/files/{}.blob", f.file));
    fs::remove_file(&blob).unwrap();
    fs::write(blob, "new").unwrap();
    for (path, text) in [
        ("app/code", "draft two"),
        ("dist/index.html", "release two"),
        ("data/files/index.json", "[]"),
    ] {
        fs::write(app.join(path), text).unwrap();
    }
    views.write(&stage).await.unwrap();
    f.released();
    let before_app = layout::folder(&stage, "app");
    assert_eq!(seq(before_app.join("data/database.sqlite")), before);
    assert_eq!(seq(stage.join("calls.sqlite")), before);
    assert_eq!(fs::read_to_string(before_app.join(format!("data/files/{}.blob", f.file))).unwrap(), "old");
    assert_eq!(fs::read_to_string(before_app.join("app/code")).unwrap(), "draft one");
    assert_eq!(fs::read_to_string(before_app.join("dist/index.html")).unwrap(), "release one");
    assert!(fs::read_to_string(before_app.join("data/files/index.json")).unwrap().contains(&f.file));
    assert!(!layout::identity(&f.state.data_root, "app").exists());
}

#[tokio::test]
async fn common_cut_releases_partial_inventory_on_space_and_reader_limits() {
    for (bytes, readers, diagnostic) in [(u64::MAX, 1, "reader limit"), (1, 32, "staging space")] {
        let f = Fixture::new();
        let error = pin(
            &f.state,
            &f.stage(),
            &HashMap::new(),
            bytes,
            readers,
            None,
            &f.stage(),
            vec![],
            None,
            false,
            PAUSE,
).await.err().unwrap();
        assert!(error.to_string().contains(diagnostic), "{error}");
        f.released();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_durable_head_reads_leave_admission_open() -> Result<()> {
    use crate::file_store::{S3Settings, S3Store, s3_client, tests::fake_s3_with_metrics};
    use konae_backup::{CopyKey, database_log::{Database, Repository}};

    let mut f = Fixture::new();
    let (endpoint, metrics) = fake_s3_with_metrics().await;
    let settings = S3Settings {
        endpoint,
        bucket: "copy".into(),
        region: "us-east-1".into(),
        access_key: "test".into(),
        secret_key: "test".into(),
        path_style: true,
    };
    let client = s3_client(&settings);
    let repository = Repository::new(
        client.clone(),
        settings.bucket.clone(),
        "app",
        Arc::new(CopyKey::derive("synthetic secret for copy cut tests")),
        Duration::from_secs(30),
    )?;
    let database = layout::database(&f.state.data_root, "app");
    let seed = f.root.join("seed.sqlite");
    fs::rename(&database, &seed)?;
    let durable = Database::create(repository.clone(), seed, database.clone()).await?;
    // A fresh lease no longer reads the head. This case still has to prove that a
    // head read inside the margin does not hold writer admission.
    durable.set_read_margin_for_test(Duration::from_secs(30));
    f.state.app_recovery.install_database("app".into(), database, repository, durable)?;
    let store = S3Store::new(settings.clone());
    let blob = format!("{}.blob", f.file);
    let local_file = layout::files(&f.state.data_root, "app").join(&blob);
    store.put("app", &f.file, &local_file).await?;
    fs::remove_file(local_file)?;
    f.state.files.store = Arc::new(store);
    metrics.delay_durable_head_reads(MAX_WRITER_PAUSE + Duration::from_millis(100));

    let worker = tokio::spawn({
        let (state, staging) = (f.state.clone(), f.stage());
        async move { stage(&state, &staging, &HashMap::new(), &mut SourceCache::default(), false).await } });
    tokio::time::timeout(Duration::from_secs(5), metrics.wait_for_delayed_head()).await?;
    f.released();
    let permission = f.state.copies.operations.try_read()?;
    Connection::open(f.state.data_root.join("calls.sqlite"))?.execute("UPDATE seq SET n=2", [])?;
    drop(permission);
    worker.await??;
    // The write admitted during the slow app-head check lands before the
    // common cut takes its installation snapshot, so the copy includes it.
    assert_eq!(seq(f.stage().join("calls.sqlite")), 2);
    assert_eq!(seq(layout::database(&f.stage(), "app")), 1);
    assert_eq!(fs::read(layout::files(&f.stage(), "app").join(blob))?, b"old");
    f.released();

    metrics.delay_durable_head_reads(Duration::ZERO);
    client.delete_object().bucket(&settings.bucket).key("sqlite-wal/v1/app/head").send().await?;
    let destination = f.root.join("copies");
    f.state.copy_s3 = Some((client.clone(), settings.bucket.clone()));
    let targets = [
        super::super::Target::Directory(destination.clone()),
        super::super::Target::S3 { prefix: super::super::S3_PREFIX.into() },
    ];
    let error = super::super::run_copy(&f.state, &targets).await.unwrap_err();
    assert!(error.to_string().contains("Durable database head is missing."), "{error:#}");
    assert!(!destination.exists());
    let objects = client.list_objects_v2().bucket(&settings.bucket).prefix(super::super::S3_PREFIX).send().await?;
    assert!(objects.contents().is_empty());
    f.released();
    Ok(())
}

struct DelayedObject {
    opened: Notify,
    release: Notify,
}

impl FileStore for DelayedObject {
    fn kind(&self) -> &'static str {
        "unversioned-test"
    }
    fn get<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: Option<Range<u64>>,
    ) -> BoxFuture<'a, Result<Option<Blob>>> {
        Box::pin(async {
            self.opened.notify_one();
            self.release.notified().await;
            Ok(Some(Blob {
                length: 3,
                reader: Box::pin(&b"old"[..]),
            }))
        })
    }
    fn put<'a>(&'a self, _: &'a str, _: &'a str, _: &'a Path) -> BoxFuture<'a, Result<()>> {
        unreachable!()
    }
    fn delete<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<()>> {
        unreachable!()
    }
    fn objects<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Vec<StoredObject>>> {
        unreachable!()
    }
    fn deployments(&self) -> BoxFuture<'_, Result<Vec<String>>> {
        unreachable!()
    }
}

#[tokio::test]
async fn slow_remote_get_leaves_admission_open_and_the_cut_includes_the_write() {
    let mut f = Fixture::new();
    let slow = Arc::new(DelayedObject { opened: Notify::new(), release: Notify::new(), });
    f.state.files.store = slow.clone();
    let worker = tokio::spawn({
        let (state, staging) = (f.state.clone(), f.stage());
        async move {
            stage(&state, &staging, &HashMap::new(), &mut SourceCache::default(), false).await } });
    slow.opened.notified().await;
    let permission = f.state.copies.operations.try_read().unwrap();
    Connection::open(layout::database(&f.state.data_root, "app")).unwrap().execute("UPDATE seq SET n=2", []).unwrap();
    drop(permission);
    slow.release.notify_one();
    worker.await.unwrap().unwrap();
    assert_eq!(seq(layout::database(&f.stage(), "app")), 2);
    assert_eq!(fs::read(layout::files(&f.stage(), "app").join(format!("{}.blob", f.file))).unwrap(), b"old");
    f.released();
}

#[tokio::test]
async fn a_replaced_index_discards_the_remote_preparation_and_retries() {
    let mut f = Fixture::new();
    let slow = Arc::new(DelayedObject { opened: Notify::new(), release: Notify::new(), });
    f.state.files.store = slow.clone();
    let worker = tokio::spawn({
        let (state, staging) = (f.state.clone(), f.stage());
        async move {
            stage(&state, &staging, &HashMap::new(), &mut SourceCache::default(), false).await } });
    slow.opened.notified().await;
    let permission = f.state.copies.operations.try_read().unwrap();
    let index = layout::files(&f.state.data_root, "app").join("index.json");
    // Even a byte-for-byte rewrite publishes a new index generation.
    crate::write_atomic(&index, &fs::read(&index).unwrap()).await.unwrap();
    drop(permission);
    slow.release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), slow.opened.notified()).await.unwrap();
    let permission = f.state.copies.operations.try_read().unwrap();
    fs::remove_file(index).unwrap();
    drop(permission);
    slow.release.notify_one();
    let (_, files) = worker.await.unwrap().unwrap();
    assert!(files.is_empty());
    assert!(!layout::files(&f.stage(), "app").exists());
    f.released();
}

#[tokio::test]
async fn abort_while_preparing_remote_files_leaves_admission_open() {
    let mut f = Fixture::new();
    let slow = Arc::new(DelayedObject { opened: Notify::new(), release: Notify::new(), });
    f.state.files.store = slow.clone();
    let worker = tokio::spawn({
        let (state, staging) = (f.state.clone(), f.stage());
        async move {
            stage(&state, &staging, &HashMap::new(), &mut SourceCache::default(), false).await } });
    slow.opened.notified().await;
    worker.abort();
    assert!(worker.await.err().unwrap().is_cancelled());
    f.released();
}

#[tokio::test]
async fn common_cut_timeout_and_abort_reopen_admission_in_drain() {
    for abort in [false, true] {
        let f = Fixture::new();
        let admitted = f.state.copies.operations.read().await;
        let start = Instant::now();
        let worker = tokio::spawn({
            let (state, stage) = (f.state.clone(), f.stage());
            async move {
                pin(
                    &state,
                    &stage,
                    &HashMap::new(),
                    u64::MAX,
                    32,
                    None,
                    &stage,
                    vec![],
                    None,
                    false,
                    PAUSE,
).await } });
        while f.state.copies.operations.try_read().is_ok() {
            tokio::task::yield_now().await;
        }
        if abort {
            worker.abort();
            assert!(worker.await.err().unwrap().is_cancelled());
        } else {
            let error = worker.await.unwrap().err().unwrap();
            assert!(error.to_string().contains("draining"), "{error}");
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        drop(admitted);
        f.released();
    }
}

#[tokio::test]
#[ignore = "requires an exclusive empty MinIO bucket through with-minio"]
async fn common_cut_minio_reuses_an_id_with_and_without_bucket_versions() {
    use crate::file_store::{S3Settings, S3Store};
    use aws_sdk_s3::types::{BucketVersioningStatus, VersioningConfiguration};
    let settings =
        S3Settings::files(&|name| std::env::var(name.replacen("KONAE_", "KONAE_TEST_", 1)).ok())
.unwrap().expect("Run with-minio to supply the disposable bucket and credentials.");
    assert!(settings.endpoint.starts_with("http://127.0.0.1:"));
    let client = crate::file_store::s3_client(&settings);
    let bucket = &settings.bucket;
    assert!(client.list_objects_v2().bucket(bucket).max_keys(1).send().await.unwrap().contents().is_empty());
    assert!(client.get_bucket_versioning().bucket(bucket).send().await.unwrap().status().is_none());
    for versioned in [false, true] {
        if versioned {
            client
                .put_bucket_versioning()
                .bucket(bucket)
.versioning_configuration(VersioningConfiguration::builder().status(BucketVersioningStatus::Enabled).build()).send().await.unwrap();
        }
        let mut f = Fixture::new();
        let stage = f.stage();
        let store = Arc::new(S3Store::new(settings.clone()));
        let path = layout::files(&f.state.data_root, "app").join(format!("{}.blob", f.file));
        store.put("app", &f.file, &path).await.unwrap();
        f.state.files.store = store.clone();
        let prepared = Prepared::read(&f.state, &stage, &HashMap::new(), u64::MAX, &SourceCache::default()).await.unwrap();
        let views = pin(
            &f.state,
            &stage,
            &HashMap::new(),
            u64::MAX,
            32,
            Some(prepared),
            &stage,
            vec![],
            None,
            false,
            PAUSE,
).await.unwrap().unwrap();
        store.delete("app", &f.file).await.unwrap();
        fs::write(&path, b"new").unwrap();
        store.put("app", &f.file, &path).await.unwrap();
        let saved = views.write(&stage).await.unwrap();
        assert_eq!(saved[0].version.is_some(), versioned);
        let mut cache = SourceCache::default();
        cache.keep(&stage, saved).unwrap();
        let next_stage = f.root.join("next");
        fs::create_dir_all(layout::apps(&next_stage)).unwrap();
        let (_, files) = super::stage(&f.state, &next_stage, &HashMap::new(), &mut cache, false).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(fs::read(layout::files(&next_stage, "app").join(format!("{}.blob", f.file))).unwrap(), b"new");
        assert_eq!(fs::read(layout::files(&stage, "app").join(format!("{}.blob", f.file))).unwrap(), b"old");
        cache.keep(&next_stage, files).unwrap();
        let repeat_stage = f.root.join("repeat");
        fs::create_dir_all(layout::apps(&repeat_stage)).unwrap();
        let (_, repeated) = super::stage(&f.state, &repeat_stage, &HashMap::new(), &mut cache, false).await.unwrap();
        assert_eq!(repeated.len(), 1);
        let repeated_path = layout::files(&repeat_stage, "app").join(format!("{}.blob", f.file));
        assert_eq!(fs::read(&repeated_path).unwrap(), b"new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let previous_path = layout::files(&next_stage, "app").join(format!("{}.blob", f.file));
            let reused = fs::metadata(previous_path).unwrap().ino() == fs::metadata(repeated_path).unwrap().ino();
            assert_eq!(reused, versioned);
        }
        f.released();
    }
}

#[tokio::test]
#[ignore = "requires an exclusive empty MinIO bucket through with-minio"]
async fn confirmed_app_histories_pin_four_heads_without_local_sqlite_or_sibling_pause() -> Result<()> {
    use crate::app_recovery::{StorageConfig, auxiliary::{self, Kind}};
    use crate::file_store::{FileStore, S3Settings, S3Store, s3_client};
    use konae_backup::{CopyKey, database_log::Database};

    let settings = S3Settings::files(&|name| {
        std::env::var(name.replacen("KONAE_", "KONAE_TEST_", 1)).ok()
    })?.context("MinIO test credentials are unavailable.")?;
    let storage = StorageConfig {
        bootstrap: false,
        s3: settings,
        key: Arc::new(CopyKey::derive("per-app confirmed history test secret")),
        copy_objects: None,
    };
    let scratch = crate::temporary::TemporaryDirectory::create(
        &std::env::temp_dir(),
        ".konae-app-history-minio-",
    )?;
    let root = scratch.0.clone();
    let live = root.join("live");
    fs::create_dir_all(&live)?;
    let source_repository = storage.repository(crate::app_recovery::storage::INSTALLATION_ID)?;
    let draft = source_repository.put_source_object(b"draft source fixture").await?;
    let released = source_repository.put_source_object(b"released build fixture").await?;
    let installation = Connection::open(live.join("konae.sqlite"))?;
    installation.execute_batch(
        "CREATE TABLE source_versions(project TEXT, kind TEXT, reference TEXT, PRIMARY KEY(project,kind));
         CREATE TABLE installation_storage_apps(app_id TEXT PRIMARY KEY NOT NULL);
         CREATE TABLE installation_storage_pending_apps(app_id TEXT PRIMARY KEY NOT NULL);
         INSERT INTO installation_storage_apps VALUES('history_fixture');",
    )?;
    installation.execute(
        "INSERT INTO source_versions VALUES (?1,'draft',?2), (?1,'released',?3)",
        rusqlite::params!["history_fixture", draft, released],
    )?;
    drop(installation);
    let mut state = AppState::for_test(&live);
    let file_store = Arc::new(S3Store::new(storage.s3.clone()));
    state.files.store = file_store.clone();
    let app = "history_fixture";
    state.app_recovery.mark_dormant(app);
    let sibling = "history_sibling";
    fs::create_dir_all(layout::folder(&live, app))?;
    let file_id = uuid::Uuid::new_v4().to_string();
    let file_bytes = b"private FileStore S3 fixture";
    let file_digest = hex::encode(Sha256::digest(file_bytes));
    let file_owner = "owner-history-fixture";
    let file_index = serde_json::to_vec(&[serde_json::json!({
        "id": file_id,
        "size": file_bytes.len(),
        "sha256": file_digest,
        "visibility": "private",
        "ownerId": file_owner,
    })])?;
    fs::create_dir_all(layout::files(&live, app))?;
    fs::write(layout::files(&live, app).join("index.json"), &file_index)?;
    let blob_path = root.join("private-attachment.blob");
    fs::write(&blob_path, file_bytes)?;
    file_store.put(app, &file_id, &blob_path).await?;
    let mut databases = std::collections::HashMap::new();
    let mut identities = vec![app.to_owned()];
    identities.extend([
        auxiliary::identity(app, Kind::Identity)?,
        auxiliary::identity(app, Kind::Usage)?,
        auxiliary::identity(app, Kind::Secrets)?,
    ]);
    identities.push(sibling.to_owned());
    for identity in identities {
        let seed = root.join(format!("{identity}.seed.sqlite"));
        let connection = Connection::open(&seed)?;
        connection.execute_batch(
            "CREATE TABLE writes(id INTEGER PRIMARY KEY); CREATE TABLE payload(value BLOB); INSERT INTO payload VALUES(zeroblob(33554432));",
        )?;
        drop(connection);
        let repository = storage.app_repository(&live, &identity)?;
        let database_path = root.join(format!("{identity}.sqlite"));
        let database = if identity == app {
            let published = root.join("published-cut");
            let app_folder = layout::folder(&published, app);
            fs::create_dir_all(app_folder.join("app"))?;
            fs::create_dir_all(app_folder.join("dist"))?;
            fs::create_dir_all(layout::files(&published, app))?;
            fs::write(app_folder.join("app/index.html"), b"published app")?;
            fs::write(app_folder.join("dist/index.html"), b"verified build")?;
            fs::write(layout::files(&published, app).join("index.json"), &file_index)?;
            fs::write(layout::files(&published, app).join(format!("{file_id}.blob")), file_bytes)?;
            let permissions = "c".repeat(64);
            let prepared = repository.prepare_app_cut(
                &published,
                serde_json::json!({
                    "appId": app,
                    "artifactVersion": "fixture-build-1",
                    "publishedRevision": 1,
                    "permissionsSha256": permissions,
                }),
                1,
                &permissions,
            ).await?;
            Database::create_with_app_cut(repository, seed, database_path, prepared).await?
        } else {
            Database::create(repository, seed, database_path).await?
        };
        databases.insert(identity, database);
    }
    let sibling_database = databases.remove(sibling).context("Sibling writer was not created.")?;

    let selected = state.app_lifecycle.acquire(
        app,
        || async { Ok(false) },
        || async { Ok(()) },
    ).await?;
    let capture = tokio::spawn({
        let state = state.clone();
        let storage = storage.clone();
        async move { confirmed_app_histories_with_storage(&state, app, &storage).await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!capture.is_finished(), "the copy should be waiting for the selected app's active handle");

    let sibling_handle = state.app_lifecycle.acquire(
        sibling,
        || async { Ok(false) },
        || async { Ok(()) },
    ).await?;
    tokio::time::timeout(Duration::from_secs(5), sibling_database.write(|tx| {
        tx.execute("INSERT INTO writes VALUES (1)", [])?;
        Ok(())
    })).await??;
    drop(sibling_handle);
    assert!(!capture.is_finished(), "a sibling write must not wait for the app copy");

    drop(selected);
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(!capture.is_finished(), "the immutable object validation should still be in progress");
    let sibling_handle = state.app_lifecycle.acquire(
        sibling,
        || async { Ok(false) },
        || async { Ok(()) },
    ).await?;
    tokio::time::timeout(Duration::from_secs(5), sibling_database.write(|tx| {
        tx.execute("INSERT INTO writes VALUES (2)", [])?;
        Ok(())
    })).await??;
    drop(sibling_handle);
    assert!(!capture.is_finished(), "a sibling commit should finish while history objects are verified");
    let histories = tokio::time::timeout(Duration::from_secs(10), capture).await??;
    let histories = histories?;
    let fingerprint = histories.fingerprint()?;
    let mut reordered = histories.databases.clone();
    reordered.reverse();
    assert_eq!(
        fingerprint,
        super::ConfirmedAppHistorySet {
            databases: reordered,
            repositories: Vec::new(),
            source_repository: None,
            sources: histories.sources.clone(),
        }
        .fingerprint()?
    );
    assert_eq!(histories.databases.len(), 4);
    assert_eq!(histories.sources.as_ref().map(|sources| (
        sources.draft.as_str(), sources.released.as_str(),
    )), Some((draft.as_str(), released.as_str())));
    assert_eq!(
        histories.databases.iter().map(|(_, history)| history.sequence).collect::<Vec<_>>(),
        vec![0, 0, 0, 0],
    );
    let main_history = histories.databases.iter()
        .find(|(identity, _)| identity == app)
        .map(|(_, history)| history)
        .context("Main app history was not captured.")?;
    let app_cut = main_history.app_cut.as_ref().context("Published app cut was not captured.")?;
    assert_eq!(app_cut.reference.published_revision, 1);
    assert!(app_cut.files.iter().any(|file| {
        file.path == "apps/history_fixture/dist/index.html"
            && file.size == b"verified build".len() as u64
    }));
    assert!(
        histories.databases.iter().flat_map(|(_, history)| history.objects())
            .all(|object| object.encryption_scope.starts_with("sqlite-wal/v1/")),
    );
    let portable = root.join("portable-stage");
    let mut budget = 1;
    let overflow = histories.persist(&portable, app, &mut budget).await.unwrap_err();
    assert!(overflow.to_string().contains("Insufficient staging space"));
    assert!(!layout::folder(&portable, app).exists());
    let mut budget = u64::MAX;
    histories.persist(&portable, app, &mut budget).await?;
    assert_eq!(
        fs::read(layout::folder(&portable, app).join("dist/index.html"))?,
        b"verified build"
    );
    assert!(layout::folder(&portable, app)
        .join(".konae/copy-v3-durable-history.json")
        .is_file());
    let metadata = layout::folder(&portable, app).join(".konae/copy-v3-durable-history.json");
    let mut earlier: super::PortableAppHistory = serde_json::from_slice(&fs::read(&metadata)?)?;
    let identity = &mut earlier.databases[0];
    for (key, relative) in &mut identity.objects {
        let moved = format!(".konae/durable/{}/{}/{key}.envelope", identity.identity, identity.history.fingerprint());
        let target = layout::folder(&portable, app).join(&moved);
        fs::create_dir_all(target.parent().unwrap())?;
        fs::rename(layout::folder(&portable, app).join(&*relative), target)?;
        *relative = moved;
    }
    fs::write(&metadata, serde_json::to_vec(&earlier)?)?;
    let mut restore_storage = storage.clone();
    restore_storage.s3.bucket = format!("restore-{}", uuid::Uuid::new_v4().simple());
    let restore_client = s3_client(&restore_storage.s3);
    restore_client.create_bucket().bucket(&restore_storage.s3.bucket).send().await?;
    let portable_history: super::PortableAppHistory = serde_json::from_slice(&fs::read(
        layout::folder(&portable, app).join(".konae/copy-v3-durable-history.json"),
    )?)?;
    let partial = portable_history.databases.first().context("Portable history has no databases.")?;
    let partial_objects = partial.history.objects();
    let partial_object = partial_objects.first().context("Portable history has no objects.")?;
    let partial_path = partial.objects.get(&partial_object.key).context("Partial object path is missing.")?;
    let partial_ciphertext = fs::read(layout::folder(&portable, app).join(partial_path))?;
    restore_storage
        .app_repository(&portable, &partial.identity)?
        .restore_confirmed_ciphertext(partial_object, &partial_ciphertext)
        .await?;
    let partial_source = portable_history.sources.as_ref().context("Portable history has no sources.")?;
    let draft_bytes = fs::read(
        layout::folder(&portable, app).join(
            partial_source.objects.get(&draft).context("Portable draft object is missing.")?,
        ),
    )?;
    assert_eq!(
        restore_storage.repository(crate::app_recovery::storage::INSTALLATION_ID)?
            .put_source_object(&draft_bytes).await?,
        draft
    );
    crate::copies::restore_portable_app_history(
        &portable,
        app,
        &restore_storage,
        &draft,
        &released,
    )
    .await?;
    assert_eq!(
        restore_storage.repository(crate::app_recovery::storage::INSTALLATION_ID)?
            .read_source_object(&released).await?,
        b"released build fixture"
    );
    let restored = Connection::open(layout::database(&portable, app))?;
    let payload: i64 = restored.query_row("SELECT length(value) FROM payload", [], |row| row.get(0))?;
    assert_eq!(payload, 33_554_432);
    for kind in [Kind::Identity, Kind::Usage, Kind::Secrets] {
        let path = auxiliary::path(&portable, app, kind)?;
        assert!(path.is_file(), "durable restore omitted the {:?} database", kind);
        let auxiliary = Connection::open(path)?;
        let payload: i64 = auxiliary.query_row("SELECT length(value) FROM payload", [], |row| row.get(0))?;
        assert_eq!(payload, 33_554_432, "durable restore changed {:?} rows", kind);
    }
    assert_eq!(
        fs::read(layout::folder(&portable, app).join("dist/index.html"))?,
        b"verified build"
    );
    assert!(!layout::folder(&portable, app)
        .join(".konae/copy-v3-durable-history.json")
        .exists());
    fs::remove_dir_all(layout::folder(&live, app))?;
    file_store.delete(app, &file_id).await?;
    state.app_recovery.mark_dormant(app);
    let draft_folder = layout::folder(&live, "draft_fixture");
    fs::create_dir_all(draft_folder.join("data"))?;
    fs::write(draft_folder.join("data/database.sqlite"), "broken local draft database")?;
    let active_stage = root.join("active-run-copy-stage");
    let (_cut_at, checked_files) = stage_with_storage(
        &state,
        &active_stage,
        &HashMap::new(),
        &mut SourceCache::default(),
        Some(storage.clone()),
        false,
    )
    .await?;
    assert_eq!(checked_files.len(), 1);
    assert_eq!(checked_files[0].size, file_bytes.len() as u64);
    assert_eq!(checked_files[0].digest, file_digest);
    assert_eq!(
        fs::read(layout::files(&active_stage, app).join(format!("{file_id}.blob")))?,
        file_bytes
    );
    assert!(layout::folder(&active_stage, app)
        .join(".konae/copy-v3-durable-history.json")
        .is_file());
    assert!(!layout::database(&active_stage, app).exists());
    assert!(!layout::folder(&live, app).exists(), "copy opened the dormant app");
    assert!(!layout::folder(&active_stage, "draft_fixture").exists(), "copy picked up an unenrolled local draft");
    for kind in [Kind::Identity, Kind::Usage, Kind::Secrets] {
        assert!(
            !auxiliary::path(&live, app, kind)?.exists(),
            "copy opened a local {:?} SQLite file",
            kind,
        );
    }

    // Publish the staged portable history through the signed v3 point format,
    // then resolve and restore the exact app point named by its installation
    // manifest.
    let copy_key = Arc::new(crate::copies::CopyKey::derive("per-app confirmed history test secret"));
    let mut copy_status = crate::copies::CopyStatus::default();
    copy_status.key = Some(copy_key.clone());
    state.copies = Arc::new(copy_status);
    state.copy_s3 = Some((s3_client(&storage.s3), storage.s3.bucket.clone()));
    let target = crate::copies::Target::BlocksS3 {
        prefix: format!("copies-v3/{}/", uuid::Uuid::new_v4().simple()),
    };
    let manifest = crate::copies::Manifest::capture(&active_stage, crate::now_ms())
        .context("Could not capture the active signed installation manifest.")?;
    let copy_id = manifest.copy_id.clone();
    let signed = crate::copies::StagedCopy {
        manifest,
        legacy_blobs: std::collections::HashMap::new(),
        checked_files,
    };
    crate::copies::blocks::interrupt_before_installation_point_once();
    let interrupted = crate::copies::blocks::publish(&state, &target, &active_stage, &signed)
        .await
        .unwrap_err();
    assert!(
        format!("{interrupted:#}").contains("Injected split publication interruption"),
        "{interrupted:#}"
    );
    let source = crate::copies::blocks::source(
        &target,
        state.copy_client(),
        state.copy_bucket(),
    )?;
    let repository_id = crate::copies::blocks::source_identity(&source)
        .context("Published v3 source has no identity.")?;
    assert!(
        crate::copies::blocks::app_point_for_installation(
            &source,
            repository_id,
            copy_key.as_ref(),
            &copy_id,
            state.installation.as_ref(),
            app,
        )
        .await
        .is_err(),
        "an interrupted publication exposed an unsigned installation point"
    );
    crate::copies::blocks::publish(&state, &target, &active_stage, &signed)
        .await
        .context("Could not resume and publish the signed split app and installation points.")?;
    let app_reference = crate::copies::blocks::app_point_for_installation(
        &source,
        repository_id,
        copy_key.as_ref(),
        &copy_id,
        state.installation.as_ref(),
        app,
    )
    .await
    .context("Could not resolve the exact app point from the signed installation point.")?;
    let complete = root.join("complete-restore");
    let full = crate::copies::blocks::restore(
        &source, repository_id, Some(copy_key.as_ref()), Some(&copy_id), &state.installation, &complete,
    ).await?;
    crate::copies::validation::check_materialized(&complete, &full.files)?;
    crate::copies::portable::restore(&complete, &full.files, Some(&storage)).await?;
    assert!(layout::database(&complete, app).is_file());
    for kind in [Kind::Identity, Kind::Usage, Kind::Secrets] {
        assert!(auxiliary::path(&complete, app, kind)?.is_file());
    }
    let signed_restore = root.join("signed-point-restore");
    let app_source = crate::copies::blocks::child_source(&source, &format!("apps/{app}"));
    let signed_inventory = crate::copies::blocks::restore_app_point(
        &app_source,
        repository_id,
        copy_key.as_ref(),
        app,
        &app_reference.point,
        &signed_restore,
    )
    .await
    .context("Could not restore the exact signed app point from MinIO.")?;
    crate::copies::validation::check_materialized(&signed_restore, &signed_inventory.files)?;
    crate::copies::restore_portable_app_history(
        &signed_restore,
        app,
        &storage,
        &app_reference.source_draft,
        &app_reference.source_released,
    )
    .await
    .context("Could not restore the portable durable histories and sources.")?;
    assert_eq!(
        fs::read(layout::folder(&signed_restore, app).join("dist/index.html"))?,
        b"verified build"
    );
    assert_eq!(
        fs::read(layout::files(&signed_restore, app).join(format!("{file_id}.blob")))?,
        file_bytes
    );
    let restored_index: serde_json::Value = serde_json::from_slice(&fs::read(
        layout::files(&signed_restore, app).join("index.json"),
    )?)?;
    assert_eq!(restored_index[0]["id"], file_id);
    assert_eq!(restored_index[0]["sha256"], file_digest);
    assert_eq!(restored_index[0]["size"], file_bytes.len() as u64);
    assert_eq!(restored_index[0]["visibility"], "private");
    assert_eq!(restored_index[0]["ownerId"], file_owner);
    let restored_build = layout::folder(&signed_restore, app).join("dist/index.html");
    let expected_build = signed_inventory.files.iter().find(|file| {
        file.path == format!("apps/{app}/dist/index.html")
    }).context("Signed app point omitted its build file.")?;
    assert_eq!(crate::copies::checksum_file(&restored_build)?, (expected_build.size, expected_build.sha256.clone()));
    assert_eq!(
        storage.repository(crate::app_recovery::storage::INSTALLATION_ID)?
            .read_source_object(&app_reference.source_draft).await?,
        b"draft source fixture"
    );
    assert_eq!(
        storage.repository(crate::app_recovery::storage::INSTALLATION_ID)?
            .read_source_object(&app_reference.source_released).await?,
        b"released build fixture"
    );
    let signed_business = Connection::open(layout::database(&signed_restore, app))?;
    assert_eq!(
        signed_business.query_row("SELECT length(value) FROM payload", [], |row| row.get::<_, i64>(0))?,
        33_554_432,
    );
    for kind in [Kind::Identity, Kind::Usage, Kind::Secrets] {
        let signed_auxiliary = Connection::open(auxiliary::path(&signed_restore, app, kind)?)?;
        assert_eq!(
            signed_auxiliary.query_row("SELECT length(value) FROM payload", [], |row| row.get::<_, i64>(0))?,
            33_554_432,
            "signed app restore changed {:?} rows",
            kind,
        );
    }
    assert_eq!(fs::read_dir(layout::apps(&signed_restore))?.count(), 1);
    assert!(!layout::folder(&signed_restore, sibling).exists());
    drop(databases);
    drop(sibling_database);
    Ok(())
}

#[cfg(unix)]
#[test]
fn common_cut_releases_readers_after_os_descriptor_exhaustion() {
    const CHILD: &str = "KONAE_DESCRIPTOR_TEST_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("copies::cut::tests::common_cut_releases_readers_after_os_descriptor_exhaustion")
.arg("--exact").env(CHILD, "1").status().unwrap();
        assert!(status.success());
        return;
    }
    let f = Fixture::new();
    let files = layout::files(&f.state.data_root, "app");
    let index: Vec<_> = (0..80).map(|_| { let id = uuid::Uuid::new_v4().to_string();
            fs::write(files.join(format!("{id}.blob")), []).unwrap();
            serde_json::json!({"id":id, "size":0}) }).collect();
    fs::write(files.join("index.json"), serde_json::to_vec(&index).unwrap()).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let limit = libc::rlimit { rlim_cur: 48, rlim_max: 48, };
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) }, 0);
    rt.block_on(async {
        let error = pin(
            &f.state,
            &f.stage(),
            &HashMap::new(),
            u64::MAX,
            512,
            None,
            &f.stage(),
            vec![],
            None,
            false,
            PAUSE,
).await.err().unwrap();
        assert_eq!(error.downcast_ref::<std::io::Error>().and_then(|e| e.raw_os_error()), Some(libc::EMFILE), "{error:?}");
        f.released();
    });
}
