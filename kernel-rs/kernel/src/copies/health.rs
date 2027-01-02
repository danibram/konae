use super::{CopyConfig, CopyKey, Source, Target, normalize_prefix};
use crate::now_ms;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const GRACE_SECONDS: u64 = 300;
const FULL_CHECK_MS: u64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TargetReport {
    pub(super) last_attempt_at: Option<u64>,
    schedule_started_at: Option<u64>,
    pub(super) last_cut_at: Option<u64>,
    pub(super) last_success_at: Option<u64>,
    pub(super) last_copy_id: Option<String>,
    pub(super) last_error: Option<String>,
    #[serde(default)]
    pub(super) last_full_check_at: Option<u64>,
    #[serde(default)]
    pub(super) failures: u32,
    #[serde(default)]
    pub(super) failed_at: Option<u64>,
    #[serde(default)]
    pub(super) failed_apps: Vec<String>,
    pub(super) running: bool,
    #[serde(skip)]
    write_error: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestoreReceipt {
    copy_id: String,
    verified_at: u64,
}

pub(crate) fn status_directory(root: &Path) -> PathBuf {
    std::env::var_os("KONAE_COPY_HEALTH_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".copy-health"))
}

fn target_file(directory: &Path, target: &Target, endpoint: &str, bucket: &str) -> PathBuf {
    let identity = match target {
        Target::Directory(path) | Target::BlocksDirectory(path) => {
            let path = if path.as_os_str().is_empty() { Path::new(".") } else { path.as_path() };
            let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
            let identity: PathBuf = absolute.components().collect();
            json!(["directory", identity])
        }
        Target::S3 { prefix } | Target::BlocksS3 { prefix } => {
            json!(["s3", endpoint.trim_end_matches('/'), bucket, normalize_prefix(prefix)])
        }
        Target::Points => json!(["points", endpoint.trim_end_matches('/'), bucket]),
    };
    let hash = crate::digest(identity.to_string().as_bytes());
    directory.join(format!("{}-{hash}", target.kind()))
}

fn read_report<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    crate::optional_file(std::fs::read(path))?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(Into::into))
        .transpose()
}

#[derive(Default)]
pub struct CopyStatus {
    pub(crate) replica: super::disk::Replica,
    pub(super) stop: tokio::sync::watch::Sender<bool>,
    pub(crate) operations: Arc<tokio::sync::RwLock<()>>,
    pub generations: std::sync::Arc<tokio::sync::RwLock<()>>,
    pub(super) worker: tokio::sync::Mutex<super::cut::SourceCache>,
    interval_seconds: Option<u64>,
    reports: Mutex<HashMap<&'static str, TargetReport>>,
    ledger: Vec<Target>,
    pub(super) key: Option<Arc<CopyKey>>,
    paths: HashMap<&'static str, PathBuf>,
}

impl CopyStatus {
    pub fn new(config: Option<&CopyConfig>) -> Self {
        Self {
            interval_seconds: config.map(|config| config.interval.as_secs()),
            ledger: config.map(|config| config.targets.clone()).unwrap_or_default(),
            key: config.and_then(|_| CopyKey::from_env().ok().flatten()).map(Arc::new),
            ..Default::default()
        }
    }

    pub(crate) fn open(config: Option<&CopyConfig>, directory: &Path, endpoint: &str, bucket: &str) -> Self {
        let mut status = Self::new(config);
        for target in &status.ledger {
            let path = target_file(directory, target, endpoint, bucket);
            let mut report = match read_report::<TargetReport>(&path.with_extension("json")) {
                Ok(report) => report.unwrap_or_default(),
                Err(error) => TargetReport {
                    last_error: Some(format!("Could not read the saved copy status ({error}).")),
                    ..Default::default()
                },
            };
            if report.running {
                report.running = false;
                report.failed_at = report.last_attempt_at;
                report.failures = report.failures.saturating_add(1);
                report.last_error = Some("The Kernel stopped before recording a result for this attempt.".into());
            }
            status.reports.get_mut().unwrap().insert(target.kind(), report);
            status.paths.insert(target.kind(), path);
        }
        status
    }

    pub(crate) async fn shutdown(&self) {
        self.stop.send_replace(true);
        self.stop.closed().await;
    }

