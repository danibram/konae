use super::*;
use konae_backup::database_log::ConfirmedHead;

pub(super) fn ids(path: &Path) -> Result<Vec<i64>> {
    let db = Connection::open(path)?;
    Ok(db
        .prepare("SELECT id FROM writes ORDER BY id")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn inline_point_survives_sweeps_snapshot_and_restart() -> Result<()> {
    let (client, bucket) = store()?;
    let folder = format!("apps/{}/data", Uuid::new_v4().simple());
    let repo = Repository::in_folder(
        client.clone(),
        bucket.clone(),
        &folder,
        Arc::new(CopyKey::derive("test")),
        LEASE,
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let root = Scratch::new()?;
    let mut writer = app_writer(&repo, &root).await?;
    let add = |tx: &rusqlite::Transaction<'_>, value: i64| {
        tx.execute("INSERT INTO writes VALUES (?)", [value])?;
        Ok(())
    };
    writer.write(|tx| add(tx, 1)).await?;
    let mut point = repo.capture_confirmed_head().await?;
    writer.write(|tx| add(tx, 2)).await?;
    let page = client
        .list_objects_v2()
        .bucket(&bucket)
        .prefix(format!("{folder}/segments/"))
        .send()
        .await?;
    assert!(page.contents().is_empty());
    let cold = root.0.join("replay.sqlite");
    repo.begin_recovery(&cold, HeadClaim::ReadOnly).await?;
    assert_eq!(ids(&cold)?, [1, 2]);

    repo.materialize_for_copy(&mut point).await?;
    let name = "2026-01-02T03-04-05.678Z";
    let saved = serde_json::to_value(&point)?;
    assert_eq!(saved["head"]["format"], 1);
    assert!(saved["head"].get("inline").is_none());
    repo.put_point(name, serde_json::to_vec(&point)?).await?;
    writer.write(|tx| add(tx, 3)).await?;
    writer.snapshot().await?;
    writer.write(|tx| add(tx, 4)).await?;
    let keep: ConfirmedHead = serde_json::from_slice(&repo.read_point(name).await?.unwrap())?;
    let unused = repo.put_source_object(b"orphan").await?;
    let mut roots = repo.roots(std::slice::from_ref(&keep)).await?;
    roots.keep_point(name);
    let first = repo
        .sweep(&roots, &Default::default(), Duration::ZERO, &owner)
        .await?;
    assert!(first.condemned.contains(&format!("sources/{unused}")));
    let second = repo
        .sweep(&roots, &first.condemned, Duration::ZERO, &owner)
        .await?;
    assert!(second.removed > 0);
    let inventory = repo.inventory_confirmed_head(&keep).await?;
    let restored = root.0.join("point.sqlite");
    repo.recover_confirmed_history(&inventory, &restored)
        .await?;
    assert_eq!(ids(&restored)?, [1]);
    let current = repo.capture_confirmed_head().await?;
    drop(writer);
    let mut recovery = repo
        .begin_recovery_after_lease(&root.0.join("restart.sqlite"))
        .await?;
    assert!(recovery.reuse_app_cut(|_, _| true)?.is_some());
    recovery.mark_app_cut_ready().await?;
    Database::open_recovered(recovery).await?.close().await?;
    let closed = repo.capture_confirmed_head().await?;
    let remote = serde_json::to_value(&closed)?;
    assert_eq!(remote["head"]["sequence"], 4);
    assert!(remote["head"]["inline"]["suffix"].is_string());
    assert_eq!(closed.contents()?, current.contents()?);
    let reopened = root.0.join("reopen.sqlite");
    repo.begin_recovery(&reopened, HeadClaim::ReadOnly).await?;
    assert_eq!(ids(&reopened)?, [1, 2, 3, 4]);
    Ok(())
}

pub(super) async fn app_writer(repo: &Repository, root: &Scratch) -> Result<Writer> {
    let original = root.0.join("seed.sqlite");
    seed(&original)?;
    let mut writer = Writer::create(repo.clone(), &original, &root.0.join("writer.sqlite")).await?;
    let stage = root.0.join("cut");
    std::fs::create_dir(&stage)?;
    let cut = repo
        .prepare_operation_payload(&stage, "test", Default::default())
        .await?;
    writer.publish_app_cut(cut).await?;
    Ok(writer)
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn inline_tail_requires_its_exact_external_predecessor_before_sweeping() -> Result<()> {
    check_missing_segment(false).await
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn old_inline_tail_cannot_hide_a_missing_middle_segment() -> Result<()> {
    check_missing_segment(true).await
}

async fn check_missing_segment(middle: bool) -> Result<()> {
    let (client, bucket) = store()?;
    let folder = format!("apps/{}/data", Uuid::new_v4().simple());
    let repo = Repository::in_folder(
        client.clone(),
        bucket.clone(),
        &folder,
        Arc::new(CopyKey::derive("test")),
        LEASE,
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let root = Scratch::new()?;
    let mut writer = app_writer(&repo, &root).await?;
    writer
        .write(|tx| {
            tx.execute_batch("CREATE TABLE payload AS SELECT randomblob(32768) AS bytes;")?;
            Ok(())
        })
        .await?;
    if middle {
        writer
            .write(|tx| {
                tx.execute("INSERT INTO writes VALUES(2)", [])?;
                Ok(())
            })
            .await?;
        // A copy left commit 2 in the bucket. The live chain extends that tail to commits 2-3.
        let mut old = repo.capture_confirmed_head().await?;
        repo.materialize_for_copy(&mut old).await?;
        writer
            .write(|tx| {
                tx.execute("INSERT INTO writes VALUES(3)", [])?;
                Ok(())
            })
            .await?;
        writer
            .write(|tx| {
                tx.execute("INSERT INTO payload VALUES(randomblob(32768))", [])?;
                Ok(())
            })
            .await?;
    }
    let mut cut = repo.capture_confirmed_head().await?;
    repo.materialize_for_copy(&mut cut).await?;
    let previous = repo.inventory_confirmed_head(&cut).await?;
    let missing = &previous.wal_segments[usize::from(middle)];
    if middle {
        assert_eq!((missing.first, missing.last), (2, 3));
        assert_eq!(previous.wal_segments.len(), 3);
    }
    let segment = &missing.object.key;
    writer
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES(1)", [])?;
            Ok(())
        })
        .await?;
    let unused = repo.put_source_object(b"orphan").await?;
    let roots = repo.roots(&[]).await?;
    let first = repo
        .sweep(&roots, &Default::default(), Duration::ZERO, &owner)
        .await?;
    assert!(first.condemned.contains(&format!("sources/{unused}")));
    client
        .delete_object()
        .bucket(&bucket)
        .key(format!("{folder}/{segment}"))
        .send()
        .await?;
    if !middle {
        client
            .put_object()
            .bucket(&bucket)
            .key(format!(
                "{folder}/segments/{:020}-{}",
                1,
                Uuid::new_v4().simple()
            ))
            .body(vec![0].into())
            .send()
            .await?;
    }
    let error = repo
        .sweep(&roots, &first.condemned, Duration::ZERO, &owner)
        .await
        .unwrap_err();
    assert!(error.to_string().contains(segment));
    client
        .head_object()
        .bucket(&bucket)
        .key(format!("{folder}/sources/{unused}"))
        .send()
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn sealing_a_closed_database_keeps_its_history_and_refuses_a_live_lease() -> Result<()> {
    for payload in [16, 262144] {
        let fault = Arc::new(LoseHeadResponse::default());
        let writes = Arc::new(AtomicU64::new(0));
        let (config, bucket) = s3_config()?;
        let repo = Repository::in_folder(
            Client::from_conf(config.interceptor(AfterPublish(fault.clone()))
                .interceptor(CountHeadWrites(writes.clone())).build()),
            bucket,
            &format!("apps/{}/data", Uuid::new_v4().simple()),
            Arc::new(CopyKey::derive("test")),
            Duration::from_secs(60),
        )?
        .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
        let root = Scratch::new()?;
        drop(app_writer(&repo, &root).await?);
        let mut recovery = repo.begin_recovery(&root.0.join("owner.sqlite"), HeadClaim::Startup).await?;
        assert!(recovery.reuse_app_cut(|_, _| true)?.is_some());
        recovery.mark_app_cut_ready().await?;
        let db = Database::open_recovered(recovery).await?;
        db.write(move |tx| {
            tx.execute_batch(&format!("INSERT INTO writes VALUES(1);
                CREATE TABLE payload AS SELECT randomblob({payload}) AS bytes;"))?;
            Ok(())
        }).await?;
        let live = serde_json::to_value(repo.capture_confirmed_head().await?)?;
        assert_eq!(live["head"]["inline"].get("prefix").is_some(), payload > 131072);
        let failure = repo.seal_tail().await.unwrap_err();
        assert_eq!(failure.to_string(), "Durable database already has a writer.");
        assert_eq!(serde_json::to_value(repo.capture_confirmed_head().await?)?, live);

        db.close().await?;
        let closed = repo.capture_confirmed_head().await?;
        let cache = konae_backup::database_log::CopyObjects::open(&root.0.join("copies"), "test", 0, false)?;
        let cached = repo.clone().with_copy_objects(Arc::new(cache));
        assert!(cached.seal_tail().await.is_err());
        assert_eq!(serde_json::to_value(repo.capture_confirmed_head().await?)?, serde_json::to_value(&closed)?);
        fault.arm.store(true, Ordering::Relaxed);
        repo.seal_tail().await?;
        assert!(fault.lost.load(Ordering::Relaxed));
        let before = writes.load(Ordering::Relaxed);
        repo.seal_tail().await?;
        assert_eq!(writes.load(Ordering::Relaxed), before, "a sealed head was written again");

        let sealed = repo.capture_confirmed_head().await?;
        assert_eq!(sealed.contents()?, closed.contents()?);
        let (sealed, closed) = (serde_json::to_value(&sealed)?, serde_json::to_value(&closed)?);
        assert_eq!(sealed["head"]["format"], 1);
        assert!(sealed["head"].get("inline").is_none());
        for field in ["owner", "node", "epoch", "until_ms"] {
            assert_eq!(sealed["head"][field], closed["head"][field], "sealing changed {field}");
        }
        let cold = root.0.join("cold.sqlite");
        repo.begin_recovery(&cold, HeadClaim::ReadOnly).await?;
        assert_eq!(ids(&cold)?, [1]);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn split_tail_survives_sweep_and_a_copy_survives_prefix_loss() -> Result<()> {
    let (client, bucket) = store()?;
    let folder = format!("apps/{}/data", Uuid::new_v4().simple());
    let repo = Repository::in_folder(
        client.clone(),
        bucket.clone(),
        &folder,
        Arc::new(CopyKey::derive("test")),
        LEASE,
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let root = Scratch::new()?;
    let mut writer = app_writer(&repo, &root).await?;
    writer
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO writes VALUES(1);
            CREATE TABLE payload AS SELECT randomblob(262144) AS bytes;",
            )?;
            Ok(())
        })
        .await?;
    let mut cut = repo.capture_confirmed_head().await?;
    let live = serde_json::to_value(&cut)?;
    let inline = &live["head"]["inline"];
    assert!(inline["suffix"].is_string());
    let key = inline["prefix"]["key"]
        .as_str()
        .context("Missing WAL prefix")?;
    assert_ne!(key, live["head"]["tail"]["object"]["key"]);
    repo.materialize_for_copy(&mut cut).await?;
    let inventory = repo.inventory_confirmed_head(&cut).await?;
    let unused = repo.put_source_object(b"orphan").await?;
    let roots = repo.roots(&[]).await?;
    let first = repo
        .sweep(&roots, &Default::default(), Duration::ZERO, &owner)
        .await?;
    assert!(first.condemned.contains(&format!("sources/{unused}")));
    assert!(
        repo.sweep(&roots, &first.condemned, Duration::ZERO, &owner)
            .await?
            .removed
            > 0
    );
    let cold = root.0.join("cold.sqlite");
    repo.begin_recovery(&cold, HeadClaim::ReadOnly).await?;
    assert_eq!(ids(&cold)?, [1]);
    let blob = |path: &Path| -> Result<Vec<u8>> {
        Ok(Connection::open(path)?.query_row("SELECT bytes FROM payload", [], |row| row.get(0))?)
    };
    let expected = blob(&root.0.join("writer.sqlite"))?;
    assert_eq!(blob(&cold)?, expected);
    client
        .delete_object()
        .bucket(&bucket)
        .key(format!("{folder}/{key}"))
        .send()
        .await?;
    assert!(repo.roots(&[]).await.is_err());
    let missing = root.0.join("missing.sqlite");
    assert!(
        repo.begin_recovery(&missing, HeadClaim::ReadOnly)
            .await
            .is_err()
    );
    assert!(!missing.exists());
    let restored = root.0.join("restored.sqlite");
    repo.recover_confirmed_history(&inventory, &restored)
        .await?;
    assert_eq!(blob(&restored)?, expected);
    Ok(())
}
