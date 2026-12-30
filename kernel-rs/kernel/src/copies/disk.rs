mod authority;
mod confirmation;
pub(crate) use authority::promote;
pub(crate) use confirmation::{Replica, RequireReplica};
mod operator;
mod revocations;

use super::*;
use crate::{app_recovery::{StorageConfig, Store}, file_store};
use konae_backup::blocks::{DEFAULT_PAGES, Repository, valid_repository};
pub(crate) use operator::command;
use revocations::flush_revocations;
pub(crate) use revocations::queue_revocation;
use serde_json::json;
use std::fs;
use tokio::sync::watch;

const MARKER: &str = ".disk-async.json";
const STATUS: &str = ".disk-status.json";

pub(crate) fn selected() -> bool {
    std::env::var("KONAE_STORAGE_MODE").as_deref() == Ok("disk-async")
}

pub(crate) fn enabled() -> Result<bool> {
    ensure!(
        selected()
            || [
                "KONAE_STORAGE_MODE",
                "KONAE_STORAGE_S3_SCOPE",
                "KONAE_STORAGE_SYNC_SECONDS",
                confirmation::SELECTOR,
            ]
            .iter()
            .all(|n| std::env::var_os(n).is_none()),
        "Use KONAE_STORAGE_MODE=disk-async for asynchronous replication."
    );
    Ok(selected())
}

struct Config {
    remote: StorageConfig,
    scope: String,
    interval: u64,
}

impl Config {
    fn read() -> Result<Self> {
        ensure!(enabled()?, "Set KONAE_STORAGE_MODE=disk-async.");
        ensure!(
            std::env::var_os("KONAE_STORAGE_BOOTSTRAP").is_none(),
            "Unset KONAE_STORAGE_BOOTSTRAP for disk-async."
        );
        ensure!(
            !file_store::S3Settings::configured(&file_store::env_var, "KONAE_S3"),
            "Disk replication requires local files."
        );
        ensure!(
            ["KONAE_COPY_S3", "KONAE_COPY_V3_S3"]
                .iter()
                .all(|name| std::env::var_os(name).is_none()),
            "Remove separate remote copy targets before enabling disk replication."
        );
        let remote = StorageConfig::connection()?
            .context("Set KONAE_STORAGE_SECRET and KONAE_STORAGE_S3_* for disk replication.")?;
        let scope = crate::env("KONAE_STORAGE_S3_SCOPE", "all");
        ensure!(
            matches!(scope.as_str(), "all" | "databases" | "assets"),
            "Expected databases, assets or all."
        );
        let interval = crate::env("KONAE_STORAGE_SYNC_SECONDS", "60").parse()?;
        ensure!(
            (1..=86400).contains(&interval),
            "Set a replication interval between 1 and 86400 seconds."
        );
        Ok(Self {
            remote,
            scope,
            interval,
        })
    }

    fn binding(&self, root: &Path, id: &str) -> Result<Value> {
        let volume = fs::read_to_string(root.join(file_store::KERNEL_LOCK_FILE))?;
        uuid::Uuid::parse_str(&volume)?;
        ensure!(valid_repository(id), "Invalid disk repository.");
        Ok(
            json!({"version":2,"mode":"disk-async","volume":volume,"repository":id,
            "providerVolume":std::env::var("KONAE_STORAGE_VOLUME_ID").ok(),
            "root":authority::identity(root)?, "authority":authority::identity(&authority::directory(root)?)?,
            "scope":self.scope,"endpoint":self.remote.s3.endpoint,"bucket":self.remote.s3.bucket,
            "key":self.remote.key.fingerprint()}),
        )
    }

    fn check(&self, root: &Path) -> Result<String> {
        let marker: Value = serde_json::from_slice(&fs::read(root.join(MARKER))
            .context("Missing disk enrollment. Check the volume or run storage-migrate init on a fresh directory.")?)?;
        let id = marker["repository"]
            .as_str()
            .context("Missing repository ID.")?;
        ensure!(
            self.binding(root, id)? == marker,
            "Disk volume, scope, destination or secret does not match enrollment."
        );
        Ok(id.into())
    }

