use super::*;
use aws_smithy_runtime_api::client::{
    http::{HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn},
    orchestrator::{HttpRequest, HttpResponse},
    result::ConnectorError,
};
use std::{collections::HashMap, fs, sync::Mutex};

// In-process transport for the exact same SDK requests used by the MinIO case.
#[derive(Clone, Debug, Default)]
struct Objects {
    store: Arc<Mutex<HashMap<String, (String, Vec<u8>)>>>,
    app_data: Arc<Mutex<Vec<String>>>,
}

impl HttpConnector for Objects {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let objects = self.clone();
        HttpConnectorFuture::new(async move {
            let path = request.uri().split('?').next().unwrap().to_string();
            if path.contains("/app-data/") {
                objects.app_data.lock().unwrap().push(request.method().to_owned());
            }
            let mut store = objects.store.lock().unwrap();
            let (status, etag, body) = match request.method() {
                "GET" => match store.get(&path) {
                    Some((tag, body)) => (200, tag.clone(), body.clone()),
                    None => (404, String::new(), vec![]),
                },
                "HEAD" => match store.get(&path) {
                    Some((tag, _)) => (200, tag.clone(), vec![]),
                    None => (404, String::new(), vec![]),
                },
                "PUT" => {
                    let current = store.get(&path).map(|(tag, _)| tag.as_str());
                    if request.headers().get("if-match") != current {
                        (412, String::new(), vec![])
                    } else {
                        let tag = format!("\"{}\"", Uuid::new_v4());
                        store.insert(
                            path,
                            (tag.clone(), request.body().bytes().unwrap().to_vec()),
                        );
                        (200, tag, vec![])
                    }
                }
                method => panic!("unexpected {method}"),
            };
            let mut response = HttpResponse::new(status.try_into().unwrap(), body.into());
            response.headers_mut().insert("etag", etag);
            Ok(response)
        })
    }
}

#[derive(Debug, Default, Clone)]
struct HistoryReads(Arc<AtomicU64>);

