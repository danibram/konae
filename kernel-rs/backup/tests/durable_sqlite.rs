#![cfg(feature = "s3")]

use anyhow::{Context, Result, ensure};
use aws_sdk_s3::{
    Client,
    config::{
        BehaviorVersion, ConfigBag, Credentials, Intercept, Region, RuntimeComponents,
        interceptors::{
            BeforeDeserializationInterceptorContextRef, BeforeTransmitInterceptorContextRef,
            FinalizerInterceptorContextRef,
        },
        timeout::TimeoutConfig,
    },
    error::BoxError,
};
use konae_backup::{
    CopyKey,
    database_log::{Database, HeadClaim, Repository, Writer},
};
use rusqlite::Connection;
use std::{
    cell::Cell,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};
use uuid::Uuid;

const LEASE: Duration = Duration::from_secs(2);

/// A paused Tokio clock auto-advances to the next timer when the runtime is
/// idle. An S3 call's operation timeout is that timer, so the call fails
/// before the socket answers. A live `spawn_blocking` task inhibits the jump.
fn hold_clock<T>(future: impl Future<Output = T>) -> impl Future<Output = T> {
    let future = Box::pin(future);
    async move {
        let running = Arc::new(AtomicBool::new(true));
        let (flag, started) = (Arc::clone(&running), Arc::new(AtomicBool::new(false)));
        let entered = Arc::clone(&started);
        let blocker = tokio::task::spawn_blocking(move || {
            entered.store(true, Ordering::Relaxed);
            while flag.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        while !started.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let result = future.await;
        running.store(false, Ordering::Relaxed);
        blocker.await.expect("clock hold");
        result
    }
}
static HALT_ID: AtomicI64 = AtomicI64::new(0);
static UPLOADING_SEGMENT: AtomicBool = AtomicBool::new(false);
thread_local! {
    static EXTERNAL_COMMIT_FRAMES: Cell<u32> = const { Cell::new(0) };
}

#[derive(Debug)]
struct StopBeforePublishing;

impl Intercept for StopBeforePublishing {
    fn name(&self) -> &'static str {
        "durable SQLite test interruption"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        let id = HALT_ID.load(Ordering::Relaxed);
        let request = context.request();
        let path = request.uri().split('?').next().unwrap_or_default();
        if id != 0 && request.method() == "PUT" {
            if path.contains("/segments/") {
                UPLOADING_SEGMENT.store(true, Ordering::Relaxed);
            } else if path.ends_with("/head") && UPLOADING_SEGMENT.load(Ordering::Relaxed) {
                say(format!("IN_FLIGHT {id}")).map_err(anyhow::Error::into_boxed_dyn_error)?;
                std::thread::sleep(Duration::from_secs(30));
                return Err(std::io::Error::other("Expected the test to stop this writer.").into());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct DelayRenewal {
    armed: AtomicBool,
    first: std::sync::OnceLock<(String, Vec<u8>)>,
}

impl Intercept for HoldHeadWrites {
    fn name(&self) -> &'static str {
        "delay a conditional lease update"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        let request = context.request();
        if self.0.armed.load(Ordering::Acquire)
            && request.method() == "PUT"
            && request.uri().split('?').next().unwrap_or_default().ends_with("/head")
        {
            self.0.first.get_or_init(|| {
                (
                    request.headers().get("if-match").expect("conditional renewal").to_owned(),
                    request.body().bytes().expect("buffered head").to_vec(),
                )
            });
            return Err("renewal still in flight".into());
        }
        Ok(())
    }
}

#[derive(Debug)]
struct HoldHeadWrites(Arc<DelayRenewal>);

#[tokio::test(start_paused = true)]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn late_renewal_after_a_retry_is_still_our_own_head() -> Result<()> {
    hold_clock(late_renewal(false)).await
}

#[tokio::test(start_paused = true)]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn late_renewal_cannot_extend_the_original_deadline() -> Result<()> {
    hold_clock(late_renewal(true)).await
}

async fn late_renewal(expired: bool) -> Result<()> {
    let root = Scratch::new()?;
    let image = root.0.join("seed.sqlite");
    seed(&image)?;
    let id = Uuid::new_v4().simple().to_string();
    let delay = Arc::new(DelayRenewal::default());
    let (config, bucket) = s3_config()?;
    let client = Client::from_conf(config.interceptor(HoldHeadWrites(delay.clone())).build());
    let repository = Repository::new(
        client.clone(),
        bucket.clone(),
        &id,
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(30),
    )?;
    let mut lease = repository.create(&image).await?;
    delay.armed.store(true, Ordering::Release);
    assert!(repository.renew(&mut lease).await.is_err());
    tokio::time::advance(Duration::from_secs(10)).await;
    assert!(repository.renew(&mut lease).await.is_err());
    delay.armed.store(false, Ordering::Release);

    let (etag, bytes) = delay.first.get().context("missing delayed renewal")?;
    client
        .put_object()
        .bucket(bucket)
        .key(format!("sqlite-wal/v1/{id}/head"))
        .if_match(etag)
        .body(bytes.clone().into())
        .send()
        .await?;
    let epoch = lease.epoch();
    if expired {
        tokio::time::advance(Duration::from_secs(21)).await;
        assert!(repository.verify_lease(&mut lease).await.is_err());
        assert_eq!(repository.reclaim_if_unchanged(&mut lease).await?, epoch + 1);
    } else {
        repository.renew(&mut lease).await?;
        assert_eq!(lease.epoch(), epoch);
    }
    repository.verify_lease(&mut lease).await?;
    Ok(())
}

#[derive(Debug)]
struct CountHeadWrites(Arc<AtomicU64>);

impl Intercept for CountHeadWrites {
    fn name(&self) -> &'static str {
        "durable SQLite head write counter"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        let request = context.request();
        let path = request.uri().split('?').next().unwrap_or_default();
        if request.method() == "PUT" && path.ends_with("/head") {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct LoseHeadResponse {
    arm: AtomicBool,
    pending: AtomicBool,
    lost: AtomicBool,
}

#[derive(Debug)]
struct AfterPublish(Arc<LoseHeadResponse>);

impl Intercept for AfterPublish {
    fn name(&self) -> &'static str {
        "durable SQLite lost response"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        let request = context.request();
        let path = request.uri().split('?').next().unwrap_or_default();
        if request.method() == "PUT" && path.ends_with("/head") && self.0.arm.swap(false, Ordering::Relaxed) {
            self.0.pending.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    fn read_before_deserialization(
        &self,
        context: &BeforeDeserializationInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        if self.0.pending.swap(false, Ordering::Relaxed) && context.response().status().is_success() {
            self.0.lost.store(true, Ordering::Relaxed);
            return Err(std::io::Error::other("Lost the successful head response.").into());
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct LoseImmutableResponse {
    group: std::sync::Mutex<Option<&'static str>>,
    pending: AtomicBool,
}

#[derive(Debug)]
struct AfterImmutableWrite(Arc<LoseImmutableResponse>);

impl Intercept for AfterImmutableWrite {
    fn name(&self) -> &'static str {
        "durable SQLite lost immutable response"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        let request = context.request();
        let mut group = self.0.group.lock().unwrap();
        if request.method() == "PUT" && group.is_some_and(|group| request.uri().contains(group)) {
            *group = None;
            self.0.pending.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    fn read_before_deserialization(
        &self,
        context: &BeforeDeserializationInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        if self.0.pending.swap(false, Ordering::Relaxed) && context.response().status().is_success() {
            return Err(std::io::Error::other("Lost the successful immutable response.").into());
        }
        Ok(())
    }
}

#[derive(Debug)]
struct FailRivalWrites(AtomicU32);

impl Intercept for FailRivalWrites {
    fn name(&self) -> &'static str {
        "conditional write probe without rival answers"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        const SEQUENTIAL_WRITES: u32 = 4;
        if context.request().method() == "PUT" && self.0.fetch_add(1, Ordering::Relaxed) >= SEQUENTIAL_WRITES {
            return Err(std::io::Error::other("The store did not answer a rival.").into());
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct StopLaterHead(AtomicU32);

impl Intercept for StopLaterHead {
    fn name(&self) -> &'static str {
        "durable SQLite later head failure"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        let request = context.request();
        let path = request.uri().split('?').next().unwrap_or_default();
        if request.method() == "PUT" {
            if path.contains("/segments/") {
                self.0.fetch_add(1, Ordering::Relaxed);
            } else if path.ends_with("/head") && self.0.load(Ordering::Relaxed) >= 2 {
                return Err(std::io::Error::other("Blocked the second segment's head update.").into());
            }
        }
        Ok(())
    }
}

fn store() -> Result<(Client, String)> {
    let (config, bucket) = s3_config()?;
    Ok((Client::from_conf(config.build()), bucket))
}

fn s3_config() -> Result<(aws_sdk_s3::config::Builder, String)> {
    let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
    ensure!(endpoint.starts_with("http://127.0.0.1:"), "The test needs a loopback S3 endpoint.");
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-east-1"))
        .credentials_provider(Credentials::new(
            std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
            std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
            None,
            None,
            "durable-sqlite-test",
        ))
        .endpoint_url(endpoint)
        .force_path_style(true)
        .interceptor(StopBeforePublishing)
        .timeout_config(TimeoutConfig::builder().operation_timeout(Duration::from_secs(10)).build());
    Ok((config, std::env::var("KONAE_TEST_S3_BUCKET")?))
}

fn repository(name: &str) -> Result<Repository> {
    let (client, bucket) = store()?;
    Repository::new(client, bucket, name, Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")), LEASE)
}

fn seed(path: &Path) -> Result<()> {
    Connection::open(path)?.execute_batch("CREATE TABLE writes(id INTEGER PRIMARY KEY);")?;
    Ok(())
}

fn external_connection(path: &Path) -> Result<Connection> {
    let connection = Connection::open(path)?;
    EXTERNAL_COMMIT_FRAMES.set(0);
    connection.wal_hook(Some(|_, frames| {
        EXTERNAL_COMMIT_FRAMES.set(frames as u32);
        Ok(())
    }));
    Ok(connection)
}

fn rows(writer: &Writer) -> Result<Vec<i64>> {
    writer.read(|connection| {
        let mut query = connection.prepare("SELECT id FROM writes ORDER BY id")?;
        Ok(query.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

fn say(text: impl std::fmt::Display) -> Result<()> {
    println!("KONAE_TEST {text}");
    std::io::stdout().flush()?;
    Ok(())
}

#[test]
fn sqlite_writer_child() -> Result<()> {
    let Some(mode) = std::env::var_os("KONAE_WAL_CHILD") else {
        return Ok(());
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let repository = repository(&std::env::var("KONAE_WAL_REPOSITORY")?)?;
        let path = PathBuf::from(std::env::var_os("KONAE_WAL_CHILD_DB").context("Child path missing.")?);
        let writer = if mode == "create" {
            let seed = PathBuf::from(std::env::var_os("KONAE_WAL_SEED").context("Seed image missing.")?);
            Database::create(repository, seed, path).await?
        } else {
            Database::recover(repository, path).await?
        };
        say(format!("READY {}", writer.sequence().await?))?;
        for request in std::io::stdin().lock().lines() {
            let request = request?;
            let (command, input) = request.split_once(' ').unwrap_or((&request, ""));
            match command {
                "WRITE" => {
                    let value: i64 = input.parse()?;
                    writer
                        .write(move |tx| {
                            tx.execute("INSERT INTO writes VALUES (?1)", [value])?;
                            Ok(())
                        })
                        .await?;
                    say(format!("ACK {value}"))?;
                }
                "SNAPSHOT" => {
                    writer.snapshot().await?;
                    say("SNAPSHOT")?;
                }
                "HALT" => {
                    let value: i64 = input.parse()?;
                    HALT_ID.store(value, Ordering::Relaxed);
                    writer
                        .write(move |tx| {
                            tx.execute("INSERT INTO writes VALUES (?1)", [value])?;
                            Ok(())
                        })
                        .await?;
                    anyhow::bail!("Expected the test to stop this writer.");
                }
                "READ" => {
                    let values = writer
                        .read(|connection| {
                            let mut query = connection.prepare("SELECT id FROM writes ORDER BY id")?;
                            Ok(query
                                .query_map([], |row| row.get::<_, i64>(0))?
                                .collect::<rusqlite::Result<Vec<_>>>()?)
                        })
                        .await?;
                    say(format!("ROWS {}", serde_json::to_string(&values)?))?;
                }
                _ => anyhow::bail!("Unknown test worker command."),
            }
        }
        Ok(())
    })
}

struct Worker {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Worker {
    fn start(mode: &str, repository: &str, seed: &Path, path: &Path) -> Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--exact", "sqlite_writer_child", "--nocapture", "--test-threads=1"])
            .env("KONAE_WAL_CHILD", mode)
            .env("KONAE_WAL_REPOSITORY", repository)
            .env("KONAE_WAL_SEED", seed)
            .env("KONAE_WAL_CHILD_DB", path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take().context("Missing child stdin.")?;
        let output = BufReader::new(child.stdout.take().context("Missing child stdout.")?);
        Ok(Self { child, input, output })
    }

    fn send(&mut self, command: &str) -> Result<()> {
        writeln!(self.input, "{command}")?;
        self.input.flush()?;
        Ok(())
    }

    fn marker(&mut self) -> Result<String> {
        let mut line = String::new();
        loop {
            ensure!(self.output.read_line(&mut line)? != 0, "SQLite writer exited before the next marker.");
            if let Some(status) = line.split("KONAE_TEST ").nth(1) {
                return Ok(status.trim_end().to_owned());
            }
            line.clear();
        }
    }

    fn kill(&mut self) -> Result<()> {
        self.child.kill()?;
        self.child.wait()?;
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.kill();
    }
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Result<Self> {
        let path = std::env::temp_dir().join(format!("konae-wal-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
fn a_clean_writer_recovers_all_confirmed_writes_after_sigkill() -> Result<()> {
    let root = Scratch::new()?;
    let id = Uuid::new_v4().simple().to_string();
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    Connection::open(&seed_path)?
        .execute_batch("CREATE TABLE asset(payload BLOB); INSERT INTO asset VALUES (zeroblob(9437184));")?;

    let mut first = Worker::start("create", &id, &seed_path, &root.0.join("first/db.sqlite"))?;
    assert_eq!(first.marker()?, "READY 0");
    std::thread::sleep(LEASE + Duration::from_millis(100));
    let mut acknowledged = Vec::new();
    for value in 1..=5 {
        first.send(&format!("WRITE {value}"))?;
        assert_eq!(first.marker()?, format!("ACK {value}"));
        acknowledged.push(value);
        if value == 3 {
            first.send("SNAPSHOT")?;
            assert_eq!(first.marker()?, "SNAPSHOT");
        }
    }
    first.send("HALT 6")?;
    assert_eq!(first.marker()?, "IN_FLIGHT 6");
    first.kill()?;
    std::fs::remove_dir_all(root.0.join("first"))?;
    let fresh = root.0.join("receiver/db.sqlite");
    assert!(!fresh.parent().unwrap().exists());
    let mut replacement = Worker::start("recover", &id, &seed_path, &fresh)?;
    assert_eq!(replacement.marker()?, "READY 5");
    let size: i64 = Connection::open_with_flags(&fresh, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?.query_row(
        "SELECT length(payload) FROM asset",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(size, 9437184);
    replacement.send("READ")?;
    assert_eq!(replacement.marker()?, format!("ROWS {}", serde_json::to_string(&acknowledged)?));
    replacement.send("WRITE 7")?;
    assert_eq!(replacement.marker()?, "ACK 7");
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn an_expired_writer_is_fenced_and_a_missing_segment_prevents_startup() -> Result<()> {
    let root = Scratch::new()?;
    let id = Uuid::new_v4().simple().to_string();
    let (client, bucket) = store()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let mut old = Writer::create(repository(&id)?, &seed_path, &root.0.join("old/db.sqlite")).await?;
    old.write(|tx| {
        tx.execute("INSERT INTO writes VALUES (1)", [])?;
        Ok(())
    })
    .await?;
    let head_key = format!("sqlite-wal/v1/{id}/head");
    let stale_etag = client
        .head_object()
        .bucket(&bucket)
        .key(&head_key)
        .send()
        .await?
        .e_tag()
        .context("Head had no ETag.")?
        .to_owned();
    assert!(
        Writer::recover(repository(&id)?, &root.0.join("concurrent/db.sqlite"), HeadClaim::WhenFree).await.is_err()
    );
    tokio::time::sleep(LEASE + Duration::from_millis(100)).await;
    let new = Writer::recover(repository(&id)?, &root.0.join("new/db.sqlite"), HeadClaim::WhenFree).await?;
    assert_eq!(rows(&new)?, [1]);
    let stale = client
        .put_object()
        .bucket(&bucket)
        .key(&head_key)
        .if_match(stale_etag)
        .body(b"stale publication attempt".to_vec().into())
        .send()
        .await
        .unwrap_err();
    assert_eq!(stale.raw_response().unwrap().status().as_u16(), 412);
    assert!(old.write(|_| Ok(())).await.is_err());

    let listed =
        client.list_objects_v2().bucket(&bucket).prefix(format!("sqlite-wal/v1/{id}/segments/")).send().await?;
    let segment = listed.contents().first().and_then(|object| object.key()).context("No durable segment found.")?;
    client.delete_object().bucket(&bucket).key(segment).send().await?;
    tokio::time::sleep(LEASE + Duration::from_millis(100)).await;
    let destination = root.0.join("missing/db.sqlite");
    assert!(Writer::recover(repository(&id)?, &destination, HeadClaim::WhenFree).await.is_err());
    assert!(!destination.exists());
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_successful_head_with_a_lost_response_is_confirmed_by_readback() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let fault = Arc::new(LoseHeadResponse::default());
    let (config, bucket) = s3_config()?;
    let repository = Repository::new(
        Client::from_conf(config.interceptor(AfterPublish(fault.clone())).build()),
        bucket,
        &Uuid::new_v4().simple().to_string(),
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        LEASE,
    )?;
    let mut writer = Writer::create(repository, &seed_path, &root.0.join("db.sqlite")).await?;
    fault.arm.store(true, Ordering::Relaxed);
    writer
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (8)", [])?;
            Ok(())
        })
        .await?;
    assert!(fault.lost.load(Ordering::Relaxed));
    assert_eq!(writer.sequence(), 1);
    assert_eq!(rows(&writer)?, [8]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn an_immutable_object_with_a_lost_response_is_confirmed_by_readback() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let fault = Arc::new(LoseImmutableResponse::default());
    let (config, bucket) = s3_config()?;
    let repository = Repository::new(
        Client::from_conf(config.interceptor(AfterImmutableWrite(fault.clone())).build()),
        bucket,
        &Uuid::new_v4().simple().to_string(),
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        LEASE,
    )?;
    let staging = root.0.join("staging");
    std::fs::create_dir_all(&staging)?;
    std::fs::write(staging.join("konae.json"), "{}")?;
    let lose = |group| *fault.group.lock().unwrap() = Some(group);
    let lost = || fault.group.lock().unwrap().is_none();
    let mut writer = Writer::create(repository.clone(), &seed_path, &root.0.join("db.sqlite")).await?;
    lose("/segments/");
    writer
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (8)", [])?;
            Ok(())
        })
        .await?;
    assert!(lost());
    lose("/app-cuts/");
    let permissions = "0".repeat(64);
    let metadata = serde_json::json!({ "publishedRevision": 1, "permissionsSha256": permissions });
    repository.prepare_app_cut(&staging, metadata, 1, &permissions).await?;
    assert!(lost());
    lose("/snapshots/");
    writer.snapshot().await?;
    assert!(lost());
    drop(writer);
    tokio::time::sleep(LEASE).await;
    let recovered = Writer::recover(repository, &root.0.join("next.sqlite"), HeadClaim::WhenFree).await?;
    assert_eq!(rows(&recovered)?, [8]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_store_that_answers_no_rival_write_does_not_pass_the_condition_check() -> Result<()> {
    let (config, bucket) = s3_config()?;
    let open = |client| {
        Repository::new(
            client,
            bucket.clone(),
            &Uuid::new_v4().simple().to_string(),
            Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
            LEASE,
        )
    };
    open(store()?.0)?.require_enforced_conditions().await?;
    let silent = Client::from_conf(config.interceptor(FailRivalWrites(AtomicU32::new(0))).build());
    let failure =
        open(silent)?.require_enforced_conditions().await.expect_err("Accepted a store without rival answers.");
    assert!(format!("{failure:#}").contains("answered no rival write"), "{failure:#}");
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn close_releases_only_the_owned_app_head_and_confirms_a_lost_response() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let fault = Arc::new(LoseHeadResponse::default());
    let writes = Arc::new(AtomicU64::new(0));
    let (config, bucket) = s3_config()?;
    let repository = Repository::new(
        Client::from_conf(
            config.interceptor(AfterPublish(fault.clone())).interceptor(CountHeadWrites(writes.clone())).build(),
        ),
        bucket,
        &Uuid::new_v4().simple().to_string(),
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(60),
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let owner = Database::create(repository.clone(), seed_path, root.0.join("owned.sqlite")).await?;
    owner
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (8)", [])?;
            Ok(())
        })
        .await?;
    let foreign = repository.clone().for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let reader = foreign.begin_recovery(&root.0.join("reader.sqlite"), HeadClaim::ReadOnly).await?;
    let reader = Database::open_recovered(reader).await?;
    let before = writes.load(Ordering::Relaxed);
    reader.close().await?;
    assert_eq!(writes.load(Ordering::Relaxed), before);
    let result = foreign.claim_at_startup().await;
    assert_eq!(
        result.err().context("Foreign volume claimed a live lease.")?.to_string(),
        "Durable database already has a writer."
    );

    fault.arm.store(true, Ordering::Relaxed);
    let registry_handle = owner.clone();
    owner.close().await?;
    let released = writes.load(Ordering::Relaxed);
    registry_handle.close().await?;
    assert_eq!(writes.load(Ordering::Relaxed), released);
    assert!(fault.lost.load(Ordering::Relaxed));
    assert!(writes.load(Ordering::Relaxed) > before);
    let successor = Writer::recover(foreign, &root.0.join("next.sqlite"), HeadClaim::WhenFree).await?;
    assert_eq!(successor.sequence(), 1);
    assert_eq!(rows(&successor)?, [8]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn close_cannot_release_a_replaced_or_unconfirmed_app_head() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let writes = Arc::new(AtomicU64::new(0));
    let (config, bucket) = s3_config()?;
    let repository = Repository::new(
        Client::from_conf(config.interceptor(CountHeadWrites(writes.clone())).build()),
        bucket,
        &Uuid::new_v4().simple().to_string(),
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(60),
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let first = Database::create(repository.clone(), seed_path, root.0.join("first.sqlite")).await?;
    let mut successor = Writer::recover(repository.clone(), &root.0.join("next.sqlite"), HeadClaim::Startup).await?;
    let failure = first.close().await.expect_err("Released a replaced head.");
    assert!(failure.to_string().contains("release was not confirmed"));
    successor.renew().await?;

    let path = root.0.join("uncertain.sqlite");
    let recovery = repository.begin_recovery(&path, HeadClaim::Startup).await?;
    let owner = Database::open_recovered(recovery).await?;
    drop(owner.begin_external_commit().await?);
    let before = writes.load(Ordering::Relaxed);
    let failure = owner.close().await.expect_err("Released a head with an uncertain commit.");
    assert!(failure.to_string().contains("unresolved external commit"));
    assert_eq!(writes.load(Ordering::Relaxed), before);
    let result = repository.claim().await;
    assert_eq!(
        result.err().context("Unconfirmed writer released its lease.")?.to_string(),
        "Durable database already has a writer."
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn read_only_recovery_preserves_the_head_and_detects_a_cut_only_change() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let repository = repository(&id)?;
    let staged = root.0.join("cut");
    std::fs::create_dir(&staged)?;
    let prepare_cut = |revision: u64| {
        let repository = repository.clone();
        let staged = staged.clone();
        async move {
            let permissions = format!("{revision:064x}");
            let metadata = serde_json::json!({
                "publishedRevision": revision,
                "permissionsSha256": permissions,
            });
            repository.prepare_app_cut(&staged, metadata, revision, &permissions).await
        }
    };

    let working = root.0.join("working.sqlite");
    let mut initial = repository.seed_recovery(&seed_path, prepare_cut(1).await?, &working).await?;
    initial.materialize_app_cut(&root.0.join("initial-cut")).await?;
    initial.mark_app_cut_ready().await?;
    let database = Database::open_recovered(initial).await?;
    database
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (17)", [])?;
            Ok(())
        })
        .await?;

    let (client, bucket) = store()?;
    let head_key = format!("sqlite-wal/v1/{id}/head");
    let head_etag = || async {
        let result = client.head_object().bucket(&bucket).key(&head_key).send().await?;
        result.e_tag().map(str::to_owned).context("Missing head ETag.")
    };
    let before = head_etag().await?;
    let copy = root.0.join("copy.sqlite");
    let window = Duration::from_secs(1);
    let reader_repository = repository.clone().for_app_volume(None, window)?;
    let mut recovery = reader_repository.begin_recovery(&copy, HeadClaim::ReadOnly).await?;
    recovery.materialize_app_cut(&root.0.join("copy-cut")).await?;
    recovery.mark_app_cut_ready().await?;
    let reader = Database::open_recovered(recovery).await?;
    assert_eq!(
        reader.read(|rows| Ok(rows.query_row("SELECT id FROM writes", [], |row| row.get::<_, i64>(0),)?)).await?,
        17
    );
    assert_eq!(head_etag().await?, before);
    assert_eq!(database.sequence().await?, 1);

    database.publish_app_cut(prepare_cut(2).await?).await?;
    assert_eq!(database.sequence().await?, 1);
    tokio::time::sleep(window + Duration::from_millis(100)).await;
    assert!(reader.read(|_| Ok(())).await.unwrap_err().to_string().contains("image changed"));
    assert!(reader.is_stopped());
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn startup_only_reclaims_a_live_app_head_on_the_same_volume() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let node = Uuid::new_v4();
    let repository = repository(&id)?.for_app_volume(Some(node), Duration::from_secs(5))?;
    let mut first = Writer::create(repository.clone(), &seed_path, &root.0.join("first.sqlite")).await?;
    first
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (19)", [])?;
            Ok(())
        })
        .await?;

    for foreign in [None, Some(Uuid::new_v4())] {
        let other = repository.clone().for_app_volume(foreign, Duration::from_secs(5))?;
        let path = root.0.join("foreign.sqlite");
        let result = other.begin_recovery(&path, HeadClaim::Startup).await;
        assert_eq!(
            result.err().context("Claim accepted a foreign lease.")?.to_string(),
            "Durable database already has a writer."
        );
        assert!(!path.exists());
    }

    let current = Writer::recover(repository, &root.0.join("same-volume.sqlite"), HeadClaim::Startup).await?;
    assert!(
        first
            .write(|tx| {
                tx.execute("INSERT INTO writes VALUES (20)", [])?;
                Ok(())
            })
            .await
            .is_err()
    );
    assert_eq!(rows(&current)?, [19]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_recovered_app_reader_claims_on_write_after_the_foreign_lease_expires() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let first_repo = repository(&id)?.for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let first = Writer::create(first_repo, &seed_path, &root.0.join("first.sqlite")).await?;
    let reader_repo = repository(&id)?.for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let recovery = reader_repo.begin_recovery(&root.0.join("reader.sqlite"), HeadClaim::ReadOnly).await?;
    let reader = Database::open_recovered(recovery).await?;
    reader.read(|_| Ok(())).await?;
    let error = reader.write::<()>(|_| anyhow::bail!("Mutation ran under a foreign lease.")).await;
    assert_eq!(error.unwrap_err().to_string(), "Durable database already has a writer.");
    drop(first);

    tokio::time::sleep(LEASE + Duration::from_millis(100)).await;
    reader
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (23)", [])?;
            Ok(())
        })
        .await?;
    assert_eq!(reader.sequence().await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn recovery_reads_the_app_files_and_external_commit_named_by_one_head() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let app_files = root.0.join("app-files");
    std::fs::create_dir(&app_files)?;
    let file_path = app_files.join("attachment.txt");
    let repository = repository(&Uuid::new_v4().simple().to_string())?;
    let prepare_cut = |revision: u64| {
        let permissions = format!("{revision:064x}");
        let metadata = serde_json::json!({ "publishedRevision": revision, "permissionsSha256": permissions, });
        let repository = repository.clone();
        let app_files = app_files.clone();
        async move { repository.prepare_app_cut(&app_files, metadata, revision, &permissions).await }
    };

    std::fs::write(&file_path, b"seed")?;
    let path = root.0.join("working.sqlite");
    let mut initial = repository.seed_recovery(&seed_path, prepare_cut(1).await?, &path).await?;
    let initial_files = root.0.join("initial-files");
    initial.materialize_app_cut(&initial_files).await?;
    assert_eq!(std::fs::read(initial_files.join("attachment.txt"))?, b"seed");
    initial.mark_app_cut_ready().await?;
    let database = Database::open_recovered(initial).await?;

    let guard = database.begin_external_commit().await?;
    thread_local! {
        static FRAMES: Cell<u32> = const { Cell::new(0) };
    }
    let connection = Connection::open(&path)?;
    connection.wal_hook(Some(|_, count| {
        FRAMES.set(count as u32);
        Ok(())
    }));
    connection.execute("INSERT INTO writes VALUES (1)", [])?;
    let committed_frames = FRAMES.replace(0);
    assert!(database.snapshot().await.is_err());
    assert!(database.read(|_| Ok(())).await.is_err());
    std::fs::write(&file_path, b"confirmed")?;
    let confirmed = prepare_cut(2).await?;
    assert!(committed_frames > 0);
    assert_eq!(database.confirm_external_commit(committed_frames, Some(confirmed)).await?, 1);
    drop(connection);
    guard.finish();

    let abandoned = database.begin_external_commit().await?;
    let connection = Connection::open(&path)?;
    connection.execute("INSERT INTO writes VALUES (2)", [])?;
    std::fs::write(&file_path, b"unconfirmed")?;
    prepare_cut(3).await?;
    drop(connection);
    drop(abandoned);
    assert!(database.verify_reader().await.is_err());
    drop(database);
    tokio::time::sleep(LEASE + Duration::from_millis(100)).await;

    let mut recovered = repository.begin_recovery(&root.0.join("recovered.sqlite"), HeadClaim::WhenFree).await?;
    let reference = recovered.app_cut_ref().context("Missing app cut.")?;
    assert_eq!((reference.sequence, reference.published_revision), (1, 2));
    assert!(recovered.mark_app_cut_ready().await.is_err());
    let recovered_files = root.0.join("recovered-files");
    recovered.materialize_app_cut(&recovered_files).await?;
    assert_eq!(std::fs::read(recovered_files.join("attachment.txt"))?, b"confirmed");
    recovered.mark_app_cut_ready().await?;
    let reopened = Database::open_recovered(recovered).await?;
    let rows: (i64, i64) = reopened
        .read(|connection| {
            Ok(connection
                .query_row("SELECT COUNT(*), MAX(id) FROM writes", [], |row| Ok((row.get(0)?, row.get(1)?)))?)
        })
        .await?;
    assert_eq!(rows, (1, 1));
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn confirmed_history_pins_one_authenticated_head_without_renewing_it() -> Result<()> {
    for inline in [false, true] {
        Box::pin(pin_confirmed_history(Repository::new, "sqlite-wal/v1/", inline)).await?;
        Box::pin(pin_confirmed_history(Repository::in_folder, "", inline)).await?;
    }
    Ok(())
}

type OpenRepository = fn(Client, String, &str, Arc<CopyKey>, Duration) -> Result<Repository>;

async fn pin_confirmed_history(open: OpenRepository, scope: &str, inline: bool) -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let head_writes = Arc::new(AtomicU64::new(0));
    let (config, bucket) = s3_config()?;
    let repository = open(
        Client::from_conf(config.interceptor(CountHeadWrites(head_writes.clone())).build()),
        bucket,
        &id,
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        LEASE,
    )?;
    let repository =
        if inline { repository.for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))? } else { repository };
    let database_path = root.0.join("writer/database.sqlite");
    let mut writer = Writer::create(repository.clone(), &seed_path, &database_path).await?;
    writer
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (1)", [])?;
            Ok(())
        })
        .await?;

    let staging = root.0.join("app-cut");
    write_app_marker(&staging, "inventory_app", "published-v1")?;
    let permissions = "b".repeat(64);
    let app_cut = writer
        .prepare_app_cut(
            &staging,
            serde_json::json!({
                "appId": "inventory_app",
                "publishedRevision": 1,
                "permissionsSha256": permissions,
            }),
            1,
            &permissions,
        )
        .await?;
    writer
        .write_with_app_cut(Some(app_cut), |tx| {
            tx.execute("INSERT INTO writes VALUES (2)", [])?;
            Ok(())
        })
        .await?;

    writer.renew().await?;
    let writes_after_renewal = head_writes.load(Ordering::Relaxed);
    let mut captured = repository.capture_confirmed_head().await?;
    assert_eq!(serde_json::to_value(&captured)?["head"]["inline"].is_object(), inline);
    let contents = captured.contents()?;
    let mut concurrent = captured.clone();
    tokio::try_join!(repository.materialize_for_copy(&mut captured), repository.materialize_for_copy(&mut concurrent),)?;
    assert_eq!(contents, captured.contents()?);
    assert_eq!(contents, concurrent.contents()?);
    assert_eq!(head_writes.load(Ordering::Relaxed), writes_after_renewal);
    writer.renew().await?;
    let writes_after_second_renewal = head_writes.load(Ordering::Relaxed);
    let after_renewal = repository.inventory_confirmed_head(&captured).await?;
    assert_eq!(after_renewal.sequence, 2);
    let fingerprint = after_renewal.fingerprint().to_owned();
    assert_eq!(repository.confirmed_history().await?.fingerprint(), fingerprint);
    assert_eq!(head_writes.load(Ordering::Relaxed), writes_after_second_renewal);

    writer
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (3)", [])?;
            Ok(())
        })
        .await?;
    let mut extended = repository.capture_confirmed_head().await?;
    let writes_after_later_commit = head_writes.load(Ordering::Relaxed);
    repository.materialize_for_copy(&mut extended).await?;
    let later = repository.inventory_confirmed_head(&extended).await?;
    if inline {
        assert_eq!(later.wal_segments.last().map(|s| (s.first, s.last)), Some((2, 3)));
    }
    let first = repository.inventory_confirmed_head(&captured).await?;
    assert!(later.sequence > first.sequence);
    assert_ne!(later.fingerprint(), first.fingerprint());
    assert_eq!(first.fingerprint(), fingerprint);
    assert_eq!(first.wal_segments.last().map(|segment| segment.last), Some(2));
    let cut = first.app_cut.as_ref().context("Confirmed head omitted its app cut.")?;
    assert_eq!(cut.reference.published_revision, 1);
    assert_eq!(cut.files.len(), 1);
    assert_eq!(cut.files[0].path, "apps/inventory_app/app/index.html");
    assert!(first.objects().iter().all(|object| object.encryption_scope == format!("{scope}{id}")));
    assert!(first.objects().iter().all(|object| !object.sha256.is_empty() && object.size > 0));
    assert_eq!(first.sequence, 2, "the captured reference must not follow a later head");

    drop(writer);
    std::fs::remove_dir_all(database_path.parent().context("Writer database has no directory.")?)?;
    let first = repository.inventory_confirmed_head(&captured).await?;
    for object in first.objects() {
        let plain = repository.read_confirmed_object(object).await?;
        assert_eq!(plain.len() as u64, object.size);
    }
    let envelopes = root.0.join("copy");
    let mut saved = std::collections::HashMap::new();
    for object in first.objects() {
        let path = envelopes.join(&object.key);
        std::fs::create_dir_all(path.parent().context("Envelope has no directory.")?)?;
        repository.write_confirmed_ciphertext(object, &path).await?;
        saved.insert(object.key.clone(), path);
    }

    let (unreachable, _) = s3_config()?;
    let without_bucket = || {
        Repository::new(
            Client::from_conf(unreachable.clone().endpoint_url("http://127.0.0.1:1").build()),
            "missing".into(),
            "another-store",
            Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
            LEASE,
        )
    };
    let copied = without_bucket()?.for_saved_history(&first, saved.clone())?;
    let restored_database = root.0.join("empty-volume/database.sqlite");
    copied.recover_confirmed_history(&first, &restored_database).await?;
    let restored_rows: (i64, i64) =
        Connection::open(&restored_database)?
            .query_row("SELECT COUNT(*), MAX(id) FROM writes", [], |row| Ok((row.get(0)?, row.get(1)?)))?;
    assert_eq!(restored_rows, (2, 2));
    let restored_cut = root.0.join("empty-volume/app-cut");
    copied.materialize_confirmed_app_cut(&first, &restored_cut).await?;
    assert_eq!(std::fs::read(restored_cut.join("apps/inventory_app/app/index.html"))?, b"published-v1");

    let segment = &first.wal_segments[0].object.key;
    saved.insert(segment.clone(), saved[&first.snapshot.blocks[0].key].clone());
    let swapped = without_bucket()?.for_saved_history(&first, saved)?;
    let refused = swapped.recover_confirmed_history(&first, &root.0.join("swapped.sqlite")).await;
    assert!(refused.is_err(), "a copy served one object under the name of another");
    assert_eq!(head_writes.load(Ordering::Relaxed), writes_after_later_commit);
    assert!(!database_path.exists(), "inventory must remain usable after local SQLite loss");
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_new_snapshot_uploads_only_the_blocks_that_changed() -> Result<()> {
    write_snapshots(Repository::new, 4 * 1024 * 1024).await?;
    write_snapshots(Repository::in_folder, 1024 * 1024).await
}

async fn write_snapshots(open: OpenRepository, block: u64) -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    Connection::open(&seed_path)?.execute_batch(
        "CREATE TABLE writes(id INTEGER PRIMARY KEY);
         CREATE TABLE photos(id INTEGER PRIMARY KEY, bytes BLOB);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 14)
         INSERT INTO photos SELECT i, randomblob(1048576) FROM n;",
    )?;
    let (client, bucket) = store()?;
    let repository = open(
        client.clone(),
        bucket.clone(),
        &Uuid::new_v4().simple().to_string(),
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(60),
    )?;
    let mut writer = Writer::create(repository.clone(), &seed_path, &root.0.join("writer/database.sqlite")).await?;
    let first = repository.confirmed_history().await?.snapshot;
    ensure!(first.blocks.len() >= 4, "The image is too small to compare blocks.");
    assert_eq!(first.blocks[0].size, block);

    writer
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (1)", [])?;
            Ok(())
        })
        .await?;
    writer.snapshot().await?;
    let second = repository.confirmed_history().await?.snapshot;
    let changed = second.blocks.iter().zip(&first.blocks).filter(|(new, old)| new.key != old.key).count();
    assert_eq!(second.blocks.len(), first.blocks.len());
    assert_eq!(changed, 1, "One inserted row changed more than its own block");
    assert!(
        second.blocks.iter().zip(&first.blocks).all(|(new, old)| (new.key == old.key) == (new.sha256 == old.sha256))
    );

    let lost = &second.blocks[2];
    client.delete_object().bucket(&bucket).key(format!("{}/{}", lost.encryption_scope, lost.key)).send().await?;
    writer
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (2)", [])?;
            Ok(())
        })
        .await?;
    writer.snapshot().await?;
    drop(writer);

    let successor = Writer::recover(repository, &root.0.join("next.sqlite"), HeadClaim::Startup).await?;
    assert_eq!(rows(&successor)?, [1, 2], "The next snapshot must replace a block that the bucket lost");
    let reader = Connection::open(root.0.join("next.sqlite"))?;
    let photos: i64 = reader.query_row("SELECT SUM(length(bytes)) FROM photos", [], |row| row.get(0))?;
    assert_eq!(photos, 14 * 1048576);
    Ok(())
}

/// Counts segment reads in flight, and the most that were in flight at once.
#[derive(Debug, Default)]
struct SegmentReads(AtomicU64, AtomicU64);

#[derive(Debug)]
struct CountSegmentReads(Arc<SegmentReads>);

fn reads_segment(method: &str, uri: &str) -> bool {
    method == "GET" && uri.split('?').next().unwrap_or_default().contains("/segments/")
}

impl Intercept for CountSegmentReads {
    fn name(&self) -> &'static str {
        "count segment reads"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        if reads_segment(context.request().method(), context.request().uri()) {
            let now = self.0.0.fetch_add(1, Ordering::SeqCst) + 1;
            self.0.1.fetch_max(now, Ordering::SeqCst);
        }
        Ok(())
    }

    fn read_after_execution(
        &self,
        context: &FinalizerInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        if context.request().is_some_and(|request| reads_segment(request.method(), request.uri())) {
            self.0.0.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_cold_open_reads_the_log_together_and_ignores_segments_outside_the_chain() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let reads = Arc::new(SegmentReads::default());
    let (config, bucket) = s3_config()?;
    let client = Client::from_conf(config.interceptor(CountSegmentReads(Arc::clone(&reads))).build());
    let folder = Uuid::new_v4().simple().to_string();
    let repository = Repository::in_folder(
        client.clone(),
        bucket.clone(),
        &folder,
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(60),
    )?;
    let mut writer = Writer::create(repository.clone(), &seed_path, &root.0.join("writer/database.sqlite")).await?;
    let first = rows(&writer)?.len() as i64 + 1;
    for value in 0..12 {
        writer
            .write(|tx| {
                tx.execute("INSERT INTO writes VALUES (?1)", [first + value])?;
                Ok(())
            })
            .await?;
    }
    drop(writer);
    for sequence in [3, 12, 13] {
        client
            .put_object()
            .bucket(&bucket)
            .key(format!("{folder}/segments/{sequence:020}-{}", Uuid::new_v4().simple()))
            .body(b"an interrupted upload".to_vec().into())
            .send()
            .await?;
    }

    let successor = Writer::recover(repository, &root.0.join("next.sqlite"), HeadClaim::Startup).await?;
    assert_eq!(rows(&successor)?.len() as i64, first + 11);
    assert!(reads.1.load(Ordering::SeqCst) > 1, "A cold open read its log one segment at a time");
    Ok(())
}

fn owner() -> futures_util::future::BoxFuture<'static, Result<()>> {
    Box::pin(async { Ok(()) })
}

fn replaced() -> futures_util::future::BoxFuture<'static, Result<()>> {
    Box::pin(async { anyhow::bail!("Another Kernel took over.") })
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_sweep_keeps_what_the_head_and_the_points_can_restore() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let (client, bucket) = store()?;
    let folder = Uuid::new_v4().simple().to_string();
    let repository = Repository::in_folder(
        client.clone(),
        bucket.clone(),
        &folder,
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(60),
    )?;
    let listed = || async {
        let page = client.list_objects_v2().bucket(&bucket).prefix(format!("{folder}/")).send().await?;
        Ok::<_, anyhow::Error>(
            page.contents()
                .iter()
                .filter_map(|object| Some(object.key()?.strip_prefix(&format!("{folder}/"))?.to_owned()))
                .collect::<std::collections::BTreeSet<_>>(),
        )
    };
    let add = |tx: &rusqlite::Transaction<'_>, value: i64| {
        tx.execute("INSERT INTO writes VALUES (?1)", [value])?;
        Ok(())
    };
    let mut writer = Writer::create(repository.clone(), &seed_path, &root.0.join("writer/database.sqlite")).await?;
    writer.write(|tx| add(tx, 101)).await?;
    writer.snapshot().await?;
    let point = "2026-01-02T03-04-05.678Z";
    let earlier = repository.capture_confirmed_head().await?;
    repository.put_point(point, serde_json::to_vec(&earlier)?).await?;
    repository.put_point(point, serde_json::to_vec(&earlier)?).await?;
    let unused = repository.put_source_object(b"an unused source").await?;
    let again = repository.put_source_object(b"a source saved again").await?;
    let objects = listed().await?;
    repository.require_enforced_conditions().await?;
    assert_eq!(listed().await?, objects, "The check removes its temporary object");
    let abandoned = "condition-probes/abandoned";
    client.put_object().bucket(&bucket).key(format!("{folder}/{abandoned}")).body(Vec::new().into()).send().await?;
    writer.write(|tx| add(tx, 102)).await?;
    writer.snapshot().await?;
    writer.write(|tx| add(tx, 103)).await?;
    let current = rows(&writer)?;

    assert_eq!(repository.points().await?, [point]);
    let kept: konae_backup::database_log::ConfirmedHead =
        serde_json::from_slice(&repository.read_point(point).await?.context("The point is gone.")?)?;
    assert_eq!(kept.contents()?, earlier.contents()?);
    assert_ne!(kept.contents()?, repository.capture_confirmed_head().await?.contents()?);
    let quiet = Duration::from_millis(50);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let mut roots = repository.roots(std::slice::from_ref(&kept)).await?;
    roots.keep_point(point);
    let before = listed().await?;
    let first = repository.sweep(&roots, &Default::default(), quiet, &owner).await?;
    assert_eq!((first.removed, listed().await?), (0, before.clone()), "The first visit only condemns");
    for source in [&unused, &again] {
        assert!(first.condemned.contains(&format!("sources/{source}")));
    }
    repository.put_source_object(b"a source saved again").await?;
    let second = repository.sweep(&roots, &first.condemned, Duration::from_secs(1), &owner).await?;
    let after = listed().await?;
    assert_eq!(second.removed, before.len() - after.len());
    assert!(!after.contains(&format!("sources/{unused}")) && !after.contains(abandoned));
    assert!(after.contains(&format!("sources/{again}")), "A save that names the source again keeps it");
    let inventory = repository.inventory_confirmed_head(&kept).await?;
    assert!(!inventory.snapshot.blocks.is_empty(), "The point still reads its own history");
    drop(writer);

    let roots = repository.roots(&[]).await?;
    let condemned = repository.sweep(&roots, &Default::default(), quiet, &owner).await?.condemned;
    assert!(condemned.contains(&format!("points/{point}")));
    assert!(repository.sweep(&roots, &condemned, quiet, &replaced).await.is_err());
    assert_eq!(listed().await?, after, "A Kernel that lost its lease removes nothing");
    repository.sweep(&roots, &condemned, quiet, &owner).await?;
    let last = listed().await?;
    assert!(last.len() < after.len() && !last.iter().any(|key| key.starts_with("points/")), "{last:?}");
    let successor = Writer::recover(repository.clone(), &root.0.join("next.sqlite"), HeadClaim::Startup).await?;
    assert_eq!(rows(&successor)?, current);

    let roots = repository.roots(&[]).await?;
    let block = last.iter().find(|key| key.starts_with("snapshots/")).context("No snapshot is left.")?;
    client.delete_object().bucket(&bucket).key(format!("{folder}/{block}")).send().await?;
    let error = repository.sweep(&roots, &last, quiet, &owner).await.unwrap_err().to_string();
    assert!(error.contains("The sweep removed nothing."), "{error}");
    assert_eq!(listed().await?.len(), last.len() - 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn an_app_cut_names_an_upload_where_the_app_serves_it() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let (client, bucket) = store()?;
    let app = Uuid::new_v4().simple().to_string();
    let repository = Repository::in_folder(
        client.clone(),
        bucket.clone(),
        &format!("{app}/data"),
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(60),
    )?;
    let listed = || async {
        let page = client.list_objects_v2().bucket(&bucket).prefix(format!("{app}/")).send().await?;
        Ok::<_, anyhow::Error>(
            page.contents().iter().filter_map(|object| object.key()).map(str::to_owned).collect::<Vec<_>>(),
        )
    };
    // Two blocks, so a range in the middle of the object is read too.
    let bytes = (0..5 * 1024 * 1024u32).map(|index| (index % 251) as u8).collect::<Vec<_>>();
    let file = Uuid::new_v4().to_string();
    let upload = format!("{app}/files/{file}");
    let named = format!("{app}/files/patient/42/{file}.pdf");
    for key in [&upload, &named] {
        client.put_object().bucket(&bucket).key(key).body(bytes.clone().into()).send().await?;
    }
    let staged = root.0.join("cut");
    std::fs::create_dir(&staged)?;
    std::fs::write(staged.join("konae.json"), b"{}")?;
    let path = format!("apps/{app}/data/files/{file}.blob");
    let cut = |revision: u64, uploads: Vec<konae_backup::database_log::AppCutFile>| {
        let (repository, staged) = (repository.clone(), staged.clone());
        async move {
            let permissions = format!("{revision:064x}");
            let metadata = serde_json::json!({"publishedRevision": revision, "permissionsSha256": permissions});
            repository.prepare_app_cut_reusing(&staged, metadata, revision, &permissions, None, uploads).await
        }
    };
    let described = konae_backup::database_log::AppCutFile::in_place(path.clone(), &file, bytes.as_slice()).await?;
    assert_eq!((described.size, described.blocks.len(), described.is_in_place()), (bytes.len() as u64, 2, true));

    let working = root.0.join("working.sqlite");
    let mut initial = repository.seed_recovery(&seed_path, cut(1, vec![described]).await?, &working).await?;
    let restored = root.0.join("restored");
    initial.materialize_app_cut(&restored).await?;
    assert_eq!(std::fs::read(restored.join(&path))?, bytes);
    initial.mark_app_cut_ready().await?;
    let database = Database::open_recovered(initial).await?;
    let stored = listed().await?;
    assert_eq!(
        stored.iter().filter(|key| key.contains("/app-data/")).count(),
        1,
        "Only konae.json is a block: {stored:?}"
    );

    let kept = repository.capture_confirmed_head().await?;
    let history = repository.inventory_confirmed_head(&kept).await?;
    let mut envelopes = std::collections::HashMap::new();
    for (index, object) in history.objects().into_iter().enumerate() {
        let envelope = root.0.join(format!("envelope-{index}"));
        repository.write_confirmed_ciphertext(object, &envelope).await?;
        envelopes.insert(object.key.clone(), envelope);
    }

    database.publish_app_cut(cut(2, Vec::new()).await?).await?;
    let quiet = Duration::from_millis(50);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let sweep = |heads: Vec<konae_backup::database_log::ConfirmedHead>| {
        let repository = repository.clone();
        async move {
            let roots = repository.roots(&heads).await?;
            let condemned = repository.sweep(&roots, &Default::default(), quiet, &owner).await?.condemned;
            repository.sweep(&roots, &condemned, quiet, &owner).await
        }
    };
    sweep(vec![kept.clone()]).await?;
    assert!(listed().await?.contains(&upload), "A point still names the deleted upload");
    let roots = repository.roots(&[]).await?;
    let condemned = repository.sweep(&roots, &Default::default(), quiet, &owner).await?.condemned;
    repository.spare_upload(&file).await;
    repository.sweep(&roots, &condemned, Duration::from_secs(1), &owner).await?;
    assert!(listed().await?.contains(&upload), "An import brings the upload back while the sweep runs");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    sweep(Vec::new()).await?;
    let left = listed().await?;
    assert!(!left.contains(&upload) && left.contains(&named), "{left:?}");
    let error = repository.inventory_confirmed_head(&kept).await.unwrap_err();
    assert!(format!("{error:#}").contains("is missing"), "{error:#}");

    let damaged = history
        .objects()
        .into_iter()
        .filter(|object| object.key.starts_with("files/"))
        .map(|object| envelopes[&object.key].clone())
        .next()
        .context("The copy has no upload.")?;
    let saved = repository.clone().for_saved_history(&history, envelopes)?;
    saved.materialize_confirmed_app_cut(&history, &root.0.join("from-copy")).await?;
    assert_eq!(std::fs::read(root.0.join("from-copy").join(&path))?, bytes);
    std::fs::write(&damaged, b"changed")?;
    assert!(saved.materialize_confirmed_app_cut(&history, &root.0.join("from-damaged")).await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn confirmed_history_rejects_damaged_and_missing_wal_objects() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let repository = repository(&id)?;
    let mut writer = Writer::create(repository.clone(), &seed_path, &root.0.join("db.sqlite")).await?;
    writer
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (1)", [])?;
            Ok(())
        })
        .await?;
    let history = repository.confirmed_history().await?;
    let segment = history.wal_segments.first().context("The confirmed history had no WAL segment.")?;
    let (client, bucket) = store()?;
    let key = format!("sqlite-wal/v1/{id}/{}", segment.object.key);
    let mut damaged = repository.read_confirmed_object(&segment.object).await?;
    *damaged.last_mut().context("WAL segment was empty.")? ^= 1;
    let encrypted = CopyKey::derive("durable SQLite CI-only encryption secret").seal(
        &format!("sqlite-wal/v1/{id}"),
        &segment.object.key,
        damaged,
    )?;
    client.put_object().bucket(&bucket).key(&key).body(encrypted.into()).send().await?;
    let error = repository.confirmed_history().await.err().context("A changed WAL segment was accepted.")?;
    assert!(format!("{error:#}").contains("checksum differs"), "{error:#}");

    client.delete_object().bucket(&bucket).key(&key).send().await?;
    let error = repository.confirmed_history().await.err().context("A missing WAL segment was accepted.")?;
    assert_eq!(error.root_cause().to_string(), format!("Durable database object {} is missing.", segment.object.key));
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_business_commit_and_app_cut_share_one_head_cas() -> Result<()> {
    let root = Scratch::new()?;
    let app_id = "synthetic_app";
    let id = Uuid::new_v4().simple().to_string();
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let repository = repository(&id)?;
    let permissions = "a".repeat(64);

    let first_stage = root.0.join("first-cut");
    write_app_marker(&first_stage, app_id, "release-one")?;
    let first_cut = repository
        .prepare_app_cut(
            &first_stage,
            serde_json::json!({
                "appId": app_id,
                "artifactVersion": "v1",
                "publishedRevision": 1,
                "permissionsSha256": permissions,
            }),
            1,
            &permissions,
        )
        .await?;
    let database =
        Database::create_with_app_cut(repository.clone(), seed_path, root.0.join("first/database.sqlite"), first_cut)
            .await?;
    let initial = database.app_cut_ref().await?.context("Initial app cut was not published.")?;
    assert_eq!((initial.sequence, initial.published_revision), (0, 1));

    let second_stage = root.0.join("second-cut");
    write_app_marker(&second_stage, app_id, "release-two")?;
    let second_cut = repository
        .prepare_app_cut(
            &second_stage,
            serde_json::json!({
                "appId": app_id,
                "artifactVersion": "v2",
                "publishedRevision": 2,
                "permissionsSha256": permissions,
            }),
            2,
            &permissions,
        )
        .await?;
    let oversized = root.0.join("oversized-cut");
    let error = repository
        .materialize_prepared_with_limit(&second_cut, &oversized, 1)
        .await
        .err()
        .context("A cut larger than its staging budget was accepted.")?;
    assert!(error.to_string().contains("staging limit"), "{error:#}");
    assert!(!oversized.exists());
    database
        .write_with_app_cut(second_cut, |transaction| {
            transaction.execute("INSERT INTO writes VALUES (2)", [])?;
            Ok(())
        })
        .await?;
    let published = database.app_cut_ref().await?.context("Committed app cut is missing.")?;
    assert_eq!((published.sequence, published.published_revision), (1, 2));
    drop(database);

    tokio::time::sleep(LEASE + Duration::from_millis(100)).await;
    let mut recovery = repository.begin_recovery(&root.0.join("receiver/database.sqlite"), HeadClaim::WhenFree).await?;
    let destination = root.0.join("receiver-app");
    let package = recovery.materialize_app_cut(&destination).await?;
    assert_eq!(package.metadata["artifactVersion"], "v2");
    assert_eq!(std::fs::read(destination.join(format!("apps/{app_id}/app/index.html")))?, b"release-two");
    recovery.verify_lease().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_local_reader_can_verify_before_a_waiting_write() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let database =
        Database::create(repository(&Uuid::new_v4().simple().to_string())?, seed_path, root.0.join("database.sqlite"))
            .await?;

    let read = database.begin_local_read().await;
    let write = database.write(|transaction| {
        transaction.execute("INSERT INTO writes VALUES (1)", [])?;
        Ok(())
    });
    tokio::pin!(write);
    assert!(tokio::time::timeout(Duration::from_millis(50), &mut write).await.is_err());
    tokio::time::timeout(Duration::from_secs(5), database.verify_read_response()).await??;
    drop(read);
    tokio::time::timeout(Duration::from_secs(5), write).await??;
    assert_eq!(database.sequence().await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_guarded_external_commit_cannot_be_snapshotted_or_read_before_publication() -> Result<()> {
    let root = Scratch::new()?;
    let id = Uuid::new_v4().simple().to_string();
    let (client, bucket) = store()?;
    let repository = Repository::new(
        client,
        bucket,
        &id,
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(30),
    )?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    Connection::open(&seed_path)?.execute_batch("CREATE TABLE large(payload BLOB);")?;
    let database_path = root.0.join("database.sqlite");
    let database = Database::create(repository, seed_path, database_path.clone()).await?;
    database
        .write(|transaction| {
            transaction.execute("INSERT INTO large(payload) VALUES (zeroblob(35651584))", [])?;
            Ok(())
        })
        .await?;
    let guard = database.begin_external_commit().await?;

    let external = external_connection(&database_path)?;
    external.execute_batch("BEGIN IMMEDIATE;")?;
    external.execute("INSERT INTO large(payload) VALUES (zeroblob(4096))", [])?;
    external.execute_batch("COMMIT;")?;
    let frames = EXTERNAL_COMMIT_FRAMES.get();
    ensure!(frames > 0, "External commit did not report WAL frames.");

    database.maintain().await?;
    assert!(
        database
            .read(|connection| Ok(
                connection.query_row("SELECT length(payload) FROM large", [], |row| row.get::<_, i64>(0))?
            ))
            .await
            .is_err()
    );
    let sequence = database.confirm_external_commit(frames, None).await?;
    assert_eq!(database.confirm_external_commits(vec![]).await?, sequence);
    let mut followup = Vec::new();
    for _ in 0..2 {
        external.execute("INSERT INTO large(payload) VALUES (zeroblob(128))", [])?;
        followup.push(EXTERNAL_COMMIT_FRAMES.get());
    }
    assert_eq!(guard.confirm_commits(followup).await?, 4);
    drop(external);
    guard.finish();
    assert_eq!(sequence, 2);
    assert_eq!(
        database
            .read(|connection| Ok(connection.query_row("SELECT count(*) FROM large", [], |row| row.get::<_, i64>(0))?))
            .await?,
        4
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn external_commits_restore_across_wal_segments() -> Result<()> {
    verify_external_commit_batch(false).await
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn external_commits_recover_the_published_prefix_after_a_later_head_failure() -> Result<()> {
    verify_external_commit_batch(true).await
}

async fn verify_external_commit_batch(fail_later_head: bool) -> Result<()> {
    let root = Scratch::new()?;
    let id = Uuid::new_v4().simple().to_string();
    let (client, bucket) = store()?;
    let writer_client = if fail_later_head {
        let (config, _) = s3_config()?;
        Client::from_conf(config.interceptor(StopLaterHead::default()).build())
    } else {
        client.clone()
    };
    let key = Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret"));
    let lease = Duration::from_secs(30);
    let repository = Repository::new(writer_client, bucket.clone(), &id, key.clone(), lease)?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    Connection::open(&seed_path)?.execute_batch("ALTER TABLE writes ADD COLUMN payload BLOB;")?;
    let path = root.0.join("database.sqlite");
    let database = Database::create(repository, seed_path, path.clone()).await?;
    assert!(database.confirm_external_commits(vec![]).await.is_err());
    let guard = database.begin_external_commit().await?;
    assert_eq!(database.confirm_external_commits(vec![]).await?, 0);

    let external = external_connection(&path)?;
    let mut boundaries = Vec::new();
    for size in [128, 34 * 1024 * 1024, 34 * 1024 * 1024] {
        external.execute("INSERT INTO writes(payload) VALUES (zeroblob(?1))", [size])?;
        boundaries.push(EXTERNAL_COMMIT_FRAMES.get());
    }
    let result = database.confirm_external_commits(boundaries).await;
    let expected_rows: &[i64] = if fail_later_head {
        let error = result.unwrap_err();
        assert_eq!(error.to_string(), "Durable database head was not published by this writer.");
        assert!(!database.is_ready_for_read());
        assert!(database.sequence().await.is_err());
        &[1, 2]
    } else {
        assert_eq!(result?, 3);
        &[1, 2, 3]
    };
    drop(external);
    drop(database);
    assert_eq!(guard.confirm_commits(vec![]).await.unwrap_err().to_string(), "Durable database is unavailable.");

    let listed =
        client.list_objects_v2().bucket(&bucket).prefix(format!("sqlite-wal/v1/{id}/segments/")).send().await?;
    assert_eq!(listed.contents().len(), 2);

    let recovery = Repository::new(client, bucket, &id, key, lease)?;
    let recovered = Writer::recover(recovery, &root.0.join("restored/db.sqlite"), HeadClaim::Startup).await?;
    assert_eq!(recovered.sequence(), expected_rows.len() as u64);
    assert_eq!(rows(&recovered)?, expected_rows);
    drop(guard);
    Ok(())
}

#[derive(Debug)]
struct CountHeadGets(Arc<AtomicU64>);

impl Intercept for CountHeadGets {
    fn name(&self) -> &'static str {
        "count durable head GETs"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        let request = context.request();
        let path = request.uri().split('?').next().unwrap_or_default();
        if request.method() == "GET" && path.ends_with("/head") {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

fn counting_repository(name: &str, lease: Duration, gets: &Arc<AtomicU64>) -> Result<Repository> {
    let (config, bucket) = s3_config()?;
    let client = Client::from_conf(config.interceptor(CountHeadGets(Arc::clone(gets))).build());
    Repository::new(client, bucket, name, Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")), lease)
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_fresh_lease_serves_one_hundred_reads_without_a_head_get() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let gets = Arc::new(AtomicU64::new(0));
    let lease = Duration::from_secs(30);
    let repository = counting_repository(&Uuid::new_v4().simple().to_string(), lease, &gets)?;
    let database = Database::create(repository, seed_path, root.0.join("database.sqlite")).await?;
    gets.store(0, Ordering::Relaxed);
    for _ in 0..100 {
        database.read(|_| Ok(())).await?;
    }
    assert_eq!(gets.load(Ordering::Relaxed), 0, "a fresh lease still fetched the head");
    database.set_read_margin_for_test(lease);
    for _ in 0..100 {
        database.read(|_| Ok(())).await?;
    }
    // Each read checks the head before the query and again after it.
    assert_eq!(gets.load(Ordering::Relaxed), 200);
    Ok(())
}

#[tokio::test(start_paused = true)]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_read_inside_the_margin_gets_the_head() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let gets = Arc::new(AtomicU64::new(0));
    let lease = Duration::from_secs(60);
    let repository = counting_repository(&Uuid::new_v4().simple().to_string(), lease, &gets)?;
    let mut writer = hold_clock(Writer::create(repository, &seed_path, &root.0.join("database.sqlite"))).await?;
    gets.store(0, Ordering::Relaxed);
    hold_clock(writer.read_confirmed(|_| Ok(()))).await?;
    assert_eq!(gets.load(Ordering::Relaxed), 0);
    tokio::time::advance(lease - konae_backup::database_log::READ_MARGIN).await;
    hold_clock(writer.read_confirmed(|_| Ok(()))).await?;
    assert!(gets.load(Ordering::Relaxed) >= 1, "the read inside the margin did not fetch the head");
    Ok(())
}

#[tokio::test(start_paused = true)]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_replaced_head_fails_the_next_read_inside_the_margin() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let gets = Arc::new(AtomicU64::new(0));
    let lease = Duration::from_secs(8);
    let repository = counting_repository(&id, lease, &gets)?;
    let mut writer = hold_clock(Writer::create(repository, &seed_path, &root.0.join("holder.sqlite"))).await?;
    hold_clock(writer.write(|transaction| {
        transaction.execute("INSERT INTO writes VALUES (1)", [])?;
        Ok(())
    }))
    .await?;
    gets.store(0, Ordering::Relaxed);
    let seen: i64 = hold_clock(
        writer.read_confirmed(|connection| Ok(connection.query_row("SELECT id FROM writes", [], |row| row.get(0))?)),
    )
    .await?;
    assert_eq!(seen, 1);
    assert_eq!(gets.load(Ordering::Relaxed), 0);

    std::thread::sleep(lease + Duration::from_millis(300));
    let _takeover = hold_clock(Writer::recover(
        counting_repository(&id, lease, &gets)?,
        &root.0.join("takeover.sqlite"),
        HeadClaim::WhenFree,
    ))
    .await?;
    gets.store(0, Ordering::Relaxed);
    hold_clock(writer.read_confirmed(|_| Ok(()))).await?;
    assert_eq!(gets.load(Ordering::Relaxed), 0, "the holder fetched the head while its local lease was still fresh");

    let mut failure = None;
    let steps = (lease.as_secs() as usize) * 2 + 4;
    for _ in 0..steps {
        tokio::time::advance(Duration::from_millis(500)).await;
        match hold_clock(writer.read_confirmed(|_| Ok(()))).await {
            Ok(()) => ensure!(gets.load(Ordering::Relaxed) == 0, "A read fetched the head and still succeeded."),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    let failure = failure.context("The replaced head never failed a read.")?;
    assert!(failure.to_string().contains("replaced"), "{failure:#}");
    assert!(gets.load(Ordering::Relaxed) >= 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_startup_claim_takes_a_live_lease_and_keeps_confirmed_rows() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let mut holder = Writer::create(repository(&id)?, &seed_path, &root.0.join("holder.sqlite")).await?;
    holder
        .write(|transaction| {
            transaction.execute("INSERT INTO writes VALUES (1)", [])?;
            Ok(())
        })
        .await?;

    let mut startup = Writer::recover(repository(&id)?, &root.0.join("startup.sqlite"), HeadClaim::Startup).await?;
    let write = holder
        .write(|transaction| {
            transaction.execute("INSERT INTO writes VALUES (2)", [])?;
            Ok(())
        })
        .await;
    let failure = write.unwrap_err();
    assert!(failure.to_string().contains("not published by this writer"), "{failure:#}");
    assert!(holder.renew().await.is_err());
    assert!(holder.read_confirmed(|_| Ok(())).await.is_err());
    startup
        .write(|transaction| {
            transaction.execute("INSERT INTO writes VALUES (3)", [])?;
            Ok(())
        })
        .await?;
    drop(holder);
    drop(startup);
    std::thread::sleep(LEASE + Duration::from_secs(1));

    let mut recovered =
        Writer::recover(repository(&id)?, &root.0.join("recovered.sqlite"), HeadClaim::WhenFree).await?;
    let seen: Vec<i64> = recovered
        .read_confirmed(|connection| {
            let mut query = connection.prepare("SELECT id FROM writes ORDER BY id")?;
            Ok(query.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await?;
    assert_eq!(seen, vec![1, 3]);
    Ok(())
}

#[derive(Debug)]
struct FailHeadCalls {
    fail_put: Arc<AtomicBool>,
    fail_get: Arc<AtomicBool>,
    failed_puts: Arc<AtomicU64>,
    failed_gets: Arc<AtomicU64>,
}

impl Intercept for FailHeadCalls {
    fn name(&self) -> &'static str {
        "fail transient durable head calls"
    }

    fn read_before_transmit(
        &self,
        context: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> std::result::Result<(), BoxError> {
        let request = context.request();
        let path = request.uri().split('?').next().unwrap_or_default();
        if path.ends_with("/head") {
            if request.method() == "PUT" && self.fail_put.load(Ordering::Acquire) {
                self.failed_puts.fetch_add(1, Ordering::Relaxed);
                return Err("injected transient S3 PUT failure".into());
            }
            if request.method() == "GET" && self.fail_get.load(Ordering::Acquire) {
                self.failed_gets.fetch_add(1, Ordering::Relaxed);
                return Err("injected transient S3 GET failure".into());
            }
        }
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn an_idle_app_revalidates_without_renewing_and_claims_on_its_next_write() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let fail_get = Arc::new(AtomicBool::new(false));
    let failed_gets = Arc::new(AtomicU64::new(0));
    let (config, bucket) = s3_config()?;
    let client = Client::from_conf(
        config
            .interceptor(FailHeadCalls {
                fail_put: Arc::new(AtomicBool::new(false)),
                fail_get: fail_get.clone(),
                failed_puts: Arc::new(AtomicU64::new(0)),
                failed_gets: failed_gets.clone(),
            })
            .build(),
    );
    let repository = Repository::new(
        client.clone(),
        bucket.clone(),
        &id,
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        LEASE,
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(5))?;
    let database = Database::create(repository, seed_path, root.0.join("idle.sqlite")).await?;
    let head_key = format!("sqlite-wal/v1/{id}/head");
    let head_etag = || async {
        let result = client.head_object().bucket(&bucket).key(&head_key).send().await?;
        result.e_tag().map(str::to_owned).context("Missing head ETag.")
    };
    let before = head_etag().await?;

    tokio::time::sleep(Duration::from_secs(5) + Duration::from_millis(100)).await;
    fail_get.store(true, Ordering::Release);
    assert!(database.read(|_| Ok(())).await.is_err());
    assert!(failed_gets.load(Ordering::Acquire) > 0);
    fail_get.store(false, Ordering::Release);

    assert_eq!(
        database.read(|db| Ok(db.query_row("SELECT COUNT(*) FROM writes", [], |row| row.get::<_, i64>(0),)?)).await?,
        0
    );
    assert_eq!(head_etag().await?, before, "idling and reads changed the head");

    database
        .write(|tx| {
            tx.execute("INSERT INTO writes VALUES (21)", [])?;
            Ok(())
        })
        .await?;
    assert_ne!(head_etag().await?, before);
    assert_eq!(database.sequence().await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn transient_head_renewal_failure_recovers_before_lease_expires() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let fail_put = Arc::new(AtomicBool::new(false));
    let fail_get = Arc::new(AtomicBool::new(false));
    let failed_puts = Arc::new(AtomicU64::new(0));
    let failed_gets = Arc::new(AtomicU64::new(0));
    let (config, bucket) = s3_config()?;
    let client = Client::from_conf(
        config
            .interceptor(FailHeadCalls {
                fail_put: Arc::clone(&fail_put),
                fail_get: Arc::clone(&fail_get),
                failed_puts: Arc::clone(&failed_puts),
                failed_gets: Arc::clone(&failed_gets),
            })
            .build(),
    );
    let lease = Duration::from_secs(6);
    let repository = Repository::new(
        client,
        bucket,
        &id,
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        lease,
    )?;
    let database = Database::create(repository, seed_path, root.0.join("database.sqlite")).await?;

    fail_put.store(true, Ordering::Release);
    fail_get.store(true, Ordering::Release);
    tokio::time::sleep(Duration::from_millis(4200)).await;
    assert!(failed_puts.load(Ordering::Relaxed) >= 1, "expected heartbeat renewal to hit the injected PUT failure");
    assert!(database.is_ready_for_read(), "transient renewal failure poisoned the database before lease expiry");

    fail_put.store(false, Ordering::Release);
    fail_get.store(false, Ordering::Release);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        database.is_ready_for_read(),
        "database did not recover its S3 writer lease after transient outage cleared"
    );
    database
        .write(|transaction| {
            transaction.execute("INSERT INTO writes VALUES (42)", [])?;
            Ok(())
        })
        .await?;
    let seen: i64 =
        database.read(|connection| Ok(connection.query_row("SELECT id FROM writes", [], |row| row.get(0))?)).await?;
    assert_eq!(seen, 42);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn transient_verify_lease_failure_does_not_poison_external_writer() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let fail_put = Arc::new(AtomicBool::new(false));
    let fail_get = Arc::new(AtomicBool::new(false));
    let failed_puts = Arc::new(AtomicU64::new(0));
    let failed_gets = Arc::new(AtomicU64::new(0));
    let (config, bucket) = s3_config()?;
    let client = Client::from_conf(
        config
            .interceptor(FailHeadCalls {
                fail_put: Arc::clone(&fail_put),
                fail_get: Arc::clone(&fail_get),
                failed_puts: Arc::clone(&failed_puts),
                failed_gets: Arc::clone(&failed_gets),
            })
            .build(),
    );
    let repository = Repository::new(
        client,
        bucket,
        &id,
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(15),
    )?;
    let database = Database::create(repository, seed_path, root.0.join("database.sqlite")).await?;
    database.set_read_margin_for_test(Duration::from_secs(15));

    fail_get.store(true, Ordering::Release);
    assert!(database.begin_external_commit().await.is_err());
    assert!(failed_gets.load(Ordering::Relaxed) >= 1);
    assert!(database.is_ready_for_read(), "transient GET error during begin_external_commit poisoned the database");

    fail_get.store(false, Ordering::Release);
    let guard = database.begin_external_commit().await?;
    guard.finish();
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn replaced_head_poisons_database_on_next_maintenance() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let lease = Duration::from_secs(4);
    let (client, bucket) = store()?;
    let key = Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret"));
    let holder = Database::create(
        Repository::new(client.clone(), bucket.clone(), &id, Arc::clone(&key), lease)?,
        seed_path,
        root.0.join("holder.sqlite"),
    )
    .await?;
    let _takeover = Writer::recover(
        Repository::new(client, bucket, &id, key, lease)?,
        &root.0.join("takeover.sqlite"),
        HeadClaim::Startup,
    )
    .await?;

    tokio::time::timeout(lease, async {
        while !holder.is_stopped() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("old writer did not stop within one lease after takeover");
    assert!(!holder.is_ready_for_read(), "replaced head did not poison the old writer");
    assert!(holder.is_stopped(), "replaced head did not stop the old writer permanently");
    assert!(holder.read(|_| Ok(())).await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn expired_lease_reclaims_automatically_when_s3_returns_unchanged() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let fail_put = Arc::new(AtomicBool::new(false));
    let fail_get = Arc::new(AtomicBool::new(false));
    let failed_puts = Arc::new(AtomicU64::new(0));
    let failed_gets = Arc::new(AtomicU64::new(0));
    let (config, bucket) = s3_config()?;
    let client = Client::from_conf(
        config
            .interceptor(FailHeadCalls {
                fail_put: Arc::clone(&fail_put),
                fail_get: Arc::clone(&fail_get),
                failed_puts: Arc::clone(&failed_puts),
                failed_gets: Arc::clone(&failed_gets),
            })
            .build(),
    );
    let lease = Duration::from_secs(3);
    let repository = Repository::new(
        client,
        bucket,
        &id,
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        lease,
    )?;
    let database = Database::create(repository, seed_path, root.0.join("database.sqlite")).await?;

    fail_put.store(true, Ordering::Release);
    fail_get.store(true, Ordering::Release);
    tokio::time::sleep(Duration::from_millis(3600)).await;
    assert!(!database.is_ready_for_read(), "expired lease must refuse reads during S3 outage");
    assert!(!database.is_stopped(), "temporary S3 outage must enter safe reclaim mode instead of permanently stopping");
    assert!(database.read(|_| Ok(())).await.is_err());

    fail_put.store(false, Ordering::Release);
    fail_get.store(false, Ordering::Release);
    for _ in 0..30 {
        if database.is_ready_for_read() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(database.is_ready_for_read(), "database did not reclaim its unchanged S3 writer lease after outage ended");
    database
        .write(|transaction| {
            transaction.execute("INSERT INTO writes VALUES (77)", [])?;
            Ok(())
        })
        .await?;
    let seen: i64 =
        database.read(|connection| Ok(connection.query_row("SELECT id FROM writes", [], |row| row.get(0))?)).await?;
    assert_eq!(seen, 77);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn expired_lease_stops_permanently_when_another_kernel_took_over() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let id = Uuid::new_v4().simple().to_string();
    let fail_put = Arc::new(AtomicBool::new(false));
    let fail_get = Arc::new(AtomicBool::new(false));
    let failed_puts = Arc::new(AtomicU64::new(0));
    let failed_gets = Arc::new(AtomicU64::new(0));
    let (config, bucket) = s3_config()?;
    let partitioned_client = Client::from_conf(
        config
            .interceptor(FailHeadCalls {
                fail_put: Arc::clone(&fail_put),
                fail_get: Arc::clone(&fail_get),
                failed_puts: Arc::clone(&failed_puts),
                failed_gets: Arc::clone(&failed_gets),
            })
            .build(),
    );
    let lease = Duration::from_secs(3);
    let key = Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret"));
    let holder = Database::create(
        Repository::new(partitioned_client, bucket.clone(), &id, Arc::clone(&key), lease)?,
        seed_path,
        root.0.join("holder.sqlite"),
    )
    .await?;

    fail_put.store(true, Ordering::Release);
    fail_get.store(true, Ordering::Release);
    tokio::time::sleep(Duration::from_millis(3400)).await;
    assert!(!holder.is_ready_for_read());

    let (client, _) = store()?;
    let mut takeover = Writer::recover(
        Repository::new(client, bucket, &id, key, lease)?,
        &root.0.join("takeover.sqlite"),
        HeadClaim::Startup,
    )
    .await?;
    takeover
        .write(|transaction| {
            transaction.execute("INSERT INTO writes VALUES (99)", [])?;
            Ok(())
        })
        .await?;

    fail_put.store(false, Ordering::Release);
    fail_get.store(false, Ordering::Release);
    for _ in 0..30 {
        if holder.is_stopped() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(holder.is_stopped(), "old writer did not stop permanently after another Kernel took over");
    assert!(!holder.is_ready_for_read());
    takeover.renew().await?;
    assert_eq!(rows(&takeover)?, vec![99]);
    Ok(())
}

fn write_app_marker(root: &Path, app_id: &str, marker: &str) -> Result<()> {
    let file = root.join(format!("apps/{app_id}/app/index.html"));
    std::fs::create_dir_all(file.parent().context("App marker has no parent.")?)?;
    std::fs::write(file, marker)?;
    Ok(())
}

#[path = "durable_sqlite/cache.rs"]
mod cache;
#[path = "durable_sqlite/commit_claim.rs"]
mod commit_claim;
#[path = "durable_sqlite/inline.rs"]
mod inline;

#[tokio::test]
#[ignore = "requires an empty bucket from tests/smoke/with-rustfs.py"]
async fn installation_reads_cannot_extend_a_lease_or_follow_a_new_owner() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let (client, bucket) = store()?;
    let repo = Repository::new(
        client.clone(),
        bucket.clone(),
        "installation",
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(3),
    )?
    .for_installation(Duration::from_secs(1))?;
    let db = Database::create(repo.clone(), seed_path, root.0.join("first.sqlite")).await?;
    let etag = || async {
        let response = client.head_object().bucket(&bucket).key("sqlite-wal/v1/installation/head").send().await?;
        response.e_tag().map(str::to_owned).context("Missing head ETag.")
    };
    let initial = etag().await?;
    tokio::time::sleep(Duration::from_millis(3300)).await;
    db.read(|_| Ok(())).await?;
    assert_eq!(initial, etag().await?);
    db.write(|tx| {
        tx.execute("INSERT INTO writes VALUES(1)", [])?;
        Ok(())
    })
    .await?;
    assert_ne!(initial, etag().await?);
    let replacement = repo.claim_at_startup().await?;
    assert_eq!(replacement.sequence(), 1);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(db.verify_reader().await.is_err());
    assert!(db.is_stopped());
    assert!(db.write(|_| Ok(())).await.is_err());
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn an_expired_installation_shares_a_head_check_and_cannot_write_after_a_takeover() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let fail_get = Arc::new(AtomicBool::new(false));
    let failed_gets = Arc::new(AtomicU64::new(0));
    let (config, bucket) = s3_config()?;
    let client = Client::from_conf(
        config
            .interceptor(FailHeadCalls {
                fail_put: Arc::new(AtomicBool::new(false)),
                fail_get: fail_get.clone(),
                failed_puts: Arc::new(AtomicU64::new(0)),
                failed_gets: failed_gets.clone(),
            })
            .build(),
    );
    let bucket = format!("{bucket}-{}", Uuid::new_v4().simple());
    client.create_bucket().bucket(&bucket).send().await?;
    let repo = Repository::new(
        client,
        bucket,
        "installation",
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(4),
    )?
    .for_installation(Duration::from_secs(2))?;
    let db = Database::create(repo.clone(), seed_path, root.0.join("first.sqlite")).await?;
    tokio::time::sleep(Duration::from_millis(4300)).await;
    db.verify_reader().await?;

    fail_get.store(true, Ordering::Release);
    for _ in 0..10 {
        db.verify_reader().await?;
    }
    assert_eq!(failed_gets.load(Ordering::Relaxed), 0);
    fail_get.store(false, Ordering::Release);

    let mut replacement = repo.claim_at_startup().await?;
    db.verify_reader().await?;
    assert!(
        db.write(|tx| {
            tx.execute("INSERT INTO writes VALUES(1)", [])?;
            Ok(())
        })
        .await
        .is_err()
    );
    repo.verify_lease(&mut replacement).await?;
    assert_eq!(replacement.sequence(), 0);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the loopback S3 endpoint from tests/smoke/with-rustfs.py"]
async fn a_failed_publication_cannot_restore_over_a_successor() -> Result<()> {
    let root = Scratch::new()?;
    let seed_path = root.0.join("seed.sqlite");
    seed(&seed_path)?;
    let fail_put = Arc::new(AtomicBool::new(false));
    let (config, bucket) = s3_config()?;
    let client = Client::from_conf(
        config
            .interceptor(FailHeadCalls {
                fail_put: fail_put.clone(),
                fail_get: Arc::new(AtomicBool::new(false)),
                failed_puts: Arc::new(AtomicU64::new(0)),
                failed_gets: Arc::new(AtomicU64::new(0)),
            })
            .build(),
    );
    let repo = Repository::new(
        client,
        bucket,
        &Uuid::new_v4().simple().to_string(),
        Arc::new(CopyKey::derive("durable SQLite CI-only encryption secret")),
        Duration::from_secs(15),
    )?
    .for_app_volume(Some(Uuid::new_v4()), Duration::from_secs(1))?;
    let db = Database::create(repo.clone(), seed_path, root.0.join("first.sqlite")).await?;
    fail_put.store(true, Ordering::Release);
    assert!(
        db.write(|tx| {
            tx.execute("INSERT INTO writes VALUES(1)", [])?;
            Ok(())
        })
        .await
        .is_err()
    );
    assert!(db.needs_restore());
    assert!(db.read(|_| Ok(())).await.is_err());
    assert!(db.restore_confirmed().await.is_err());
    fail_put.store(false, Ordering::Release);
    let mut successor = repo.claim_at_startup().await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !db.is_stopped() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    assert!(db.restore_confirmed().await.is_err());
    assert!(db.is_stopped());
    repo.verify_lease(&mut successor).await?;
    assert_eq!(successor.sequence(), 0);
    Ok(())
}