    async fn enroll(&self, root: &Path, stage: &Path, id: &str) -> Result<()> {
        crate::write_atomic(
            &stage.join(MARKER),
            &serde_json::to_vec(&self.binding(root, id)?)?,
        )
        .await?;
        Ok(())
    }

    fn source(&self, id: &str) -> Result<Source> {
        ensure!(valid_repository(id), "Invalid repository ID.");
        Ok(Source::S3 {
            client: file_store::s3_client(&self.remote.s3),
            bucket: self.remote.s3.bucket.clone(),
            prefix: format!("disk-v1/{}/{id}/", self.scope),
        })
    }
}

pub(crate) fn enrolled_writer_lock(root: &Path) -> Result<Option<fs::File>> {
    if root.join(MARKER).try_exists()? {
        writer_lock(root)
    } else {
        Ok(None)
    }
}

pub(crate) fn writer_lock(root: &Path) -> Result<Option<fs::File>> {
    if !selected() {
        ensure!(
            !root.join(MARKER).try_exists()?,
            "This volume requires disk-async."
        );
        return Ok(None);
    }
    let guard = authority::lock(root)?;
    if root.join(MARKER).try_exists()? {
        admit(root)?;
    }
    Ok(Some(guard))
}

pub(crate) fn admit(root: &Path) -> Result<()> {
    if enabled()? {
        let c = Config::read()?;
        let id = c.check(root)?;
        if recovery::hold(root).is_none() {
            authority::check(root, &c, &id)?;
        }
    } else {
        ensure!(
            !root.join(MARKER).try_exists()?,
            "This volume requires its disk-async configuration."
        );
    }
    Ok(())
}

struct Scope<'a>(&'a Installation, &'a str);
impl PathScope for Scope<'_> {
    fn allows(&self, path: &str) -> bool {
        match self.1 {
            "all" => {
                self.0.allows(path)
                    || path == authority::POSITION
                    || crate::installation::configuration::FILES.contains(&path)
            }
            "databases" => self.sqlite_image(path),
            "assets" => matches!(
                path.split('/').take(4).collect::<Vec<_>>().as_slice(),
                ["apps", _, "dist" | "server", _] | ["apps", _, "data", "files"]
            ),
            _ => false,
        }
    }
    fn sqlite_image(&self, path: &str) -> bool {
        self.0.sqlite_image(path)
    }
}

async fn publish(state: &AppState, c: &Config, id: &str) -> Result<Value> {
    let source = c.source(id)?;
    let repo = Repository::new(&source, id, &c.remote.key)?;
    let scope = Scope(&state.installation, &c.scope);
    repo.points()
        .await
        .context("Replica unreachable before capture")?;
    let position = authority::position(&authority::check(&state.data_root, c, id)?);
    ensure!(
        crate::package::free_bytes(&state.data_root)? > 64 * 1024 * 1024,
        "Less than 64 MiB free on the primary volume."
    );
    let stage = Staging(
        state
            .data_root
            .join(".disk-staging")
            .join(uuid::Uuid::new_v4().to_string()),
    );
    let mut worker = state.copies.worker.lock().await;
    crate::private_dir_builder()
        .recursive(true)
        .create(&stage.0)?;
    let (at, files) = cut::stage_with_storage(
        state,
        &stage.0,
        &HashMap::new(),
        &mut worker,
        None,
        c.scope == "all",
    )
    .await?;
    drop(worker);
    if c.scope == "all" {
        authority::capture(&stage.0, &position)?;
    }
    let mut cut = finish_staging(&stage.0, at, files).await?;
    cut.manifest.files.retain(|file| scope.allows(&file.path));
    cut.legacy_blobs.retain(|path, _| scope.allows(path));
    authority::check(&state.data_root, c, id)?;
    let stats = repo
        .publish(
            &stage.0,
            &cut.manifest,
            &scope,
            DEFAULT_PAGES,
            &cut.legacy_blobs,
        )
        .await?;
    let point = repo.open(&cut.manifest.copy_id, &scope).await?;
    point.close().await?;
    let retention = repo.prune(&scope, now_ms(), &cut.manifest.copy_id).await;
    if let Err(error) = &retention {
        eprintln!("Disk retention pending: {error:#}");
    }
    Ok(
        json!({"retentionPending":retention.is_err(),"id":cut.manifest.copy_id,"cutAt":cut.manifest.created_at,"files":cut.manifest.files.len(),"stats":stats}),
    )
}