impl Intercept for HistoryReads {
    fn name(&self) -> &'static str {
        "count downloads of SQLite history"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        let request = context.request();
        if request.method() == "GET" && !request.uri().split('?').next().unwrap().ends_with("/head")
        {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

fn offline_config(transport: impl HttpConnector + Clone + 'static) -> aws_sdk_s3::config::Builder {
    aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::new("test", "test", None, None, "test"))
        .http_client(http_client_fn(move |_, _| {
            SharedHttpConnector::new(transport.clone())
        }))
}

#[tokio::test]
async fn repeated_app_blocks_need_one_download_per_run_in_each_pass() -> Result<()> {
    for open in [Repository::new, Repository::in_folder] {
        for (pattern, uploads, runs) in [(&[42u8; 16][..], 1, 1), (&[1, 2, 1][..], 2, 3)] {
            let objects = Objects::default();
            let requests = || std::mem::take(&mut *objects.app_data.lock().unwrap());
            let repo = open(
                Client::from_conf(offline_config(objects.clone()).build()),
                "test-bucket".into(),
                "published",
                Arc::new(CopyKey::derive("test")),
                Duration::from_secs(60),
            )?;
            let root = Scratch::new()?;
            let image = root.0.join("seed.sqlite");
            seed(&image)?;
            let stage = root.0.join("stage");
            fs::create_dir(&stage)?;
            let content: Vec<_> = pattern.iter().map(|&byte| vec![byte; 65536]).collect();
            for (i, bytes) in content.iter().enumerate() {
                fs::write(stage.join(format!("asset-{i}")), bytes)?;
            }
            let cut = repo.prepare_operation_payload(&stage, "test", Default::default()).await?;
            assert_eq!(requests(), vec!["PUT"; uploads]);
            let _lease = repo.create_with_app_cut(&image, cut).await?;
            assert!(requests().is_empty());
            let history = repo.confirmed_history().await?;
            let inventory = requests();
            let target = root.0.join("restored");
            repo.materialize_confirmed_app_cut(&history, &target).await?;
            let restore = requests();
            for (i, bytes) in content.iter().enumerate() {
                assert_eq!(fs::read(target.join(format!("asset-{i}")))?, *bytes);
            }
            assert_eq!(inventory, vec!["GET"; runs]);
            assert_eq!(restore, vec!["GET"; 2 * runs]);
            objects.store.lock().unwrap().retain(|key, _| !key.contains("/app-data/"));
            assert!(repo.confirmed_history().await.is_err());
            assert_eq!(requests(), ["GET"]);
        }
    }
    Ok(())
}

#[tokio::test]
async fn verified_cache_offline() -> Result<()> {
    let objects = Objects::default();
    let config = offline_config(objects.clone());
    exercise(config.clone(), "test-bucket".into()).await?;
    let repo = Repository::new(
        Client::from_conf(config.build()),
        "test-bucket".into(),
        "published",
        Arc::new(CopyKey::derive("test")),
        Duration::from_secs(60),
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let root = Scratch::new()?;
    let path = root.0.join("main.sqlite");
    let original = root.0.join("original.sqlite");
    seed(&original)?;
    let cut = root.0.join("cut");
    fs::create_dir(&cut)?;
    fs::write(cut.join("rule"), b"verified")?;
    let prepared = repo
        .prepare_operation_payload(&cut, "test", Default::default())
        .await?;
    let db = Database::create_with_app_cut(repo.clone(), original, path.clone(), prepared).await?;
    let cached = root.0.join("cache");
    fs::create_dir(&cached)?;
    db.close_for_cache().await?.unwrap().stage(&cached)?;
    let mut cold = repo.begin_recovery(&root.0.join("cold.sqlite"), HeadClaim::ReadOnly).await?;
    assert!(cold.reuse_app_cut(|_, _| false)?.is_none());
    assert!(cold.mark_app_cut_ready().await.is_err());
    let repaired = root.0.join("repaired");
    cold.materialize_app_cut_using(&repaired, |_| {
        konae_backup::database_log::AppCutSource::Candidate(b"modified")
    }).await?;
    assert_eq!(fs::read(repaired.join("rule"))?, b"verified");
    cold.mark_app_cut_ready().await?;
    let mut recovery = repo.begin_cached_recovery(&path, &cached).await?;
    assert!(recovery.reuse_app_cut(|_, _| false)?.is_none());
    assert!(recovery.mark_app_cut_ready().await.is_err());
    let package = recovery.reuse_app_cut(|package, _| {
        package.files.len() == 1
            && package.files[0].path == "rule"
            && package.files[0].sha256 == konae_backup::checksum_file(&cut.join("rule")).unwrap().1
    })?;
    assert!(package.is_some());
    recovery.mark_app_cut_ready().await?;
    fs::remove_file(cached.join("receipt"))?;
    Database::open_recovered(recovery)
        .await?
        .close_for_cache()
        .await?
        .unwrap()
        .stage(&cached)?;
    objects.store.lock().unwrap().clear();
    assert!(repo.begin_cached_recovery(&path, &cached).await.is_err());
    assert!(!path.exists());
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable loopback MinIO bucket"]
async fn verified_cache_minio() -> Result<()> {
    let (config, bucket) = s3_config()?;
    exercise(config, bucket).await
}

async fn exercise(config: aws_sdk_s3::config::Builder, bucket: String) -> Result<()> {
    let reads = HistoryReads::default();
    let repo = Repository::new(
        Client::from_conf(config.interceptor(reads.clone()).build()),
        bucket,
        &Uuid::new_v4().simple().to_string(),
        Arc::new(CopyKey::derive("test")),
        Duration::from_secs(60),
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let root = Scratch::new()?;
    let original = root.0.join("seed.sqlite");
    seed(&original)?;
    let path = root.0.join("live.sqlite");
    let db = Database::create(repo.clone(), original, path.clone()).await?;
    db.write(|tx| {
        tx.execute("INSERT INTO writes VALUES(1)", [])?;
        Ok(())
    })
    .await?;
    let cached = root.0.join("cached");
    fs::create_dir(&cached)?;
    db.close_for_cache()
        .await?
        .context("no writer receipt")?
        .stage(&cached)?;
    assert!(!path.exists());
    reads.0.store(0, Ordering::Relaxed);
    let recovery = repo.begin_cached_recovery(&path, &cached).await?;
    assert_eq!(reads.0.load(Ordering::Relaxed), 0);
    let reader = Database::open_recovered(recovery).await?;
    fs::remove_file(cached.join("receipt"))?;
    reader
        .close_for_cache()
        .await?
        .context("no reader receipt")?
        .stage(&cached)?;
    let writer = repo
        .begin_recovery(&root.0.join("other.sqlite"), HeadClaim::ReadOnly)
        .await?;
    let writer = Database::open_recovered(writer).await?;
    writer
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES(2)", [])?;
            Ok(())
        })
        .await?;
    writer.close().await?;
    reads.0.store(0, Ordering::Relaxed);
    let recovery = repo.begin_cached_recovery(&path, &cached).await?;
    assert_eq!(
        reads.0.load(Ordering::Relaxed),
        1,
        "only the new WAL segment"
    );
    let sum = || -> Result<i64> {
        Ok(Connection::open(&path)?
            .query_row("SELECT SUM(id) FROM writes", [], |row| row.get(0))?)
    };
    assert_eq!(sum()?, 3);
    fs::remove_file(cached.join("receipt"))?;
    Database::open_recovered(recovery)
        .await?
        .close_for_cache()
        .await?
        .unwrap()
        .stage(&cached)?;
    // A perfectly valid local SQLite edit must fail the authenticated hash.
    Connection::open(cached.join("image.sqlite"))?.execute("DELETE FROM writes", [])?;
    reads.0.store(0, Ordering::Relaxed);
    let recovery = repo.begin_cached_recovery(&path, &cached).await?;
    assert!(reads.0.load(Ordering::Relaxed) >= 4);
    assert_eq!(sum()?, 3);
    fs::remove_dir_all(&cached)?;
    fs::create_dir(&cached)?;
    Database::open_recovered(recovery)
        .await?
        .close_for_cache()
        .await?
        .unwrap()
        .stage(&cached)?;
    let writer = repo
        .begin_recovery(&root.0.join("snapshot.sqlite"), HeadClaim::ReadOnly)
        .await?;
    let writer = Database::open_recovered(writer).await?;
    writer
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES(3)", [])?;
            Ok(())
        })
        .await?;
    writer.snapshot().await?;
    writer.close().await?;
    reads.0.store(0, Ordering::Relaxed);
    let recovery = repo.begin_cached_recovery(&path, &cached).await?;
    assert!(
        reads.0.load(Ordering::Relaxed) >= 2,
        "a new snapshot requires full recovery"
    );
    assert_eq!(sum()?, 6);
    Database::open_recovered(recovery).await?.close().await?;
    Ok(())
}