    pub(super) async fn record_live_restore(&self, target: &Target, copy_id: &str) -> Result<()> {
        let path = self.paths.get(target.kind()).context("Missing live restore target status path.")?;
        write_receipt(path.with_extension("restore.json"), copy_id).await
    }

    pub fn ledger_targets(&self) -> &[Target] {
        &self.ledger
    }

    pub fn key(&self) -> Option<&CopyKey> {
        self.key.as_deref()
    }

    pub(super) async fn initialize_schedule(&self, targets: &[Target], schedule_started_at: u64) {
        for target in targets {
            let kind = target.kind();
            let needs_baseline =
                self.reports.lock().unwrap_or_else(|err| err.into_inner()).get(kind).is_none_or(|report| {
                    report.schedule_started_at.is_none()
                        && report.last_attempt_at.is_none()
                        && report.last_cut_at.is_none()
                });
            if needs_baseline {
                self.update(kind, |report| {
                    report.schedule_started_at.get_or_insert(schedule_started_at);
                })
                .await;
            }
        }
    }

    pub(super) fn deadlines(
        &self,
        targets: &[Target],
        interval_ms: u64,
        now: u64,
        initial_local_tick: bool,
    ) -> Vec<u64> {
        if initial_local_tick {
            return vec![now; targets.len()];
        }
        let reports = self.reports.lock().unwrap_or_else(|err| err.into_inner());
        targets
            .iter()
            .map(|target| {
                if let Some(report) = reports.get(target.kind()).filter(|r| {
                    r.last_error.is_some() && r.last_success_at.is_none_or(|at| Some(at) < r.last_attempt_at)
                }) {
                    let delay = match report.failures {
                        0 | 1 => 60_000,
                        2 => 300_000,
                        _ => 900_000,
                    };
                    if let Some(failed) = report.failed_at.or(report.last_attempt_at) {
                        return failed.saturating_add(interval_ms.min(delay));
                    }
                }
                let baseline = reports
                    .get(target.kind())
                    .and_then(|report| report.last_cut_at.max(report.last_attempt_at).max(report.schedule_started_at))
                    .unwrap_or(now);
                baseline.saturating_add(interval_ms)
            })
            .collect()
    }

    pub(super) async fn finish_attempt(
        &self,
        kind: &'static str,
        error: Option<String>,
        at: u64,
        failed_apps: Option<Vec<String>>,
    ) {
        self.update(kind, |report| {
            report.running = false;
            report.failed_at = error.as_ref().map(|_| at);
            report.failures = if error.is_some() { report.failures.saturating_add(1) } else { 0 };
            report.last_error = error;
            if let Some(failed_apps) = failed_apps {
                report.failed_apps = failed_apps;
            }
        })
        .await;
    }

    /// Whether the next copy must download the live history and every stored object again.
    pub(super) fn full_check_due(&self, kind: &str) -> bool {
        let reports = self.reports.lock().unwrap_or_else(|err| err.into_inner());
        reports
            .get(kind)
            .and_then(|report| report.last_full_check_at)
            .is_none_or(|at| now_ms().saturating_sub(at) >= FULL_CHECK_MS)
    }

    pub(super) async fn update(&self, kind: &'static str, change: impl FnOnce(&mut TargetReport)) {
        let report = {
            let mut reports = self.reports.lock().unwrap_or_else(|err| err.into_inner());
            let report = reports.entry(kind).or_default();
            change(report);
            report.clone()
        };
        if let Some(path) = self.paths.get(kind) {
            let result = crate::write_atomic(
                &path.with_extension("json"),
                &serde_json::to_vec(&report).expect("serializable status"),
            )
            .await;
            let error = result.err().map(|error| format!("Could not save the {kind} copy status ({error})."));
            if let Some(error) = &error {
                eprintln!("{error}");
            }
            self.reports.lock().unwrap_or_else(|err| err.into_inner()).entry(kind).or_default().write_error = error;
        }
    }

    pub fn health(&self) -> Value {
        self.health_at(now_ms())
    }

