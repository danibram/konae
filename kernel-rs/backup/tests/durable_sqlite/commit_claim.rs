use super::*;
use std::sync::Mutex;

const WINDOW: Duration = Duration::from_secs(60);
const SHORT_LEASE: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, Default)]
struct Requests {
    seen: Arc<Mutex<Vec<String>>>,
    stalls: Arc<Mutex<Option<&'static str>>>,
}

impl Requests {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }

    fn stop_the_process_past_its_lease_at(&self, request: &'static str) {
        *self.stalls.lock().unwrap() = Some(request);
    }
}

impl Intercept for Requests {
    fn name(&self) -> &'static str {
        "record durable database requests"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        let request = context.request();
        let path = request.uri().split('?').next().unwrap_or_default();
        let object = if path.ends_with("/head") {
            "head"
        } else if path.contains("/segments/") {
            "segment"
        } else {
            "other"
        };
        let request = format!("{} {object}", request.method());
        let stalls = self.stalls.lock().unwrap().take_if(|stalled| *stalled == request).is_some();
        self.seen.lock().unwrap().push(request);
        if stalls {
            std::thread::sleep(SHORT_LEASE + Duration::from_millis(100));
        }
        Ok(())
    }
}

struct Lab {
    root: Scratch,
    writer: Writer,
    requests: Requests,
    lost_reply: Arc<LoseHeadResponse>,
    folder: String,
}

fn volume(client: Client, bucket: String, folder: &str) -> Result<Repository> {
    Repository::in_folder(client, bucket, folder, Arc::new(CopyKey::derive("test")), SHORT_LEASE)?
        .for_app_volume(Some(Uuid::new_v4()), WINDOW)
}

async fn open(repository: Repository, image: &Path) -> Result<Database> {
    let mut recovery = repository.begin_recovery(image, HeadClaim::WhenFree).await?;
    assert!(recovery.reuse_app_cut(|_, _| true)?.is_some());
    recovery.mark_app_cut_ready().await?;
    Database::open_recovered(recovery).await
}

async fn insert(database: &Database, id: i64) -> Result<()> {
    database
        .write(move |tx| {
            tx.execute("INSERT INTO writes VALUES(?1)", [id])?;
            Ok(())
        })
        .await?;
    Ok(())
}

impl Lab {
    async fn expired() -> Result<Self> {
        let requests = Requests::default();
        let lost_reply = Arc::new(LoseHeadResponse::default());
        let (config, bucket) = s3_config()?;
        let client = Client::from_conf(
            config.interceptor(requests.clone()).interceptor(AfterPublish(lost_reply.clone())).build(),
        );
        let folder = format!("apps/{}/data", Uuid::new_v4().simple());
        let root = Scratch::new()?;
        let writer = inline::app_writer(&volume(client, bucket, &folder)?, &root).await?;
        let mut lab = Self { root, writer, requests, lost_reply, folder };
        lab.commit("INSERT INTO writes VALUES(1)").await?;
        lab.expire().await;
        Ok(lab)
    }

    async fn expire(&self) {
        tokio::time::sleep(SHORT_LEASE + Duration::from_millis(100)).await;
        self.requests.take();
    }

    fn execute(&self, sql: &str) -> Result<u32> {
        external_connection(&self.root.0.join("writer.sqlite"))?.execute_batch(sql)?;
        Ok(EXTERNAL_COMMIT_FRAMES.get())
    }

    async fn commit(&mut self, sql: &str) -> Result<()> {
        self.writer.begin_external_commit().await?;
        let frames = self.execute(sql)?;
        self.writer.confirm_external_commit(frames, None).await?;
        self.writer.cancel_external_commit()
    }

    fn another_volume(&self) -> Result<Repository> {
        let (client, bucket) = store()?;
        volume(client, bucket, &self.folder)
    }

    async fn epoch(&self) -> Result<u64> {
        let head = serde_json::to_value(self.another_volume()?.capture_confirmed_head().await?)?;
        head["head"]["epoch"].as_u64().context("The head has no epoch.")
    }