#[tokio::test]
async fn cached_inline_prefix() -> Result<()> {
    for open in [Repository::new, Repository::in_folder] {
        exercise_inline_prefix(open).await?;
    }
    Ok(())
}

async fn exercise_inline_prefix(open: OpenRepository) -> Result<()> {
    let objects = Objects::default();
    let config = offline_config(objects.clone());
    let reads = HistoryReads::default();
    let repo = open(
        Client::from_conf(config.interceptor(reads.clone()).build()),
        "test-bucket".into(),
        &Uuid::new_v4().simple().to_string(),
        Arc::new(CopyKey::derive("test")),
        Duration::from_secs(60),
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let root = Scratch::new()?;
    let original = root.0.join("seed.sqlite");
    seed(&original)?;
    let cut = root.0.join("cut");
    fs::create_dir(&cut)?;
    let prepared = repo
        .prepare_operation_payload(&cut, "test", Default::default())
        .await?;
    let path = root.0.join("live.sqlite");
    let writer = Database::create_with_app_cut(repo.clone(), original, path, prepared).await?;
    writer.write(|tx| {
        tx.execute("INSERT INTO writes VALUES(1)", [])?;
        Ok(())
    })
    .await?;
    assert!(!objects.store.lock().unwrap().keys().any(|key| key.contains("/segments/")));
    let cached = root.0.join("cached");
    fs::create_dir(&cached)?;
    let path = root.0.join("cached-reader.sqlite");
    let mut reader = repo.begin_recovery(&path, HeadClaim::ReadOnly).await?;
    assert!(reader.reuse_app_cut(|_, _| true)?.is_some());
    reader.mark_app_cut_ready().await?;
    Database::open_recovered(reader).await?.close_for_cache().await?.unwrap().stage(&cached)?;

    for id in 2..=3 {
        writer
            .write(move |tx| {
                tx.execute("INSERT INTO writes VALUES(?)", [id])?;
                if id == 3 {
                    tx.execute_batch("CREATE TABLE payload AS SELECT randomblob(32768) AS bytes;")?;
                }
                Ok(())
            })
            .await?;
        reads.0.store(0, Ordering::Relaxed);
        let mut recovery = repo.begin_cached_recovery(&path, &cached).await?;
        assert_eq!(reads.0.load(Ordering::Relaxed), if id == 2 { 1 } else { 2 });
        assert!(recovery.reuse_app_cut(|_, _| true)?.is_some());
        recovery.mark_app_cut_ready().await?;
        let rows: i64 =
            Connection::open(&path)?
                .query_row("SELECT COUNT(*) FROM writes", [], |row| row.get(0))?;
        assert_eq!(rows, id);
        fs::remove_file(cached.join("receipt"))?;
        Database::open_recovered(recovery)
            .await?
            .close_for_cache()
            .await?
            .unwrap()
            .stage(&cached)?;
    }
    writer.write(|tx| {
        tx.execute("INSERT INTO writes VALUES(4)", [])?;
        Ok(())
    }).await?;
    writer.close().await?;
    let closed = repo.capture_confirmed_head().await?;
    let head = &serde_json::to_value(&closed)?["head"];
    assert_eq!(head["sequence"], 4);
    assert!(head["inline"]["suffix"].is_string());
    reads.0.store(0, Ordering::Relaxed);
    repo.begin_cached_recovery(&path, &cached).await?;
    assert_eq!(reads.0.load(Ordering::Relaxed), 1);
    let count = Connection::open(&path)?
        .query_row("SELECT COUNT(*) FROM writes", [], |row| row.get::<_, u64>(0))?;
    assert_eq!(count, 4);
    Ok(())
}

#[tokio::test]
async fn small_commits_roll_over_without_a_split_prefix() -> Result<()> {
    let objects = Objects::default();
    let repo = Repository::in_folder(
        Client::from_conf(offline_config(objects.clone()).build()),
        "test-bucket".into(),
        &Uuid::new_v4().simple().to_string(),
        Arc::new(CopyKey::derive("test")),
        Duration::from_secs(60),
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let root = Scratch::new()?;
    let original = root.0.join("seed.sqlite");
    seed(&original)?;
    let cut = root.0.join("cut");
    fs::create_dir(&cut)?;
    let prepared = repo
        .prepare_operation_payload(&cut, "test", Default::default())
        .await?;
    let path = root.0.join("live.sqlite");
    let writer = Database::create_with_app_cut(repo.clone(), original, path, prepared).await?;
    for id in 1..=40 {
        writer.write(move |tx| {
            tx.execute("INSERT INTO writes VALUES(?)", [id])?;
            Ok(())
        }).await?;
        let captured = serde_json::to_value(repo.capture_confirmed_head().await?)?;
        let tail = &captured["head"]["inline"];
        assert!(tail["suffix"].is_string());
        assert!(tail.get("prefix").is_none());
    }
    assert!(objects.store.lock().unwrap().keys().any(|key| key.contains("/segments/")));
    writer.close().await?;
    let cold = root.0.join("cold.sqlite");
    repo.begin_recovery(&cold, HeadClaim::ReadOnly).await?;
    let count = Connection::open(&cold)?
        .query_row("SELECT COUNT(*) FROM writes", [], |row| row.get::<_, u64>(0))?;
    assert_eq!(count, 40);
    Ok(())
}

#[derive(Clone, Debug, Default)]
struct SlowSegments {
    objects: Objects,
    slow: Arc<AtomicBool>,
    lose: Arc<Mutex<Option<&'static str>>>,
    calls: Arc<Mutex<Vec<String>>>,
}

impl HttpConnector for SlowSegments {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let transport = self.clone();
        HttpConnectorFuture::new(async move {
            let path = request.uri().split('?').next().unwrap();
            let method = request.method().to_owned();
            let kind = if path.contains("/segments/") {
                "segment"
            } else if path.ends_with("/head") {
                "head"
            } else {
                "other"
            };
            if kind == "segment" && transport.slow.load(Ordering::Relaxed) {
                let seconds = if method == "GET" { 20 } else { 9 };
                tokio::time::sleep(Duration::from_secs(seconds)).await;
            }
            let response = transport.objects.call(request).await?;
            transport.calls.lock().unwrap().push(format!("{method} {kind}"));
            let mut lose = transport.lose.lock().unwrap();
            if method == "PUT" && response.status().is_success() && *lose == Some(kind) {
                *lose = None;
                return Err(ConnectorError::io("Lost the successful reply.".into()));
            }
            Ok(response)
        })
    }
}

async fn writer_after_split_commit(transport: &SlowSegments, root: &Scratch) -> Result<(Repository, Writer)> {
    let config = offline_config(transport.clone())
        .stalled_stream_protection(aws_sdk_s3::config::StalledStreamProtectionConfig::disabled());
    let repo = Repository::in_folder(
        Client::from_conf(config.build()),
        "test-bucket".into(),
        &Uuid::new_v4().simple().to_string(),
        Arc::new(CopyKey::derive("test")),
        Duration::from_secs(15),
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let mut writer = super::inline::app_writer(&repo, root).await?;
    writer.write(|tx| {
        tx.execute_batch("INSERT INTO writes VALUES(1);
            CREATE TABLE payload AS SELECT randomblob(262144) AS bytes;")?;
        Ok(())
    }).await?;
    let captured = serde_json::to_value(repo.capture_confirmed_head().await?)?;
    assert!(captured["head"]["inline"]["prefix"].is_object());
    transport.calls.lock().unwrap().clear();
    transport.slow.store(true, Ordering::Relaxed);
    Ok((repo, writer))
}

#[tokio::test(start_paused = true)]
async fn a_small_commit_after_a_split_one_keeps_its_lease_during_slow_transfers() -> Result<()> {
    for lost in [None, Some("segment"), Some("head")] {
        let transport = SlowSegments::default();
        let root = Scratch::new()?;
        let (repo, mut writer) = writer_after_split_commit(&transport, &root).await?;
        *transport.lose.lock().unwrap() = lost;
        writer.write(|tx| {
            tx.execute("INSERT INTO writes VALUES(2)", [])?;
            Ok(())
        }).await.with_context(|| format!("The small commit failed with lost reply {lost:?}."))?;
        assert!(transport.lose.lock().unwrap().is_none(), "no reply was lost");
        let calls = std::mem::take(&mut *transport.calls.lock().unwrap());
        if lost.is_none() {
            let count = |call: &str| calls.iter().filter(|seen| *seen == call).count();
            assert_eq!((count("GET segment"), count("PUT segment")), (1, 1), "{calls:?}");
            assert_eq!((count("GET head"), count("PUT head")), (0, 4), "{calls:?}");
        }

        writer.write(|tx| {
            tx.execute("INSERT INTO writes VALUES(3)", [])?;
            Ok(())
        }).await?;
        assert_eq!(*transport.calls.lock().unwrap(), ["PUT head"]);

        transport.slow.store(false, Ordering::Relaxed);
        let cold = root.0.join("cold.sqlite");
        repo.begin_recovery(&cold, HeadClaim::ReadOnly).await?;
        let db = Connection::open(&cold)?;
        assert_eq!(super::inline::ids(&cold)?, [1, 2, 3]);
        let bytes: i64 = db.query_row("SELECT length(bytes) FROM payload", [], |row| row.get(0))?;
        assert_eq!(bytes, 262144);
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_slow_transfer_cannot_renew_over_a_successor() -> Result<()> {
    let transport = SlowSegments::default();
    let root = Scratch::new()?;
    let (repo, mut writer) = writer_after_split_commit(&transport, &root).await?;
    let (written, successor) = tokio::join!(
        writer.write(|tx| {
            tx.execute("INSERT INTO writes VALUES(2)", [])?;
            Ok(())
        }),
        async {
            tokio::time::sleep(Duration::from_secs(10)).await;
            repo.claim_at_startup().await
        },
    );
    let failure = written.unwrap_err();
    assert!(failure.to_string().contains("replaced"), "{failure:#}");
    let mut successor = successor?;
    repo.verify_lease(&mut successor).await?;
    assert_eq!(successor.sequence(), 1);
    Ok(())
}