    pub(super) fn health_at(&self, now: u64) -> Value {
        let reports = self.reports.lock().unwrap_or_else(|err| err.into_inner());
        let mut alerts = Vec::new();
        let max_age = self.interval_seconds.unwrap_or(0).saturating_add(GRACE_SECONDS).saturating_mul(1000);
        let targets = self.ledger.iter().map(|target| {
            let kind = target.kind();
            let report = reports.get(kind).cloned().unwrap_or_default();
            let age = report.last_cut_at.map(|cut| now.saturating_sub(cut));
            let stale = age.is_none_or(|age| age > max_age);
            let mut problems = Vec::new();
            if let Some(error) = &report.last_error {
                problems.push(format!("The last copy to the {kind} target failed: {error}"));
            }
            if let Some(error) = report.write_error { problems.push(error); }
            if stale {
                problems.push(match age {
                    None => format!("The {kind} target has no recorded complete copy."),
                    Some(age) => format!("The latest complete {kind} copy has a cut {age} ms old. The limit is {max_age} ms."),
                });
            }
            let receipt = self.paths.get(kind).and_then(|path| {
                match read_report::<RestoreReceipt>(&path.with_extension("restore.json")) {
                    Ok(receipt) => receipt,
                    Err(error) => {
                        problems.push(format!("Could not read the verified restore for {kind} ({error})."));
                        None } } });
            alerts.extend(problems.iter().cloned());
            json!({
                "kind": kind,
                "encrypted": kind == "points" || matches!(kind, "s3" | "directory-v3" | "s3-v3") && self.key.is_some(),
                "lastAttemptAt": report.last_attempt_at,
                "lastCutAt": report.last_cut_at,
                "lastSuccessAt": report.last_success_at,
                "lastCopyId": report.last_copy_id,
                "lastError": report.last_error,
                "lastFullCheckAt": report.last_full_check_at,
                "failedAppCount": report.failed_apps.len(),
                "inProgress": report.running,
                "cutAgeMs": age,
                "stale": stale,
                "alert": (!problems.is_empty()).then(|| problems.join(" ")),
                "lastVerifiedRestoreAt": receipt.as_ref().map(|receipt| receipt.verified_at),
                "lastVerifiedRestoreCopyId": receipt.map(|receipt| receipt.copy_id),
            }) }).collect::<Vec<_>>();
        json!({
            "targets": targets, "intervalSeconds": self.interval_seconds,
            "maxCutAgeMs": self.interval_seconds.map(|_| max_age),
            "alert": (!alerts.is_empty()).then(|| alerts.join(" ")),
        })
    }
}

pub(super) async fn record_restore(source: &Source, directory: &Path, copy_id: &str) -> Result<()> {
    let path = match source {
        Source::Directory(root) => {
            let target = if super::blocks::source_identity(source).is_some() {
                Target::BlocksDirectory(super::blocks::resolve_existing_ancestors(root)?)
            } else {
                let root =
                    if root.join(super::MANIFEST).is_file() { root.parent().unwrap_or(Path::new(".")) } else { root };
                Target::Directory(root.to_owned())
            };
            target_file(directory, &target, "", "")
        }
        Source::S3 { bucket, prefix, .. } => {
            let target = if super::blocks::source_identity(source).is_some() {
                Target::BlocksS3 { prefix: prefix.clone() }
            } else {
                Target::S3 { prefix: prefix.clone() }
            };
            target_file(
                directory,
                &target,
                &crate::file_store::env_var("KONAE_S3_ENDPOINT").unwrap_or_default(),
                bucket,
            )
        }
    }
    .with_extension("restore.json");
    write_receipt(path, copy_id).await
}

pub(super) async fn record_point_restore(
    directory: &Path,
    storage: &crate::app_recovery::StorageConfig,
    name: &str,
) -> Result<()> {
    let path = target_file(directory, &Target::Points, &storage.s3.endpoint, &storage.s3.bucket);
    write_receipt(path.with_extension("restore.json"), name).await
}