    async fn confirmed(&self) -> Result<Vec<i64>> {
        let image = self.root.0.join(format!("{}.sqlite", Uuid::new_v4()));
        self.another_volume()?.begin_recovery(&image, HeadClaim::ReadOnly).await?;
        inline::ids(&image)
    }
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_small_commit_claims_or_renews_its_lease_in_the_same_put() -> Result<()> {
    let mut lab = Lab::expired().await?;
    let before = lab.epoch().await?;
    lab.commit("INSERT INTO writes VALUES(2)").await?;
    assert_eq!(lab.requests.take(), ["PUT head"], "claiming an expired lease took another request");
    assert_eq!(lab.epoch().await?, before + 1);
    assert!(lab.another_volume()?.claim().await.is_err(), "the commit published no lease");

    tokio::time::sleep(SHORT_LEASE * 2 / 3).await;
    lab.commit("INSERT INTO writes VALUES(3)").await?;
    assert_eq!(lab.requests.take(), ["PUT head"], "renewing a lease past its half took another request");
    assert_eq!(lab.confirmed().await?, [1, 2, 3]);

    lab.expire().await;
    lab.lost_reply.arm.store(true, Ordering::Relaxed);
    lab.commit("INSERT INTO writes VALUES(4)").await?;
    assert_eq!(lab.requests.take(), ["PUT head", "GET head"], "a lost reply was not read back once");
    assert_eq!(lab.confirmed().await?, [1, 2, 3, 4]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_large_commit_claims_its_lease_before_it_uploads_a_segment() -> Result<()> {
    let mut lab = Lab::expired().await?;
    lab.commit(
        "BEGIN; INSERT INTO writes VALUES(2); CREATE TABLE payload AS SELECT randomblob(262144) AS bytes; COMMIT;",
    )
    .await?;
    let requests = lab.requests.take();
    assert_eq!(requests.first().map(String::as_str), Some("PUT head"), "{requests:?}");
    assert_eq!(requests.last().map(String::as_str), Some("PUT head"), "{requests:?}");
    assert!(
        requests[1..requests.len() - 1].iter().all(|request| request == "PUT segment") && requests.len() > 2,
        "{requests:?}"
    );
    assert_eq!(lab.confirmed().await?, [1, 2]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_transaction_without_changes_leaves_an_expired_lease_free() -> Result<()> {
    let mut lab = Lab::expired().await?;
    lab.writer.begin_external_commit().await?;
    assert_eq!(lab.writer.confirm_external_commit(0, None).await?, 1);
    lab.writer.cancel_external_commit()?;
    assert_eq!(lab.requests.take(), Vec::<String>::new());
    lab.another_volume()?.claim().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_takeover_before_or_during_the_transaction_refuses_the_late_commit() -> Result<()> {
    let small = "INSERT INTO writes VALUES(2)";
    let large = "CREATE TABLE payload AS SELECT randomblob(262144) AS bytes";
    for (late, taken_before) in [(small, true), (small, false), (large, true), (large, false)] {
        let mut lab = Lab::expired().await?;
        let mut frames = 0;
        if !taken_before {
            lab.writer.begin_external_commit().await?;
            frames = lab.execute(late)?;
        }
        let successor = open(lab.another_volume()?, &lab.root.0.join("successor.sqlite")).await?;
        insert(&successor, 99).await?;
        if taken_before {
            lab.writer.begin_external_commit().await?;
            frames = lab.execute(late)?;
        }
        lab.requests.take();

        assert!(lab.writer.confirm_external_commit(frames, None).await.is_err());
        assert!(!lab.requests.take().contains(&"PUT segment".to_owned()), "the replaced writer uploaded a segment");
        let refused = lab.writer.read(|_| Ok(())).unwrap_err().to_string();
        assert!(refused.contains("needs recovery"), "the replaced writer still serves its unconfirmed row: {refused}");
        assert_eq!(lab.confirmed().await?, [1, 99]);
        insert(&successor, 100).await?;
        assert_eq!(lab.confirmed().await?, [1, 99, 100]);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_delayed_claiming_put_and_its_recovery_agree_on_one_history() -> Result<()> {
    for lands_before_recovery in [true, false] {
        let lab = Lab::expired().await?;
        let delay = Arc::new(DelayRenewal::default());
        let (config, bucket) = s3_config()?;
        let client = Client::from_conf(config.interceptor(HoldHeadWrites(delay.clone())).build());
        let path = lab.root.0.join("delayed.sqlite");
        let database = open(volume(client.clone(), bucket.clone(), &lab.folder)?, &path).await?;
        insert(&database, 2).await?;
        lab.expire().await;
        let expired = lab.epoch().await?;

        delay.armed.store(true, Ordering::Release);
        let guard = database.begin_external_commit().await?;
        external_connection(&path)?.execute_batch("INSERT INTO writes VALUES(3)")?;
        assert!(guard.confirm_commits(vec![EXTERNAL_COMMIT_FRAMES.get()]).await.is_err());
        guard.finish();
        assert!(database.read(|_| Ok(())).await.is_err(), "an unconfirmed row was served");
        let (etag, head) = delay.first.get().context("missing delayed commit")?;
        let late = client
            .put_object()
            .bucket(bucket)
            .key(format!("{}/head", lab.folder))
            .if_match(etag)
            .body(head.clone().into());

        let mut rows = vec![1, 2];
        if lands_before_recovery {
            delay.armed.store(false, Ordering::Release);
            late.send().await?;
            database.restore_confirmed().await?;
            rows.push(3);
        } else {
            delay.armed.store(false, Ordering::Release);
            database.restore_confirmed().await?;
            assert!(late.send().await.is_err(), "S3 accepted a commit after its writer recovered");
        }
        assert!(lab.epoch().await? > expired, "recovery claimed an expired lease in its old epoch");
        assert_eq!(lab.confirmed().await?, rows);
        insert(&database, 4).await?;
        rows.push(4);
        assert_eq!(lab.confirmed().await?, rows);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_group_with_several_segments_claims_before_its_first_upload() -> Result<()> {
    let lab = Lab::expired().await?;
    let (config, bucket) = s3_config()?;
    let client = Client::from_conf(config.interceptor(lab.requests.clone()).build());
    let path = lab.root.0.join("group.sqlite");
    let database = open(volume(client, bucket, &lab.folder)?, &path).await?;
    insert(&database, 2).await?;
    lab.expire().await;

    let guard = database.begin_external_commit().await?;
    let connection = external_connection(&path)?;
    let mut boundaries = Vec::new();
    for sql in [
        "INSERT INTO writes VALUES(3)",
        "CREATE TABLE payload AS SELECT zeroblob(35651584) AS bytes",
        "INSERT INTO payload VALUES(zeroblob(35651584))",
        "INSERT INTO writes VALUES(4)",
    ] {
        connection.execute_batch(sql)?;
        boundaries.push(EXTERNAL_COMMIT_FRAMES.get());
    }
    let confirmed = guard.confirm_commits(boundaries).await?;
    guard.finish();
    assert_eq!(database.sequence().await?, confirmed);
    let requests = lab.requests.take();
    let count = |kind: &str| requests.iter().filter(|request| *request == kind).count();
    assert_eq!(requests.first().map(String::as_str), Some("PUT head"), "{requests:?}");
    assert!(count("PUT segment") >= 2 && count("PUT head") >= 3, "{requests:?}");
    assert_eq!(lab.confirmed().await?, [1, 2, 3, 4]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn an_app_cut_is_never_published_after_its_lease_expired() -> Result<()> {
    let mut lab = Lab::expired().await?;
    lab.commit("CREATE TABLE payload AS SELECT randomblob(262144) AS bytes").await?;
    let stage = lab.root.0.join("late-cut");
    std::fs::create_dir(&stage)?;
    let cut = lab.another_volume()?.prepare_operation_payload(&stage, "late", Default::default()).await?;
    lab.requests.take();

    lab.requests.stop_the_process_past_its_lease_at("GET segment");
    let published = lab
        .writer
        .write_with_app_cut(Some(cut), |tx| {
            tx.execute("INSERT INTO writes VALUES(2)", [])?;
            Ok(())
        })
        .await;
    let requests = lab.requests.take();
    assert!(published.is_err(), "{requests:?}");
    assert!(requests.contains(&"GET segment".to_owned()), "{requests:?}");
    assert!(!requests.contains(&"PUT head".to_owned()), "{requests:?}");
    assert_eq!(lab.confirmed().await?, [1]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_writer_that_stalls_during_an_upload_never_names_that_segment() -> Result<()> {
    let mut lab = Lab::expired().await?;
    lab.requests.stop_the_process_past_its_lease_at("PUT segment");
    let committed = lab.commit("CREATE TABLE payload AS SELECT randomblob(262144) AS bytes").await;
    let requests = lab.requests.take();
    assert!(committed.is_err(), "{requests:?}");
    let upload = requests.iter().position(|request| request == "PUT segment").context("no upload")?;
    assert!(!requests[upload..].contains(&"PUT head".to_owned()), "{requests:?}");
    assert_eq!(lab.confirmed().await?, [1]);
    Ok(())
}
