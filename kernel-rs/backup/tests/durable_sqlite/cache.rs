use super::*;
use aws_smithy_runtime_api::client::{
    http::{HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn},
    orchestrator::{HttpRequest, HttpResponse},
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

fn offline_config(transport: Objects) -> aws_sdk_s3::config::Builder {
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