async fn sync(state: &AppState, c: &Config, id: &str) -> Result<()> {
    let path = state.data_root.join(STATUS);
    let mut report: Value = crate::optional_file(fs::read(&path))?
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(Value::is_object)
        .unwrap_or(json!({}));
    report["repository"] = json!(id);
    report["scope"] = json!(c.scope);
    report["attemptAt"] = json!(now_ms());
    report["state"] = json!("running");
    crate::write_atomic(&path, &serde_json::to_vec(&report)?).await?;
    let result = publish(state, c, id).await;
    match &result {
        Ok(point) => {
            report["point"] = point.clone();
            report["state"] = json!("confirmed");
            report["failures"] = json!(0);
            report["confirmedAt"] = json!(now_ms());
        }
        Err(_) => {
            report["state"] = json!("retrying");
            report["failures"] = json!(report["failures"].as_u64().unwrap_or(0).saturating_add(1));
        }
    }
    crate::write_atomic(&path, &serde_json::to_vec(&report)?).await?;
    result.map(|_| ())
}

pub(crate) fn spawn(state: AppState) {
    state.copies.replica.started.get_or_init(|| {
        let stopping = state.copies.stop.subscribe();
        tokio::spawn(run(state.clone(), stopping));
    });
}

async fn run(state: AppState, mut stopping: watch::Receiver<bool>) {
    if *stopping.borrow() || recovery::hold(&state.data_root).is_some() {
        return;
    }
    revocations::spawn(state.data_root.clone());
    let mut retry = 1u64;
    while !*stopping.borrow() {
        let attempt = tokio::spawn(replicate(state.clone()))
            .await
            .context("Disk replication worker stopped")
            .and_then(|v| v);
        let delay = match attempt {
            Ok(interval) => {
                retry = 1;
                interval
            }
            Err(error) => {
                eprintln!("Disk replication pending: {error:#}");
                retry = (retry * 2).min(60);
                retry / 2 + (uuid::Uuid::new_v4().as_u128() as u64 % (retry / 2 + 1))
            }
        };
        let wait = state.copies.replica.wait(Duration::from_secs(delay));
        if wait_unless_stopping(&mut stopping, wait).await.is_none() {
            return;
        }
    }
}

async fn replicate(state: AppState) -> Result<u64> {
    state.copies.replica.attempt(async {
        let config = Config::read()?;
        let id = config.check(&state.data_root)?;
        clean_staging(&state.data_root)?;
        sync(&state, &config, &id).await?;
        Ok(config.interval)
    }).await
}

fn clean_staging(root: &Path) -> Result<()> {
    let path = root.join(".disk-staging");
    if path.try_exists()? {
        ensure!(
            path.symlink_metadata()?.is_dir(),
            "Unexpected replication staging path."
        );
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            ensure!(
                entry.file_type()?.is_dir()
                    && uuid::Uuid::parse_str(&entry.file_name().to_string_lossy()).is_ok(),
                "Unknown replication scratch directory."
            );
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

pub(crate) fn health(root: &Path) -> Value {
    if !selected() {
        return Value::Null;
    }
    if recovery::hold(root).is_some() {
        return json!({"state":"maintenance"});
    }
    let report: Value = fs::read(root.join(STATUS))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let age = report["point"]["cutAt"]
        .as_u64()
        .map(|cut| now_ms().saturating_sub(cut) / 1000);
    json!({"retentionPending":report["point"]["retentionPending"],"state":report["state"].as_str().unwrap_or("pending"),"scope":crate::env("KONAE_STORAGE_S3_SCOPE","all"),
        "lastCutAgeSeconds":age,"failures":report["failures"],"freeBytes":crate::package::free_bytes(root).ok()})
}