async fn write_receipt(path: PathBuf, copy_id: &str) -> Result<()> {
    let receipt = RestoreReceipt { copy_id: copy_id.to_owned(), verified_at: now_ms() };
    crate::write_atomic(&path, &serde_json::to_vec(&receipt)?).await.with_context(|| {
        format!("Copy {copy_id} was restored. Could not save its verified restore receipt to {}", path.display())
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn schedule_deadlines_survive_restarts_and_track_each_target() {
        let root = std::env::temp_dir().join(format!("copy-deadlines-{}", uuid::Uuid::new_v4()));
        let config = CopyConfig {
            targets: vec![Target::Directory(root.join("copies")), Target::S3 { prefix: "backup".into() }],
            interval: std::time::Duration::from_secs(60),
        };
        let open = || CopyStatus::open(Some(&config), &root, "https://s3.test", "backup");
        let status = open();
        status.initialize_schedule(&config.targets, 100_000).await;
        assert_eq!(status.deadlines(&config.targets, 60_000, 100_000, false), [160_000, 160_000]);

        let status = open();
        status.initialize_schedule(&config.targets, 150_000).await;
        assert_eq!(status.deadlines(&config.targets, 60_000, 150_000, false), [160_000, 160_000]);
        status
            .update("directory", |report| {
                report.last_cut_at = Some(161_000);
                report.last_attempt_at = Some(160_000);
            })
            .await;
        status
            .update("s3", |report| {
                report.last_attempt_at = Some(160_000);
                report.running = true;
            })
            .await;

        let status = open();
        status.initialize_schedule(&config.targets, 200_000).await;
        assert_eq!(status.deadlines(&config.targets, 60_000, 251_000, false), [221_000, 220_000]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn only_failed_destinations_retry_from_completion_and_reset_on_success() {
        let root = std::env::temp_dir().join(format!("copy-retry-{}", uuid::Uuid::new_v4()));
        let config = CopyConfig {
            targets: vec![Target::Directory(root.join("copies")), Target::S3 { prefix: "backup".into() }],
            interval: std::time::Duration::from_secs(3600),
        };
        let open = || CopyStatus::open(Some(&config), &root, "https://s3.test", "backup");
        open().initialize_schedule(&config.targets, 100_000).await;
        for (i, delay) in [60_000, 300_000, 900_000, 900_000].into_iter().enumerate() {
            let at = 300_000 + i as u64 * 1_000_000;
            open().finish_attempt("s3", Some("timeout".into()), at, None).await;
            assert_eq!(open().deadlines(&config.targets, 3_600_000, at, false), [3_700_000, at + delay]);
            assert_eq!(open().deadlines(&config.targets, 10_000, at, false)[1], at + 10_000);
        }
        open().update("s3", |r| r.last_cut_at = Some(5_000_000)).await;
        open().finish_attempt("s3", None, 5_000_001, Some(vec![])).await;
        assert_eq!(open().deadlines(&config.targets, 3_600_000, 5_000_002, false)[1], 8_600_000);
        open().finish_attempt("s3", Some("timeout".into()), 9_000_000, None).await;
        assert_eq!(open().deadlines(&config.targets, 3_600_000, 9_000_000, false)[1], 9_060_000);
        open()
            .update("s3", |r| {
                r.last_attempt_at = Some(9_100_000);
                r.last_cut_at = Some(9_100_001);
                r.last_success_at = Some(9_100_002);
            })
            .await;
        open().finish_attempt("s3", Some("could not prune".into()), 9_100_003, None).await;
        assert_eq!(open().deadlines(&config.targets, 3_600_000, 9_100_003, false)[1], 12_700_001);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn local_schedule_can_run_immediately_on_startup() {
        let status = CopyStatus::default();
        let targets = [Target::Directory("copies".into())];
        status.initialize_schedule(&targets, 100_000).await;
        assert_eq!(status.deadlines(&targets, 60_000, 100_000, true), [100_000]);
        status
            .update("directory", |report| {
                report.last_cut_at = Some(101_000);
            })
            .await;
        assert_eq!(status.deadlines(&targets, 60_000, 110_000, true), [110_000]);
        assert_eq!(status.deadlines(&targets, 60_000, 110_000, false), [161_000]);
    }

    #[test]
    fn a_copy_named_from_its_parent_records_the_same_directory() {
        let path = |root: &Path| target_file(Path::new("reports"), &Target::Directory(root.to_owned()), "", "");
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(path(Path::new("")), path(&cwd));
        assert_eq!(path(&cwd.join("copies/")), path(&cwd.join("copies")));
    }
}
