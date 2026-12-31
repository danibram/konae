pub(crate) mod blocks;
mod bucket_image;
mod conversion;
mod cut;
pub(crate) mod disk;
#[cfg(unix)]
pub(crate) mod live;
pub(crate) use conversion::convert_targets;
pub(crate) mod operation;
pub(crate) mod points;
pub use operation::Pending;
pub(crate) mod deleted_projects;
pub(crate) mod history;
pub(crate) mod layout_conversion;
mod layout_retirement;
mod local_only;
mod portable;
mod validation;
use portable::RestoreSource;
#[cfg(test)]
mod history_tests;

use crate::installation::Installation;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{AppState, layout, list_s3_keys, now_ms, read_s3_bytes, recovery};
use anyhow::{Context, Result, bail, ensure};
#[cfg(test)]
use aws_sdk_s3::{Client as S3Client, primitives::ByteStream};
pub use konae_backup::{checksum_file, civil_from_days};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
#[cfg(test)]
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::collections::HashSet;

pub fn vacuum_into(source: &Path, destination: &Path) -> Result<()> {
    let fence = crate::app_recovery::open_read_only(source)?;
    konae_backup::vacuum_into(source, destination)?;
    fence.verify_read()
}
use konae_backup::{
    CopyReader, MANIFEST, Manifest, ManifestCache, ManifestFile, PathScope, S3CopyTarget, Source, VerifiedObjects,
    check_sealed, copy_id, newest_authentic_copy, normalize_prefix, parse_copy_id, prune_directory, prune_s3_cached,
    read_manifest, send_to_directory, send_to_s3, send_to_s3_reusing, verified_bytes,
};
#[cfg(test)]
use konae_backup::{
    DAY_MS, MAX_MANIFEST_BYTES, encode_manifest, expired_copies, list_files, manifest_cache_key, sealed_manifest,
};

impl PathScope for Installation {
    fn allows(&self, path: &str) -> bool {
        self.holds(path) || path.starts_with("apps/") || portable::is_draft(path)
    }

    fn sqlite_image(&self, path: &str) -> bool {
        let mut parts = path.split('/');
        self.holds(path)
            || matches!((parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
            (Some("apps"), Some(_), Some("data"), Some(name), None) if crate::layout::DEPLOYMENT_DATABASES.contains(&name))
    }
}

pub const S3_PREFIX: &str = "copies/";
const DEFAULT_INTERVAL_SECONDS: u64 = 3600;

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Directory(PathBuf),
    BlocksDirectory(PathBuf),
    BlocksS3 {
        prefix: String,
    },
    S3 {
        prefix: String,
    },
    /// Restore points beside the data of each app, for storage layout 2.
    Points,
}

impl Target {
    fn kind(&self) -> &'static str {
        match self {
            Target::Directory(_) => "directory",
            Target::BlocksDirectory(_) => "directory-v3",
            Target::BlocksS3 { .. } => "s3-v3",
            Target::S3 { .. } => "s3",
            Target::Points => "points",
        }
    }
}

#[derive(Clone, Debug)]
pub struct CopyConfig {
    pub targets: Vec<Target>,
    pub interval: Duration,
}

impl CopyConfig {
    pub fn from_env(data_root: &Path, s3_configured: bool) -> Result<Option<Self>> {
        let mut config = Self::configured(data_root, s3_configured)?;
        if let Some(config) = &mut config
            && config.targets.iter().any(|target| matches!(target, Target::S3 { .. }))
            && crate::app_recovery::StorageConfig::from_env()?.is_some_and(|storage| storage.has_points())
        {
            for target in config.targets.iter_mut().filter(|target| matches!(target, Target::S3 { .. })) {
                *target = Target::Points;
            }
        }
        Ok(config)
    }

    /// The targets as the environment names them.
    fn configured(data_root: &Path, s3_configured: bool) -> Result<Option<Self>> {
        let key = CopyKey::from_env()?;
        let get = crate::file_store::env_var;
        let blocks = blocks::targets(data_root, s3_configured, key.is_some())?;
        let copy_s3 = get("KONAE_COPY_S3")
            .or_else(|| get("KONAE_STORAGE_S3_BUCKET").filter(|_| !disk::selected()).map(|_| "1".into()));
        Self::parse(
            blocks,
            get("KONAE_COPY_DIR").as_deref(),
            copy_s3.as_deref(),
            get("KONAE_COPY_INTERVAL_SECONDS").as_deref(),
            data_root,
            s3_configured,
        )
    }

    fn parse(
        mut targets: Vec<Target>,
        directory: Option<&str>,
        copy_s3: Option<&str>,
        interval: Option<&str>,
        data_root: &Path,
        s3_configured: bool,
    ) -> Result<Option<Self>> {
        if let Some(directory) = directory {
            let directory = std::path::absolute(directory)?;
            let data_root = std::path::absolute(data_root)?;
            ensure!(
                !directory.starts_with(&data_root) && !data_root.starts_with(&directory),
                "KONAE_COPY_DIR must be outside KONAE_DATA_DIR, on another disk."
            );
            for target in &targets {
                if let Target::BlocksDirectory(v3) = target {
                    let legacy = blocks::resolve_existing_ancestors(&directory)?;
                    ensure!(
                        !legacy.starts_with(v3) && !v3.starts_with(&legacy),
                        "Choose separate directory trees for legacy and v3 copies."
                    );
                }
            }
            targets.push(Target::Directory(directory));
        }
        match copy_s3 {
            None => {}
            Some("1") => {
                ensure!(
                    s3_configured,
                    "KONAE_COPY_S3=1 needs a configured copy destination. Set KONAE_COPY_S3_BUCKET and its endpoint and keys, or configure the legacy KONAE_S3_BUCKET settings."
                );
                targets.push(Target::S3 { prefix: S3_PREFIX.into() });
            }
            Some(_) => bail!("KONAE_COPY_S3 must be 1 when set."),
        }
        if targets.is_empty() {
            return Ok(None);
        }
        let seconds = match interval {
            Some(value) => value
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|seconds| *seconds > 0)
                .context("KONAE_COPY_INTERVAL_SECONDS must be a whole number of seconds above zero.")?,
            None => DEFAULT_INTERVAL_SECONDS,
        };
        Ok(Some(Self { targets, interval: Duration::from_secs(seconds) }))
    }
}

mod key;
pub use key::CopyKey;

mod health;
pub use health::CopyStatus;
pub(crate) use health::status_directory;

async fn wait_unless_stopping<T>(
    stopping: &mut tokio::sync::watch::Receiver<bool>,
    wait: impl Future<Output = T>,
) -> Option<T> {
    let value = tokio::select! {
        _ = stopping.wait_for(|stop| *stop) => return None,
        value = wait => value,
    };
    (!*stopping.borrow()).then_some(value)
}

pub fn spawn_schedule(state: AppState, config: CopyConfig) {
    let mut stopping = state.copies.stop.subscribe();
    tokio::spawn(async move {
        {
            let Some(_worker) = wait_unless_stopping(&mut stopping, state.copies.worker.lock()).await else { return };
            let stale = state.data_root.join(".copy-staging");
            if let Err(e) = tokio::fs::remove_dir_all(stale).await
                && e.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!("Could not remove old copy staging: {e}");
            }
            state.copies.initialize_schedule(&config.targets, now_ms()).await;
        }
        let interval_ms = config.interval.as_millis().min(u64::MAX as u128) as u64;
        let durable = !disk::selected() && crate::file_store::env_var("KONAE_STORAGE_S3_BUCKET").is_some();
        let mut initial_local_tick = !durable;
        loop {
            let now = now_ms();
            let deadlines = state.copies.deadlines(&config.targets, interval_ms, now, initial_local_tick);
            initial_local_tick = false;
            let due = config
                .targets
                .iter()
                .zip(&deadlines)
                .filter(|(_, deadline)| **deadline <= now)
                .map(|(target, _)| target.clone())
                .collect::<Vec<_>>();
            if due.is_empty() {
                let Some(next) = deadlines.into_iter().min() else { return };
                let sleep = tokio::time::sleep(Duration::from_millis(next.saturating_sub(now)));
                if wait_unless_stopping(&mut stopping, sleep).await.is_none() {
                    return;
                }
            } else {
                let Some(mut worker) = wait_unless_stopping(&mut stopping, state.copies.worker.lock()).await else {
                    return;
                };
                let _ = run_copy_locked(&state, &due, &mut worker).await;
            }
        }
    });
}

#[derive(Clone, Serialize, Deserialize)]
struct CopyState {
    files: Vec<ManifestFile>,
    #[serde(default)]
    s3_manifests: HashMap<String, Manifest>,
    #[serde(default)]
    s3_verified: VerifiedObjects,
}

struct StagedCopy {
    manifest: Manifest,
    legacy_blobs: HashMap<String, String>,
    checked_files: Vec<cut::CheckedFile>,
}

pub async fn run_copy(state: &AppState, targets: &[Target]) -> Result<String> {
    let mut worker = state.copies.worker.lock().await;
    run_copy_locked(state, targets, &mut worker).await
}

async fn run_copy_locked(
    state: &AppState,
    targets: &[Target],
    source_cache: &mut tokio::sync::MutexGuard<'_, cut::SourceCache>,
) -> Result<String> {
    let started = now_ms();
    for target in targets {
        state
            .copies
            .update(target.kind(), |report| {
                report.last_attempt_at = Some(started);
                report.running = true;
            })
            .await;
    }
    let staging_root = state.data_root.join(".copy-staging");
    let staging = staging_root.join(uuid::Uuid::new_v4().to_string());
    let _scratch = Staging(staging.clone());
    let mut cache = ManifestCache::new();
    let mut verified = VerifiedObjects::new();
    let points = Target::Points;
    let full_check = targets.iter().any(|target| *target != points && state.copies.full_check_due(target.kind()));
    let staged = if targets.iter().all(|target| *target == points) {
        None
    } else {
        Some(stage_copy(state, &staging, &mut cache, &mut verified, source_cache, full_check).await)
    };
    if full_check && targets.iter().any(|target| matches!(target, Target::S3 { .. })) {
        verified.clear();
    }
    let cut_at = staged.as_ref().and_then(|staged| staged.as_ref().ok()).map_or(started, |s| s.manifest.created_at);
    let id = copy_id(cut_at);
    let mut failures = Vec::new();
    let mut published = false;
    for target in targets {
        let kind = target.kind();
        let staged = staged.as_ref().filter(|_| *target != points);
        let outcome = match staged {
            Some(Err(error_value)) => Err(anyhow::anyhow!("the snapshot failed: {error_value:#}")),
            _ => match recovery::start_with_key(target, state.copy_client(), state.copy_bucket(), state.copies.key())
                .await
            {
                Err(error_value) => Err(error_value.context("the revocation record could not be started")),
                Ok(()) => match staged {
                    Some(Ok(staged)) => send(state, target, &staging, staged, &id, &mut cache, &mut verified).await,
                    _ => points::publish(state, &id).await,
                },
            },
        };
        let failed_apps = match &outcome {
            Ok(()) => Some(Vec::new()),
            Err(error) => error
                .downcast_ref::<blocks::AppJobFailures>()
                .map(|jobs| jobs.0.iter().map(|(app, _)| app.clone()).collect()),
        };
        let result = match outcome {
            Ok(()) => {
                published = true;
                state
                    .copies
                    .update(kind, |report| {
                        report.last_cut_at = Some(cut_at);
                        report.last_success_at = Some(now_ms());
                        report.last_copy_id = Some(id.clone());
                        report.last_error = None;
                        if full_check && *target != points {
                            report.last_full_check_at = Some(now_ms());
                        }
                    })
                    .await;
                prune(state, target, &id, &mut cache).await.context("The copy is complete but pruning failed")
            }
            Err(error) => {
                // One app that could not be saved must not keep what the others deleted.
                if *target == points
                    && error.is::<blocks::AppJobFailures>()
                    && let Err(error) = points::sweep(state).await
                {
                    eprintln!("{error:#}");
                }
                Err(error)
            }
        };
        let error = match result {
            Ok(pruned) => {
                if *target == points {
                    println!("Restore point {id} is complete; removed {pruned} unused objects.");
                } else {
                    println!("Copy {id} sent to the {kind} target; pruned {pruned} old copies.");
                }
                None
            }
            Err(error) => {
                let message = format!("{error:#}");
                eprintln!("Copy {id} to the {kind} target failed: {message}");
                failures.push(format!("{kind}: {message}"));
                if error.is::<blocks::AppJobFailures>() {
                    Some("One or more app copies failed. See the Kernel log for details.".into())
                } else {
                    Some(message)
                }
            }
        };
        state.copies.finish_attempt(kind, error, now_ms(), failed_apps).await;
    }
    if published && let Some(Ok(staged)) = staged {
        if let Err(error) = source_cache.keep(&staging, staged.checked_files) {
            eprintln!("Could not retain verified file versions for the next copy: {error:#}");
        }
        let saved = CopyState {
            files: staged.manifest.files,
            s3_manifests: cache
                .into_iter()
                .filter_map(|(key, result)| result.ok().map(|manifest| (key, manifest)))
                .collect(),
            s3_verified: verified,
        };
        crate::write_atomic(&state.data_root.join(".copy-state.json"), &serde_json::to_vec(&saved)?).await?;
    }
    if failures.is_empty() { Ok(id) } else { bail!("{}", failures.join("; ")) }
}

async fn send(
    state: &AppState,
    target: &Target,
    staging: &Path,
    staged: &StagedCopy,
    id: &str,
    cache: &mut ManifestCache,
    verified: &mut VerifiedObjects,
) -> Result<()> {
    match target {
        Target::BlocksDirectory(_) | Target::BlocksS3 { .. } => blocks::publish(state, target, staging, staged).await,
        Target::Directory(directory) => {
            let (staging, directory, id, manifest) =
                (staging.to_owned(), directory.clone(), id.to_owned(), staged.manifest.clone());
            let legacy = staged.legacy_blobs.clone();
            let installation = state.installation.clone();
            tokio::task::spawn_blocking(move || {
                send_to_directory(&staging, &directory, &id, &manifest, &legacy, installation.as_ref())
            })
            .await?
        }
        Target::S3 { prefix } => {
            let client = state.copy_client().context("Copy S3 is not configured.")?;
            let target = S3CopyTarget {
                client,
                bucket: state.copy_bucket(),
                prefix,
                key: state.copies.key().map(CopyKey::files),
            };
            send_to_s3_reusing(
                target,
                staging,
                &staged.manifest,
                id,
                cache,
                &staged.legacy_blobs,
                state.installation.as_ref(),
                verified,
            )
            .await
        }
        Target::Points => bail!("A restore point sends no files."),
    }
}

async fn prune(state: &AppState, target: &Target, id: &str, cache: &mut ManifestCache) -> Result<usize> {
    match target {
        Target::BlocksDirectory(_) | Target::BlocksS3 { .. } => blocks::prune(state, target, id).await,
        Target::Directory(directory) => {
            let directory = directory.clone();
            tokio::task::spawn_blocking(move || prune_directory(&directory, now_ms())).await?
        }
        Target::S3 { prefix } => {
            let s3 = state.copy_client().context("Copy S3 is not configured.")?;
            prune_s3_cached(s3, state.copy_bucket(), prefix, id, now_ms(), cache).await
        }
        Target::Points => points::sweep(state).await,
    }
}

struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        if let Some(root) = self.0.parent() {
            let _ = std::fs::remove_dir(root);
        }
    }
}

async fn stage_copy(
    state: &AppState,
    staging: &Path,
    cache: &mut ManifestCache,
    verified: &mut VerifiedObjects,
    source_cache: &mut cut::SourceCache,
    full_check: bool,
) -> Result<StagedCopy> {
    let prior = tokio::fs::read(state.data_root.join(".copy-state.json"))
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CopyState>(&bytes).ok());
    if let Some(prior) = prior.as_ref() {
        for (key, manifest) in &prior.s3_manifests {
            cache.insert(key.clone(), Ok(manifest.clone()));
        }
        verified.clone_from(&prior.s3_verified);
    }
    let previous_files: HashMap<_, _> =
        prior.iter().flat_map(|prior| &prior.files).map(|file| (file.path.as_str(), file.sha256.as_str())).collect();
    crate::private_dir_builder().recursive(true).create(crate::layout::apps(staging))?;
    let (created_at, indexed_files) = cut::stage(state, staging, &previous_files, source_cache, full_check).await?;
    finish_staging(staging, created_at, indexed_files).await
}

async fn finish_staging(staging: &Path, created_at: u64, indexed_files: Vec<cut::CheckedFile>) -> Result<StagedCopy> {
    let root = staging.to_owned();
    tokio::task::spawn_blocking(move || {
        let manifest = Manifest::capture(&root, created_at)?;
        let staged: HashMap<_, _> = manifest.files.iter().map(|file| (file.path.as_str(), file)).collect();
        let mut legacy_blobs = HashMap::new();
        for checked in &indexed_files {
            let path = &checked.path;
            let file = staged.get(path.as_str()).with_context(|| format!("Staging is missing indexed file {path}"))?;
            ensure!(
                file.size == checked.size && file.sha256 == checked.digest,
                "Indexed file {path} changed in staging."
            );
            if checked.legacy {
                legacy_blobs.insert(path.clone(), checked.digest.clone());
            }
        }
        Ok(StagedCopy { manifest, legacy_blobs, checked_files: indexed_files })
    })
    .await?
}

#[cfg(test)]
fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    std::fs::create_dir_all(target)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') && name != ".konae" {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &target.join(&name))?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target.join(&name))?;
        }
    }
    Ok(())
}

#[cfg(test)]
async fn s3_object_sizes(s3: &S3Client, bucket: &str, prefix: &str) -> Result<HashMap<String, u64>> {
    let mut result = HashMap::new();
    let mut continuation = None;
    loop {
        let page = s3
            .list_objects_v2()
            .bucket(bucket)
            .prefix(prefix)
            .set_continuation_token(continuation.take())
            .send()
            .await?;
        for object in page.contents() {
            if let (Some(key), Some(size)) = (object.key(), object.size()) {
                result.insert(key.to_owned(), u64::try_from(size)?);
            }
        }
        match page.next_continuation_token() {
            Some(token) if page.is_truncated() == Some(true) => continuation = Some(token.to_owned()),
            _ => break,
        }
    }
    Ok(result)
}

#[cfg(test)]
async fn prune_s3(s3: &S3Client, bucket: &str, prefix: &str, current: &str, now: u64) -> Result<usize> {
    prune_s3_cached(s3, bucket, prefix, current, now, &mut ManifestCache::new()).await
}

/// `--copy` also takes a time as people and `date` write it, such as 2026-12-24T09:55:44Z.
fn as_copy_id(at: &str) -> String {
    let name = at.replace(':', "-");
    let name = match name.strip_suffix('Z') {
        Some(second) if second.len() == 19 => format!("{second}.000Z"),
        _ => name,
    };
    if parse_copy_id(&name).is_some() { name } else { at.to_owned() }
}

fn restore_usage() -> String {
    let program = crate::program();
    format!(
        "Usage: {program} restore [--from <copy directory | s3://bucket/prefix>] [--copy <copy ID>] [--app <app ID>] [--verify-only | --live] [--require-revocation <entry SHA-256>] [--discard-current]\n       {program} restore --list\n       {program} restore --export <directory> [--copy <restore point>]"
    )
}

fn ensure_app_restore_storage(app: Option<&str>, storage_configured: bool) -> Result<()> {
    ensure!(app.is_none() || storage_configured, "Per-app historical restore requires installation storage.");
    Ok(())
}

pub async fn operator_command(installation: &Installation) -> Result<bool> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) != Some("restore") {
        return Ok(false);
    }
    let mut from = None;
    let mut copy = None;
    let mut app = None;
    let mut verify_only = false;
    let mut list = false;
    let mut discard_current = false;
    let mut export = None;
    #[cfg(unix)]
    let mut live = false;
    let mut witness = None;
    let mut rest = args[1..].iter();
    while let Some(flag) = rest.next() {
        match flag.as_str() {
            "--from" => from = Some(rest.next().with_context(restore_usage)?.clone()),
            "--copy" => copy = Some(as_copy_id(rest.next().with_context(restore_usage)?)),
            "--verify-only" => verify_only = true,
            "--list" => list = true,
            "--discard-current" => discard_current = true,
            "--export" => export = Some(PathBuf::from(rest.next().with_context(restore_usage)?)),
            #[cfg(unix)]
            "--live" => live = true,
            "--app" => app = Some(rest.next().with_context(restore_usage)?.clone()),
            "--require-revocation" => {
                let hash = rest.next().with_context(restore_usage)?;
                ensure!(
                    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                    "Pass the SHA-256 of the revocation entry."
                );
                witness = Some(hash.to_ascii_lowercase());
            }
            _ => bail!("{}", restore_usage()),
        }
    }
    let Some(from) = from else {
        #[cfg(unix)]
        ensure!(!live, "{}", restore_usage());
        ensure!(
            [list, export.is_some(), verify_only].iter().filter(|chosen| **chosen).count() <= 1,
            "{}",
            restore_usage()
        );
        let action = match export {
            Some(directory) => PointAction::Export(directory),
            None if list => PointAction::List,
            None if verify_only => PointAction::Verify,
            None => PointAction::Restore { witness, discard_current },
        };
        ensure!(!discard_current || matches!(action, PointAction::Restore { .. }), "{}", restore_usage());
        Box::pin(restore_point(installation, action, copy.as_deref(), app.as_deref())).await?;
        return Ok(true);
    };
    ensure!(!list && export.is_none() && !(discard_current && (verify_only || app.is_some())), "{}", restore_usage());
    #[cfg(unix)]
    if live {
        ensure!(!verify_only && !discard_current && witness.is_none(), "Live restore requires a signed app point.");
        live::request(
            from,
            app.context("Live restore requires --app.")?,
            copy.context("Live restore requires --copy.")?,
        )
        .await?;
        return Ok(true);
    }
    let destination = PathBuf::from(std::env::var("KONAE_DATA_DIR").unwrap_or_else(|_| "/data".into()));
    let source = source_for(&from).await?;
    let storage_config = crate::app_recovery::StorageConfig::settled(&destination).await?;
    ensure_app_restore_storage(app.as_deref(), storage_config.is_some())?;
    if verify_only {
        let config = storage_config.context("Verification requires isolated installation storage.")?;
        let endpoint = url::Url::parse(&config.s3.endpoint)?;
        ensure!(
            !config.bootstrap && endpoint.host_str() == Some("127.0.0.1") && config.s3.bucket == "konae-restore-drill",
            "Use an empty konae-restore-drill bucket on 127.0.0.1 for verification."
        );
        ensure!(witness.is_none(), "App verification checks the signed revocation record.");

        let selected = copy.context("Verification requires --copy.")?;
        let key = CopyKey::from_env()?.context("Verification needs the copy signing secret.")?;
        let start = std::time::Instant::now();
        let Some(app) = app else {
            ensure!(parse_copy_id(&selected).is_some(), "Specify a valid installation copy ID.");
            let staging = Staging(std::env::temp_dir().join(format!("konae-verify-{}", uuid::Uuid::new_v4())));
            let summary = restore_with_witness(
                &source,
                Some(&selected),
                &staging.0,
                Some(&key),
                installation,
                None,
                Some(RestoreSource::Copy(&config)),
            )
            .await?;
            ensure!(summary.reconciled.is_ok(), "Cannot verify the revocation record.");
            println!(
                "{}",
                serde_json::json!({"installationPoint":summary.copy_id, "verified":true,
                "deployments":summary.deployments, "files":summary.files, "elapsedMs":start.elapsed().as_millis()})
            );
            return Ok(true);
        };
        let point = verify_app_point(&source, &key, &selected, &app, installation, &config).await?;
        println!(
            "{}",
            serde_json::json!({"app":app, "installationPoint":selected, "appPoint":point,
            "verified":true, "elapsedMs":start.elapsed().as_millis()})
        );
        return Ok(true);
    }
    if let Some(storage_config) = storage_config {
        let _lock = crate::file_store::hold_kernel_lock(&destination)?;
        let startup = crate::Startup::from_env()?;
        let state = crate::state_from_env(
            &startup,
            installation.clone(),
            &crate::operator::mail_key(&destination)?,
            Vec::new(),
            None,
        )
        .await?
        .0;
        if let Some(app) = app {
            ensure!(
                witness.is_none(),
                "--require-revocation applies to complete installation restores; app restores always reconcile the signed record."
            );
            let (selected, app_point, safety) =
                restore_app_from_source(&state, &source, copy.as_deref(), &app, installation, &storage_config).await?;
            health::record_restore(&source, &status_directory(&destination), &selected).await?;
            println!(
                "Restored app {app} from installation point {selected} and app point {app_point}; safety copy {safety} is complete. Start the installation to load the restored app."
            );
            return Ok(true);
        }
        let staging = destination.join(format!(".historical-restore-{}", uuid::Uuid::new_v4()));
        let summary = restore_with_witness(
            &source,
            copy.as_deref(),
            &staging,
            CopyKey::from_env()?.as_ref(),
            installation,
            witness.as_deref(),
            Some(RestoreSource::Copy(&storage_config)),
        )
        .await?;
        ensure!(
            summary.reconciled.is_ok(),
            "Historical restore requires a reconciled revocation record: {:?}",
            summary.reconciled
        );
        let kept = if storage_config.has_points() {
            format!("{} ", keep_current(&state, None, discard_current).await?)
        } else {
            String::new()
        };
        crate::installation::historical_restore::publish(state, &staging).await?;
        health::record_restore(&source, &status_directory(&destination), &summary.copy_id).await?;
        std::fs::remove_dir_all(&staging)?;
        println!(
            "Restored copy {} as new S3 versions. {kept}Start the installation to load the restored state.",
            summary.copy_id
        );
        return Ok(true);
    }
    let summary = restore_with_receipt(
        &source,
        copy.as_deref(),
        &destination,
        CopyKey::from_env()?.as_ref(),
        installation,
        &status_directory(&destination),
        witness.as_deref(),
    )
    .await?;
    println!(
        "Restored copy {} into {}: {} Deployments, {} files, checksums verified. Signed out {} sessions and credentials and ended every open email link; owners, agents and app users sign in again.",
        summary.copy_id,
        destination.display(),
        summary.deployments,
        summary.files,
        summary.sessions_removed
    );
    match summary.reconciled {
        Ok(changed) => println!(
            "Applied the revocation record: {changed} rows changed, so no account suspended or API key revoked after this copy is active again."
        ),
        Err(reason) => println!(
            "The installation starts in maintenance: {reason} Run {program} reconcile --from <the same source> once the record is reachable, or {program} reconcile --without-record to reopen without it.",
            program = crate::program()
        ),
    }
    Ok(true)
}

enum PointAction {
    List,
    Export(PathBuf),
    Verify,
    Restore {
        witness: Option<String>,
        /// Go on when the state being replaced cannot be kept in a point.
        discard_current: bool,
    },
}

/// Uses the restore points that the installation keeps in its own bucket.
async fn restore_point(
    installation: &Installation,
    action: PointAction,
    copy: Option<&str>,
    app: Option<&str>,
) -> Result<()> {
    let destination = PathBuf::from(std::env::var("KONAE_DATA_DIR").unwrap_or_else(|_| "/data".into()));
    let storage = crate::app_recovery::StorageConfig::settled(&destination)
        .await?
        .filter(crate::app_recovery::StorageConfig::has_points)
        .with_context(|| {
            format!("This installation keeps no restore points. Name a copy with --from.\n{}", restore_usage())
        })?;
    let key = CopyKey::from_env()?;
    let start = std::time::Instant::now();
    if let Some(app) = app {
        ensure!(crate::runtime::valid_app_id(app), "Invalid app ID for the restore.");
        ensure!(
            matches!(action, PointAction::Verify | PointAction::Restore { witness: None, .. }),
            "{}",
            restore_usage()
        );
    }
    match (action, app) {
        (PointAction::List, _) => {
            for name in points::names(&storage).await? {
                println!("{name}");
            }
        }
        (PointAction::Export(directory), _) => {
            let name = points::export(&storage, installation, copy, &directory, key.as_ref()).await?;
            println!("Wrote restore point {name} to {}.", directory.join(&name).display());
        }
        (PointAction::Verify, Some(app)) => {
            let staging = Staging(std::env::temp_dir().join(format!("konae-verify-app-{}", uuid::Uuid::new_v4())));
            let point = stage_app_restore(&storage, key.as_ref(), copy, app, installation, &staging.0).await?.point;
            println!(
                "{}",
                serde_json::json!({"app":app, "installationPoint":copy, "appPoint":point,
                "verified":true, "elapsedMs":start.elapsed().as_millis()})
            );
        }
        (PointAction::Verify, None) => {
            let staging = Staging(std::env::temp_dir().join(format!("konae-verify-{}", uuid::Uuid::new_v4())));
            let summary = restore_exported(&storage, installation, copy, key.as_ref(), &staging.0, None).await?;
            println!(
                "{}",
                serde_json::json!({"installationPoint":summary.copy_id, "verified":true,
                "deployments":summary.deployments, "files":summary.files, "elapsedMs":start.elapsed().as_millis()})
            );
        }
        (PointAction::Restore { witness, discard_current }, app) => {
            let copy = Some(copy.with_context(|| {
                format!("Name the restore point with --copy. Use --list to see them.\n{}", restore_usage())
            })?);
            let _lock = crate::file_store::hold_kernel_lock(&destination)?;
            let startup = crate::Startup::from_env()?;
            let state = crate::state_from_env(
                &startup,
                installation.clone(),
                &crate::operator::mail_key(&destination)?,
                Vec::new(),
                None,
            )
            .await?
            .0;
            let staging = Staging(destination.join(format!(".historical-restore-{}", uuid::Uuid::new_v4())));
            let Some(app) = app else {
                let summary =
                    restore_exported(&storage, installation, copy, key.as_ref(), &staging.0, witness.as_deref())
                        .await?;
                let kept = keep_current(&state, None, discard_current).await?;
                crate::installation::historical_restore::publish(state, &staging.0).await?;
                health::record_point_restore(&status_directory(&destination), &storage, &summary.copy_id).await?;
                println!(
                    "Restored point {} as new S3 versions. {kept} Start the installation to load the restored state.",
                    summary.copy_id
                );
                return Ok(());
            };
            let staged = stage_app_restore(&storage, key.as_ref(), copy, app, installation, &staging.0).await?;
            let kept = keep_current(&state, Some(app), discard_current).await?;
            crate::installation::historical_restore::publish_app(
                state,
                &staging.0,
                app,
                crate::installation::source_objects::ConfigurationReferences {
                    draft: staged.sources.draft,
                    released: Some(staged.sources.released),
                },
            )
            .await?;
            health::record_point_restore(&status_directory(&destination), &storage, &staged.point).await?;
            println!(
                "Restored app {app} from its point {}. {kept} Start the installation to load the restored app.",
                staged.point
            );
        }
    }
    Ok(())
}

/// Keeps the state that a restore replaces, and says where.
async fn keep_current(state: &AppState, app: Option<&str>, discard: bool) -> Result<String> {
    let outcome = async {
        recovery::start_with_key(&Target::Points, state.copy_client(), state.copy_bucket(), state.copies.key()).await?;
        points::keep_current(state, app).await
    }
    .await;
    match outcome {
        Ok(point) => Ok(format!("Point {point} keeps the state it had before.")),
        Err(error) if discard => {
            eprintln!("The current state is not kept: {error:#}");
            Ok("No point keeps the state it had before.".into())
        }
        Err(error) => Err(error.context(
            "Could not write a restore point with the current state, so nothing was restored. Add --discard-current to restore anyway and lose what changed after the last point.")),
    }
}

async fn restore_exported(
    storage: &crate::app_recovery::StorageConfig,
    installation: &Installation,
    copy: Option<&str>,
    key: Option<&CopyKey>,
    destination: &Path,
    witness: Option<&str>,
) -> Result<RestoreSummary> {
    let exported = Staging(destination.with_extension("exported"));
    let name = points::export(storage, installation, copy, &exported.0, key).await?;
    crate::private_dir_builder().recursive(true).create(destination)?;
    let summary = restore_with_witness(
        &Source::Directory(exported.0.clone()),
        Some(&name),
        destination,
        None,
        installation,
        witness,
        Some(RestoreSource::Point(storage)),
    )
    .await?;
    ensure!(summary.reconciled.is_ok(), "The restore needs a reconciled revocation record: {:?}", summary.reconciled);
    Ok(summary)
}

struct StagedApp {
    point: String,
    sources: blocks::AppSources,
}

async fn stage_app_restore(
    storage: &crate::app_recovery::StorageConfig,
    key: Option<&CopyKey>,
    copy: Option<&str>,
    app: &str,
    installation: &Installation,
    staging: &Path,
) -> Result<StagedApp> {
    let at = copy.context("Name the restore point of the app with --copy. Use --list to see them.")?;
    ensure!(parse_copy_id(at).is_some(), "Invalid restore point {at}.");
    crate::private_dir_builder().recursive(true).create(layout::apps(staging))?;
    let (point, sources) = points::stage_app(storage, at, app, staging).await?;
    check_staged_app(RestoreSource::Point(storage), staging, app, installation, &sources.draft, &sources.released)
        .await
        .with_context(|| format!("Point {point} of app {app} is not complete."))?;
    let record = points::revocations(storage, key).await?;
    clear_staged_sessions(record, staging, installation, app)?;
    Ok(StagedApp { point, sources })
}

pub(crate) async fn restore_app_from_source(
    state: &AppState,
    source: &Source,
    requested_installation_point: Option<&str>,
    app: &str,
    installation: &Installation,
    storage_config: &crate::app_recovery::StorageConfig,
) -> Result<(String, String, String)> {
    ensure!(crate::runtime::valid_app_id(app), "Invalid app ID for historical restore.");
    let repository_id =
        blocks::source_identity(source).context("Per-app historical restore requires a split v3 copy repository.")?;
    let key = state.copies.key().context("Per-app historical restore requires the copy signing secret.")?;
    let targets = state.copies.ledger_targets();
    ensure!(!targets.is_empty(), "Per-app historical restore requires a configured safety-copy target.");
    ensure!(
        targets.iter().any(|target| match target {
            Target::BlocksDirectory(path) => blocks::identity(path).is_some_and(|id| id == repository_id),
            Target::BlocksS3 { prefix } => blocks::identity(Path::new(prefix)).is_some_and(|id| id == repository_id),
            Target::Directory(_) | Target::S3 { .. } | Target::Points => false,
        }),
        "The selected split repository is not configured as a safety-copy target."
    );
    if let Some(point) = requested_installation_point {
        ensure!(parse_copy_id(point).is_some(), "Invalid installation copy ID.");
    }

    let staging = std::env::temp_dir().join(format!("konae-historical-app-restore-{}", uuid::Uuid::new_v4()));
    let _staging = Staging(staging.clone());
    let safety_copy = if requested_installation_point.is_none() {
        Some(run_copy(state, targets).await.context("Could not complete the required pre-restore safety copy.")?)
    } else {
        None
    };
    let selected = requested_installation_point
        .map(str::to_owned)
        .or_else(|| safety_copy.clone())
        .context("No installation point was selected for app restore.")?;
    let app_reference = stage_app_point(source, key, &selected, app, installation, storage_config, &staging).await?;
    let safety_copy = match safety_copy {
        Some(copy) => copy,
        None => run_copy(state, targets).await.context("Could not complete the required pre-restore safety copy.")?,
    };

    verify_staged_sessions(source, key, &staging, installation, app).await?;

    crate::installation::historical_restore::publish_app(
        state.clone(),
        &staging,
        app,
        crate::installation::source_objects::ConfigurationReferences {
            draft: app_reference.source_draft.clone(),
            released: Some(app_reference.source_released.clone()),
        },
    )
    .await?;
    Ok((selected, app_reference.point, safety_copy))
}

async fn stage_app_point(
    source: &Source,
    key: &CopyKey,
    selected: &str,
    app: &str,
    installation: &Installation,
    storage_config: &crate::app_recovery::StorageConfig,
    staging: &Path,
) -> Result<blocks::AppRestoreReference> {
    let repository_id =
        blocks::source_identity(source).context("Per-app historical restore requires a split v3 copy repository.")?;
    let app_reference =
        blocks::app_point_for_installation(source, repository_id, key, selected, installation, app).await?;
    let app_source = blocks::child_source(source, &format!("apps/{app}"));
    let inventory = blocks::restore_app_point(&app_source, repository_id, key, app, &app_reference.point, staging)
        .await
        .with_context(|| format!("Could not restore app {app} from exact point {}.", app_reference.point))?;
    validation::check_materialized(staging, &inventory.files)?;
    check_staged_app(
        RestoreSource::Copy(storage_config),
        staging,
        app,
        installation,
        &app_reference.source_draft,
        &app_reference.source_released,
    )
    .await
    .with_context(|| {
        format!("Point {} of app {app} does not match installation point {selected}.", app_reference.point)
    })?;
    Ok(app_reference)
}

/// Rebuilds the databases of one staged app and checks it against its sources.
async fn check_staged_app(
    storage: RestoreSource<'_>,
    staging: &Path,
    app: &str,
    installation: &Installation,
    draft: &str,
    released: &str,
) -> Result<()> {
    let rebuild = restore_portable_app_history(staging, app, storage, draft, released).await?;
    ensure!(layout::folder(staging, app).is_dir(), "The point has no folder for the app.");
    ensure!(
        std::fs::read_dir(layout::apps(staging))?.filter_map(std::result::Result::ok).count() == 1,
        "The point contains data outside the app."
    );
    validation::check_app(staging, app, rebuild)?;
    check_databases(staging, installation)?;
    crate::installation::source_objects::stage_draft(storage.storage(), staging, app, draft, released)
        .await
        .context("The saved sources differ from the published ones.")
}

async fn verify_staged_sessions(
    source: &Source,
    key: &CopyKey,
    staging: &Path,
    installation: &Installation,
    app: &str,
) -> Result<()> {
    clear_staged_sessions(read_source_record(source, Some(key)).await?, staging, installation, app)
}

fn clear_staged_sessions(
    record: Option<Vec<Vec<u8>>>,
    staging: &Path,
    installation: &Installation,
    app: &str,
) -> Result<()> {
    let record = record.context("The signed revocation record is missing; app restore is refused.")?;
    let entries = recovery::parse(&record)?;
    invalidate_app_sessions(staging, app)?;
    reconcile_app_revocations(staging, installation, app, &entries)?;
    check_databases(staging, installation)?;

    Ok(())
}

pub(crate) async fn verify_app_point(
    source: &Source,
    key: &CopyKey,
    selected: &str,
    app: &str,
    installation: &Installation,
    config: &crate::app_recovery::StorageConfig,
) -> Result<String> {
    ensure!(
        crate::runtime::valid_app_id(app) && parse_copy_id(selected).is_some(),
        "Specify a valid app and installation copy ID."
    );
    let staging = Staging(std::env::temp_dir().join(format!("konae-verify-app-{}", uuid::Uuid::new_v4())));
    let point = stage_app_point(source, key, selected, app, installation, config, &staging.0).await?;
    verify_staged_sessions(source, key, &staging.0, installation, app).await?;
    Ok(point.point)
}

async fn restore_portable_app_history(
    root: &Path,
    app: &str,
    source: RestoreSource<'_>,
    expected_draft: &str,
    expected_released: &str,
) -> Result<bool> {
    use crate::copies::cut::{PortableAppHistory, PortableSources};
    let storage_config = source.storage();
    let app_root = layout::folder(root, app);
    let metadata_path = app_root.join(".konae/copy-v3-durable-history.json");
    if !metadata_path.is_file() {
        return Ok(false);
    }
    let portable: PortableAppHistory = serde_json::from_slice(&std::fs::read(&metadata_path)?)
        .context("The signed app point has an invalid durable-history manifest.")?;
    ensure!(portable.version == 1, "Unsupported durable-history manifest version.");

    let mut required = std::collections::BTreeSet::from([app.to_owned()]);
    let mut paths = Vec::new();
    for kind in [
        crate::app_recovery::auxiliary::Kind::Identity,
        crate::app_recovery::auxiliary::Kind::Usage,
        crate::app_recovery::auxiliary::Kind::Secrets,
    ] {
        let identity = crate::app_recovery::auxiliary::identity(app, kind)?;
        required.insert(identity.clone());
        paths.push((identity, crate::app_recovery::auxiliary::path(root, app, kind)?));
    }
    let actual =
        portable.databases.iter().map(|database| database.identity.clone()).collect::<std::collections::BTreeSet<_>>();
    ensure!(actual == required, "Durable-history manifest does not contain exactly the app's four databases.");
    ensure!(portable.databases.len() == required.len(), "Durable-history manifest repeats a database identity.");

    // Auxiliary images in the cut may predate the authoritative histories.
    // Check their captured bytes before replaying any of the four databases.
    let main = portable
        .databases
        .iter()
        .find(|db| db.identity == app)
        .and_then(|db| db.history.app_cut.as_ref())
        .context("Durable app history has no confirmed cut.")?;
    for database in &portable.databases {
        if let Some(app_cut) = &database.history.app_cut {
            for file in &app_cut.files {
                ensure!(
                    crate::safe_relative_path(&file.path) && file.path.starts_with(&format!("apps/{app}/")),
                    "Durable app cut contains a path outside the selected app."
                );
                let path = root.join(&file.path);
                let (size, digest) = checksum_file(&path)?;
                ensure!(
                    size == file.size && digest == file.sha256,
                    "App point file {} differs from its durable build cut.",
                    file.path
                );
            }
        }
    }

    match portable.sources.as_ref() {
        Some(PortableSources { references, .. }) => ensure!(
            references.draft == expected_draft && references.released == expected_released,
            "Durable source references differ from the signed installation point."
        ),
        None => ensure!(
            expected_draft == expected_released,
            "The signed installation point requires source objects missing from the app point."
        ),
    }
    if let Some(sources) = &portable.sources {
        let expected =
            std::collections::BTreeSet::from([sources.references.draft.clone(), sources.references.released.clone()]);
        ensure!(
            sources.objects.keys().cloned().collect::<std::collections::BTreeSet<_>>() == expected,
            "Durable source object references are incomplete."
        );
        for (reference, relative) in &sources.objects {
            ensure!(
                crate::is_lower_sha256(reference)
                    && crate::safe_relative_path(relative)
                    && relative.starts_with(".konae/durable-sources/"),
                "Durable source object path is invalid."
            );
            let bytes = std::fs::read(app_root.join(relative))?;
            source.restore_source(app, reference, &bytes).await?;
        }
    }

    let mut main_history = None;
    for database in &portable.databases {
        let mut object_map = std::collections::BTreeMap::new();
        for object in database.history.objects() {
            object_map.entry(object.key.clone()).or_insert(object);
        }
        ensure!(
            database.objects.keys().cloned().collect::<std::collections::BTreeSet<_>>()
                == object_map.keys().cloned().collect(),
            "Durable object paths do not match the confirmed database history."
        );
        let mut envelopes = std::collections::HashMap::new();
        for key in object_map.keys() {
            let relative = database.objects.get(key).context("Durable object path is missing.")?;
            ensure!(
                crate::safe_relative_path(relative)
                    && (*relative == cut::history_object_path(&database.identity, key)
                        // Copies made before 0.26 put each history in its own folder.
                        || *relative == format!(".konae/durable/{}/{}/{key}.envelope", database.identity, database.history.fingerprint())),
                "Durable object path is outside its signed app history."
            );
            envelopes.insert(key.clone(), app_root.join(relative));
        }
        let repository = storage_config
            .repository(crate::app_recovery::Store::App(app))?
            .for_saved_history(&database.history, envelopes)?;
        let destination = if database.identity == app {
            layout::database(root, app)
        } else {
            paths
                .iter()
                .find(|(identity, _)| identity == &database.identity)
                .map(|(_, path)| path.clone())
                .context("Unknown auxiliary database identity in durable-history manifest.")?
        };
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = std::path::PathBuf::from(format!("{}{suffix}", destination.display()));
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    ensure!(
                        metadata.is_file() && !metadata.file_type().is_symlink(),
                        "Durable restore destination is not a regular file."
                    );
                    std::fs::remove_file(path)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        std::fs::create_dir_all(destination.parent().context("Durable database has no parent directory.")?)?;
        repository.recover_confirmed_history(&database.history, &destination).await?;
        if database.identity == app {
            main_history = Some(repository);
        }
    }

    let rebuild = !layout::dist(root, app).try_exists()?;
    if rebuild {
        let history = main_history.context("Durable app history has no business database.")?;
        portable::require_rebuild(
            root,
            app,
            storage_config,
            &history,
            &main.reference,
            expected_draft,
            expected_released,
        )
        .await?;
    }
    for relative in [".konae/durable", ".konae/durable-sources"] {
        let path = app_root.join(relative);
        if path.exists() {
            std::fs::remove_dir_all(path)?;
        }
    }
    std::fs::remove_file(metadata_path)?;
    Ok(rebuild)
}

fn reconcile_app_revocations(
    root: &Path,
    installation: &Installation,
    app: &str,
    entries: &[recovery::Entry],
) -> Result<usize> {
    let app_entries = entries
        .iter()
        .filter(|entry| {
            matches!(entry.kind.as_str(), "app-user" | "api-key" | "passkey")
                && entry.deployment_id.as_deref() == Some(app)
        })
        .cloned()
        .collect::<Vec<_>>();
    recovery::reconcile(root, installation, &app_entries)
}

pub(crate) fn invalidate_app_sessions(root: &Path, app: &str) -> Result<()> {
    let identity = layout::identity(root, app);
    let connection = Connection::open_with_flags(&identity, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    crate::app_data::clear_existing_tables(&connection, &crate::app_accounts::SESSION_AND_LINK_TABLES)?;
    let database = layout::database(root, app);
    if database.is_file() {
        retire_restored_calls(&database, "__konae_calls")?;
        crate::notify::pause_exported_intents(&database)?;
    }
    crate::usage::reset_restored_schedule_baseline(&layout::usage(root, app))?;
    Ok(())
}

async fn restore_with_receipt(
    source: &Source,
    copy: Option<&str>,
    destination: &Path,
    key: Option<&CopyKey>,
    installation: &Installation,
    reports: &Path,
    witness: Option<&str>,
) -> Result<RestoreSummary> {
    let summary = restore_with_witness(source, copy, destination, key, installation, witness, None).await?;
    if summary.reconciled.is_ok() {
        health::record_restore(source, reports, &summary.copy_id).await?;
    }
    Ok(summary)
}

pub async fn read_record(from: &str, key: Option<&CopyKey>) -> Result<Option<Vec<Vec<u8>>>> {
    let source = record_source(from).await?;
    read_source_record(&source, key).await
}

pub(crate) async fn record_source(from: &str) -> Result<Source> {
    let source = source_for(from).await?;
    Ok(match source {
        Source::Directory(path) if blocks::identity(&path).is_none() && path.join(MANIFEST).is_file() => {
            Source::Directory(path.parent().unwrap_or(Path::new(".")).to_owned())
        }
        other => other,
    })
}

pub(crate) fn ledger_binding(source: &Source, key: Option<&CopyKey>) -> Option<String> {
    let key = key?;
    if let Some(repo) = blocks::source_identity(source) {
        Some(format!("v3/{repo}/{}", key.fingerprint()))
    } else if matches!(source, Source::S3 { .. }) {
        Some(key.fingerprint().to_owned())
    } else {
        None
    }
}

async fn source_for(from: &str) -> Result<Source> {
    Ok(match from.strip_prefix("s3://") {
        Some(location) => {
            let (bucket, prefix) = location.split_once('/').unwrap_or((location, ""));
            ensure!(!bucket.is_empty(), "{}", restore_usage());
            let (client, _) = crate::copy_bucket_from_env()?
                .context("Set KONAE_COPY_S3_BUCKET, KONAE_COPY_S3_ENDPOINT and its keys, or configure the legacy KONAE_S3_BUCKET settings, to restore from S3.")?;
            Source::S3 { client, bucket: bucket.to_owned(), prefix: normalize_prefix(prefix) }
        }
        None => Source::Directory(PathBuf::from(from)),
    })
}

pub(crate) async fn read_source_record(source: &Source, key: Option<&CopyKey>) -> Result<Option<Vec<Vec<u8>>>> {
    let dir = recovery::LEDGER_DIR;
    let start = recovery::LEDGER_START;
    let check = |name: &str, bytes: &[u8]| -> Result<()> {
        if let Some(repository) = blocks::source_identity(source) {
            key.context("A v3 revocation record needs KONAE_COPY_SECRET.")?
                .check_record_mac(repository, name, bytes)?;
        } else if name != start
            && matches!(source, Source::S3 { .. })
            && let Some(key) = key
        {
            recovery::check_signed(key, name, bytes)?;
        }
        if name == start {
            check_record_start(bytes)?;
        }
        Ok(())
    };
    match source {
        Source::Directory(root) => {
            let folder = root.join(dir);
            if !folder.join(start).is_file() {
                return Ok(None);
            }
            check(start, &tokio::fs::read(folder.join(start)).await?)?;
            let mut files = Vec::new();
            for entry in std::fs::read_dir(&folder)? {
                let name = entry?.file_name().to_string_lossy().into_owned();
                if name.ends_with(".json") && name != start && !name.starts_with('.') {
                    let bytes = tokio::fs::read(folder.join(&name)).await?;
                    check(&name, &bytes)?;
                    files.push(bytes);
                }
            }
            Ok(Some(files))
        }
        Source::S3 { client, bucket, prefix } => {
            let base = format!("{prefix}{dir}/");
            let keys = list_s3_keys(client, bucket, &base).await?;
            if !keys.iter().any(|key| key[base.len()..] == *start) {
                return Ok(None);
            }
            check(start, &read_s3_bytes(client, bucket, &format!("{base}{start}")).await?)?;
            let mut files = Vec::new();
            for object in keys.iter().filter(|object| object.ends_with(".json") && object[base.len()..] != *start) {
                let bytes = read_s3_bytes(client, bucket, object).await?;
                check(&object[base.len()..], &bytes)?;
                files.push(bytes);
            }
            Ok(Some(files))
        }
    }
}

fn check_record_start(bytes: &[u8]) -> Result<()> {
    let marker: Value = serde_json::from_slice(bytes).context("Invalid revocation record start marker.")?;
    ensure!(marker["version"] == 1, "Unsupported revocation record start marker.");
    Ok(())
}

struct RestoreSummary {
    copy_id: String,
    deployments: usize,
    files: usize,
    sessions_removed: usize,
    reconciled: std::result::Result<usize, String>,
}

#[cfg(test)]
async fn restore(
    source: &Source,
    copy: Option<&str>,
    destination: &Path,
    key: Option<&CopyKey>,
    installation: &Installation,
) -> Result<RestoreSummary> {
    restore_with_witness(source, copy, destination, key, installation, None, None).await
}

async fn restore_with_witness(
    source: &Source,
    copy: Option<&str>,
    destination: &Path,
    key: Option<&CopyKey>,
    installation: &Installation,
    witness: Option<&str>,
    storage: Option<RestoreSource<'_>>,
) -> Result<RestoreSummary> {
    let volume = crate::file_store::hold_while_stopped(destination, "restore")?;
    ensure_empty(destination)?;
    let staging = destination.join(format!(".restore-{}", uuid::Uuid::new_v4()));
    let direct;
    let (source, manifest) = if let Some(identity) = blocks::source_identity(source) {
        let manifest = blocks::restore(source, identity, key, copy, installation, &staging).await?;
        (source, manifest)
    } else {
        let (source, copy) = match (source, copy) {
            (Source::Directory(path), None) if path.join(MANIFEST).is_file() => {
                let name =
                    path.file_name().and_then(|name| name.to_str()).context("The copy directory has no name.")?;
                direct = Source::Directory(path.parent().unwrap_or(Path::new(".")).to_owned());
                (&direct, name.to_owned())
            }
            (source, Some(copy)) => (source, copy.to_owned()),
            (source, None) if matches!(source, Source::S3 { .. }) && key.is_some() => {
                let key = key.expect("checked by the guard");
                (source, newest_authentic_copy(source, key, &mut |line| println!("{line}")).await?)
            }
            (source, None) => {
                let latest = source.complete_copies().await?.pop();
                (source, latest.context("No complete copy found. A complete copy has a manifest.json.")?)
            }
        };
        let reader = CopyReader::open(source, &copy, key.map(CopyKey::files), installation).await.map_err(|error| {
            if error.is::<konae_backup::UnencryptedS3Copy>() {
                anyhow::anyhow!("{error} Name a copy this installation sent with --copy, for example from the copy IDs under the S3 prefix: {} restore --from <source> --copy <copy ID>. Nothing was installed.", crate::program())
            } else {
                error } })?;
        reader.restore(&staging).await?;
        (source, reader.manifest().clone())
    };
    let copy = manifest.copy_id.clone();
    let staged = async {
        let root = staging.clone();
        let stores = installation.clone();
        let copy_id = copy.clone();
        let files = manifest.files.clone();
        tokio::task::spawn_blocking(move || validation::check_materialized(&root, &files)).await??;
        let rebuild = portable::restore(&staging, &manifest.files, storage).await?;
        let root = staging.clone();
        let removed = tokio::task::spawn_blocking(move || -> Result<usize> {
            history::warn_incomplete(&root, &copy_id)?;
            check_databases(&root, &stores)?;
            validation::check_restored_cut(&root, &stores, &rebuild)?;
            invalidate_sessions(&root, &stores)
        })
        .await??;
        let mut record = read_source_record(source, key).await;
        // A copy made before the points began does not hold what was revoked since.
        if let (Ok(Some(entries)), Some(storage)) =
            (&mut record, storage.map(RestoreSource::storage).filter(|storage| storage.has_points()))
        {
            entries.extend(points::revocations(storage, CopyKey::from_env()?.as_ref()).await?.unwrap_or_default());
        }
        let witness = witness.map(str::to_owned);
        let cut = manifest.created_at;
        let key_check = ledger_binding(source, key);
        let root = staging.clone();
        let stores = installation.clone();
        let reconciled = tokio::task::spawn_blocking(move || match witness {
            Some(hash) => recovery::prove_revocation(&root, &stores, record, &hash, cut).map(Ok),
            None => recovery::apply_or_hold_for_key(&root, &stores, record, key_check.as_deref()),
        })
        .await??;
        Ok((removed, reconciled))
    }
    .await;
    let (sessions_removed, reconciled) = match staged {
        Ok(count) => count,
        Err(error_value) => {
            let _ = tokio::fs::remove_dir_all(&staging).await;
            return Err(error_value);
        }
    };
    let _volume = activate_stopped(staging, destination.to_owned(), volume, sync_path).await?;
    crate::files::invalidate_file_indexes(destination);
    let deployments = manifest.files.iter().filter(|file| file.path.ends_with("/deployment.json")).count();
    Ok(RestoreSummary { copy_id: copy, deployments, files: manifest.files.len(), sessions_removed, reconciled })
}

fn sync_path(path: &Path) -> Result<()> {
    std::fs::File::open(path)?.sync_all().with_context(|| format!("Could not sync {}", path.display()))
}

pub(crate) fn sync_tree(path: &Path) -> Result<()> {
    if path.is_dir() {
        for entry in std::fs::read_dir(path)? {
            sync_tree(&entry?.path())?;
        }
    }
    sync_path(path)
}

async fn activate_stopped(
    staging: PathBuf,
    destination: PathBuf,
    volume: crate::file_store::StoppedVolume,
    sync_dir: impl FnMut(&Path) -> Result<()> + Send + 'static,
) -> Result<crate::file_store::StoppedVolume> {
    tokio::task::spawn_blocking(move || {
        activate(&staging, &destination, sync_dir)?;
        Ok(volume)
    })
    .await?
}

fn activate(staging: &Path, destination: &Path, mut sync_dir: impl FnMut(&Path) -> Result<()>) -> Result<()> {
    sync_dir(destination)?;
    for entry in std::fs::read_dir(staging)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        ensure!(!target.try_exists()?, "Restore destination is occupied at {}.", target.display());
        sync_tree(&entry.path())?;
        std::fs::rename(entry.path(), target)?;
        sync_dir(destination)?;
    }
    sync_dir(staging)?;
    std::fs::remove_dir(staging)?;
    if let Err(error) = sync_dir(destination) {
        std::fs::create_dir(staging).context("Could not restore the activation marker after a failed sync")?;
        sync_dir(destination).context("Could not sync the restored activation marker")?;
        return Err(error);
    }
    Ok(())
}

pub(crate) fn check_activation(root: &Path) -> Result<()> {
    for entry in std::fs::read_dir(root)? {
        ensure!(
            !entry?.file_name().to_string_lossy().starts_with(".restore-"),
            "Installation restore is incomplete. Repeat restore into an empty data directory before starting the Kernel."
        );
    }
    Ok(())
}

fn ensure_empty(destination: &Path) -> Result<()> {
    for entry in std::fs::read_dir(destination)? {
        let entry = entry?;
        if entry.file_name() == crate::file_store::KERNEL_LOCK_FILE || entry.file_name() == "lost+found" {
            continue;
        }
        bail!(
            "Restore refuses {}: it is not empty. Point KONAE_DATA_DIR at an empty directory.",
            destination.display()
        );
    }
    Ok(())
}

fn sqlite_files(root: &Path, installation: &Installation) -> Result<Vec<PathBuf>> {
    let mut paths = installation
        .databases
        .iter()
        .map(|database| root.join(database.file))
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    if let Some(entries) = crate::optional_file(std::fs::read_dir(crate::layout::apps(root)))? {
        for entry in entries {
            let data = entry?.path().join("data");
            for name in crate::layout::DEPLOYMENT_DATABASES {
                if data.join(name).is_file() {
                    paths.push(data.join(name));
                }
            }
        }
    }
    Ok(paths)
}

fn check_databases(root: &Path, installation: &Installation) -> Result<()> {
    for path in sqlite_files(root, installation)? {
        let db = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let result = konae_backup::sqlite_files::integrity_check(&db)?;
        ensure!(result == "ok", "{} failed SQLite's integrity check.", path.display());
        ensure!(
            db.prepare("PRAGMA foreign_key_check")?.query([])?.next()?.is_none(),
            "{} has a broken foreign key.",
            path.display()
        );
    }
    Ok(())
}

fn invalidate_sessions(root: &Path, installation: &Installation) -> Result<usize> {
    let tables = installation.databases.iter().map(|database| (database.file, database.sign_out));
    let mut removed = 0;
    let mut clear = |path: &Path, names: &[&str]| -> Result<()> {
        let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        removed += crate::app_data::clear_existing_tables(&connection, names)?;
        Ok(())
    };
    for (file, names) in tables {
        if root.join(file).is_file() {
            clear(&root.join(file), names)?;
        }
    }
    if let Some(entries) = crate::optional_file(std::fs::read_dir(crate::layout::apps(root)))? {
        for entry in entries {
            let identity = entry?.path().join("data").join("identity.sqlite");
            if identity.is_file() {
                clear(&identity, &crate::app_accounts::SESSION_AND_LINK_TABLES)?;
            }
        }
    }
    retire_restored_work(root)?;
    let mail = root.join(crate::mail::MAIL_DATABASE);
    if mail.is_file() {
        removed += crate::mail::end_pending_after_restore(&mail)?;
    }
    Ok(removed)
}

fn retire_restored_work(root: &Path) -> Result<()> {
    let path = root.join(crate::calls::CALLS_DATABASE);
    if path.try_exists()? {
        retire_restored_calls(&path, "calls")?;
    }
    let apps = crate::layout::apps(root);
    if apps.try_exists()? {
        for entry in std::fs::read_dir(apps)? {
            let folder = entry?.path();
            let database = folder.join("data/database.sqlite");
            if database.is_file() {
                retire_restored_calls(&database, "__konae_calls")?;
                crate::notify::pause_exported_intents(&database)?;
            }
            crate::usage::reset_restored_schedule_baseline(&folder.join("data").join(crate::usage::USAGE_DATABASE))?;
        }
    }
    Ok(())
}

fn retire_restored_calls(path: &Path, table: &str) -> Result<()> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    if crate::table_exists(&db, table)? {
        let table = crate::quote_identifier(table);
        db.execute_batch(&format!(
            "UPDATE {table} SET state='failed', error='restored-outcome-unknown', leased_until=NULL
             WHERE state='pending';
             UPDATE {table} SET then_state='interrupted', then_message='Check the continuation before repeating it.', leased_until=NULL
             WHERE then_state IN ('pending','processing');"
        ))?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    mod activation;
    mod integrity;
    use super::*;

    #[tokio::test]
    async fn shutdown_waits_for_both_copy_workers_even_before_their_first_poll() {
        use futures_util::FutureExt;

        let root = crate::tests::TempRoot::new("copy-shutdown");
        let state = AppState::for_test(&root);
        disk::spawn(state.clone());
        disk::spawn(state.clone());
        spawn_schedule(
            state.clone(),
            CopyConfig { targets: vec![Target::Directory(root.join("copies"))], interval: Duration::from_secs(3600) },
        );
        assert_eq!(state.copies.stop.receiver_count(), 2);

        let mut shutdown = std::pin::pin!(state.copies.shutdown());
        assert!(shutdown.as_mut().now_or_never().is_none());
        tokio::time::timeout(Duration::from_secs(2), shutdown).await.unwrap();
        assert_eq!(state.copies.stop.receiver_count(), 0);
        assert!(!root.join("copies").exists());
    }

    #[tokio::test]
    async fn shutdown_releases_a_schedule_queued_behind_another_copy() {
        let root = crate::tests::TempRoot::new("copy-queued");
        let state = AppState::for_test(&root);
        let _worker = state.copies.worker.lock().await;
        spawn_schedule(
            state.clone(),
            CopyConfig { targets: vec![Target::Directory(root.join("copies"))], interval: Duration::from_secs(3600) },
        );
        tokio::task::yield_now().await;
        assert_eq!(state.copies.stop.receiver_count(), 1);
        tokio::time::timeout(Duration::from_secs(2), state.copies.shutdown()).await.unwrap();
        assert_eq!(state.copies.stop.receiver_count(), 0);
    }

    #[test]
    fn restore_takes_a_copy_id_or_a_time() {
        for (written, id) in [
            ("2026-12-24T09-55-44.120Z", "2026-12-24T09-55-44.120Z"),
            ("2026-12-24T09:55:44.120Z", "2026-12-24T09-55-44.120Z"),
            ("2026-12-24T09:55:44Z", "2026-12-24T09-55-44.000Z"),
            ("yesterday", "yesterday"),
            ("2026-12-24T09:55:44+01:00", "2026-12-24T09:55:44+01:00"),
        ] {
            assert_eq!(as_copy_id(written), id);
        }
    }

    #[test]
    fn app_restore_reconciles_only_the_selected_apps_revocations() {
        let root = scratch("app-restore-revocations");
        for app in ["selected_app", "sibling_app"] {
            let identity = layout::identity(&root, app);
            std::fs::create_dir_all(identity.parent().unwrap()).unwrap();
            Connection::open(&identity)
                .unwrap()
                .execute_batch(
                    "CREATE TABLE api_keys(
                    id TEXT PRIMARY KEY, token_hash TEXT, name TEXT, actions TEXT, files TEXT,
                    created_at INTEGER, revoked_at INTEGER, revoked_reason TEXT);
                 INSERT INTO api_keys VALUES
                    ('current', 'hash-current', 'Current', '[]', '[]', 1, NULL, NULL),
                    ('previously_revoked', 'hash-old', 'Old', '[]', '[]', 1, 2, 'old-record'),
                    ('revoked_after_cut', 'hash-new', 'New', '[]', '[]', 1, NULL, NULL);",
                )
                .unwrap();
        }
        let entries = [
            recovery::Entry::new("api-key", Some("selected_app"), "revoked_after_cut", "revoked"),
            recovery::Entry::new("api-key", Some("sibling_app"), "current", "revoked"),
        ];

        assert_eq!(reconcile_app_revocations(&root, &Installation::for_test(), "selected_app", &entries,).unwrap(), 1,);

        let selected = Connection::open(layout::identity(&root, "selected_app")).unwrap();
        assert_eq!(
            selected
                .query_row("SELECT revoked_at IS NULL FROM api_keys WHERE id='current'", [], |row| row
                    .get::<_, bool>(0))
                .unwrap(),
            true
        );
        assert_eq!(
            selected
                .query_row("SELECT revoked_at FROM api_keys WHERE id='previously_revoked'", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            selected
                .query_row("SELECT revoked_at IS NOT NULL FROM api_keys WHERE id='revoked_after_cut'", [], |row| row
                    .get::<_, bool>(
                    0
                ))
                .unwrap(),
            true
        );
        let sibling = Connection::open(layout::identity(&root, "sibling_app")).unwrap();
        assert_eq!(
            sibling
                .query_row("SELECT revoked_at IS NULL FROM api_keys WHERE id='current'", [], |row| row
                    .get::<_, bool>(0))
                .unwrap(),
            true
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn app_restore_without_installation_storage_fails_instead_of_falling_back_to_full_restore() {
        let error = ensure_app_restore_storage(Some("selected_app"), false).unwrap_err();
        assert!(error.to_string().contains("Per-app historical restore requires installation storage."));
        assert!(ensure_app_restore_storage(None, false).is_ok());
    }

    #[test]
    fn historical_restore_retires_app_calls_and_pauses_notice_intents() {
        let root = scratch("retired-app-work");
        let data = crate::layout::data(&root, "app");
        std::fs::create_dir_all(&data).unwrap();
        let database = data.join("database.sqlite");
        {
            let db = Connection::open(&database).unwrap();
            db.execute_batch("CREATE TABLE __konae_calls(id TEXT PRIMARY KEY, state TEXT, error TEXT, leased_until INTEGER, then_state TEXT, then_message TEXT);
                INSERT INTO __konae_calls VALUES('pending','pending',NULL,100,'pending',NULL);
                INSERT INTO __konae_calls VALUES('processing','delivered',NULL,100,'processing',NULL);
                CREATE TABLE __konae_notify_intents(id TEXT PRIMARY KEY,payload_json TEXT,state TEXT,created_at INTEGER);
                INSERT INTO __konae_notify_intents VALUES('notice','{}','pending',1);").unwrap();
        }
        crate::usage::schedule_baseline(&data, "every-minute", "60s", 12).unwrap();
        let usage = Connection::open(data.join(crate::usage::USAGE_DATABASE)).unwrap();
        usage
            .execute("INSERT INTO scheduled_runs(action,at,outcome,changes) VALUES('every-minute',1,'ok',2)", [])
            .unwrap();
        drop(usage);
        retire_restored_work(&root).unwrap();
        retire_restored_work(&root).unwrap();
        let db = Connection::open(&database).unwrap();
        let call: (String, String, Option<i64>) = db
            .query_row("SELECT state,error,leased_until FROM __konae_calls WHERE id='pending'", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(call, ("failed".into(), "restored-outcome-unknown".into(), None));
        assert_eq!(
            db.query_row("SELECT then_state FROM __konae_calls WHERE id='processing'", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "interrupted"
        );
        assert_eq!(
            db.query_row("SELECT transfer_state FROM __konae_notify_intents WHERE id='notice'", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "paused"
        );
        drop(db);
        assert!(crate::usage::schedule_slots(&data).unwrap().is_empty());
        assert_eq!(count(&data.join(crate::usage::USAGE_DATABASE), "SELECT count(*) FROM scheduled_runs"), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshot_refuses_a_missing_source_without_creating_either_file() {
        let root = scratch("missing-snapshot");
        std::fs::create_dir(&root).unwrap();
        assert!(vacuum_into(&root.join("source.sqlite"), &root.join("copy.sqlite")).is_err());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        std::fs::remove_dir(root).unwrap();
    }

    #[tokio::test]
    async fn a_copy_restores_a_legacy_draft_without_creating_optional_stores() {
        let root = scratch("draft-inventory");
        let source = root.join("live");
        let copies = root.join("copies");
        let restored = root.join("restored");
        let id = "old_draft";
        crate::Settings::new(id, "Project", "project", &json!({"version":1})).write(&source).await.unwrap();
        let app = crate::layout::sources(&source, id);
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("index.html"), "<main>Draft</main>").unwrap();
        let private = crate::layout::private(&source, id);
        std::fs::create_dir_all(&private).unwrap();
        let metadata = json!({"name":"Original draft","slug":"original","manifest":{"version":1},"directories":["empty"],"updatedAt":77});
        std::fs::write(private.join("sources.json"), metadata.to_string()).unwrap();
        let original = crate::sources::read(&source, id).await.unwrap().unwrap();
        let state = state(&source);
        run_copy(&state, &[Target::Directory(copies.clone())]).await.unwrap();
        let summary = restore(&Source::Directory(copies), None, &restored, None, &state.installation).await.unwrap();
        assert_eq!(summary.deployments, 0);
        assert_eq!(original["name"], "Original draft");
        assert_eq!(crate::sources::read(&restored, id).await.unwrap(), Some(original));
        for volume in [&source, &restored] {
            assert!(!crate::layout::data(volume, id).exists());
            assert!(!crate::layout::dist(volume, id).exists());
            assert!(!volume.join("google.sqlite").exists());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_copy_carries_the_custom_domain_with_the_record_and_the_maintenance_state() {
        let root = std::env::temp_dir().join(format!("konae-copy-domain-{}", uuid::Uuid::new_v4()));
        let (source, target) = (root.join("source"), root.join("target"));
        std::fs::create_dir_all(source.join(".konae")).unwrap();
        for name in [
            "deployment.json",
            crate::maintenance::MARKER_FILE,
            crate::domain::RECORD_FILE,
            crate::path::RECORD_FILE,
            crate::hostname::RECORD_FILE,
            "stray.tmp",
        ] {
            std::fs::write(source.join(".konae").join(name), "{}").unwrap();
        }
        let target = target.join(".konae");
        cut::test_deployment(&source, target.parent().unwrap()).unwrap();
        assert!(target.join("deployment.json").exists());
        assert!(target.join(crate::domain::RECORD_FILE).exists());
        assert!(target.join(crate::path::RECORD_FILE).exists());
        assert!(target.join(crate::hostname::RECORD_FILE).exists());
        assert!(target.join(crate::maintenance::MARKER_FILE).exists());
        assert!(!target.join("stray.tmp").exists());
        let _ = std::fs::remove_dir_all(root);
    }
    use crate::{Deployment, SignupPolicy, auth::AuthService, initialize_database, load_deployments, read_artifact};
    use std::sync::Arc;

    fn installed_entries(root: &Path) -> usize {
        std::fs::read_dir(root)
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().file_name() != crate::file_store::KERNEL_LOCK_FILE)
            .count()
    }

    fn scratch(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("konae-{label}-{}", uuid::Uuid::new_v4()))
    }

    #[cfg(unix)]
    #[test]
    fn directory_copies_link_unchanged_files_and_copy_changed_files() {
        use std::os::unix::fs::MetadataExt;
        let root = scratch("hard-link");
        let (directory, first, second) = (root.join("copies"), root.join("first"), root.join("second"));
        let path = "apps/app/data/usage.sqlite";
        std::fs::create_dir_all(first.join("apps/app/data")).unwrap();
        std::fs::create_dir_all(second.join("apps/app/data")).unwrap();
        std::fs::write(first.join(path), b"same bytes").unwrap();
        std::fs::write(second.join(path), b"same bytes").unwrap();
        let (size, sha256) = checksum_file(&first.join(path)).unwrap();
        let manifest = |copy_id: &str| Manifest {
            version: 1,
            copy_id: copy_id.into(),
            created_at: 0,
            files: vec![ManifestFile { path: path.into(), size, sha256: sha256.clone(), home_copy: None }],
            encryption: None,
            mac: None,
        };
        std::fs::write(first.join(MANIFEST), serde_json::to_vec(&manifest("2026-01-01T00-00-00.000Z")).unwrap())
            .unwrap();
        let first_id = "2026-01-01T00-00-00.000Z";
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::rename(&first, directory.join(first_id)).unwrap();
        send_to_directory(
            &second,
            &directory,
            "2026-01-01T01-00-00.000Z",
            &manifest("2026-01-01T01-00-00.000Z"),
            &HashMap::new(),
            &Installation::for_test(),
        )
        .unwrap();
        let original = std::fs::metadata(directory.join(first_id).join(path)).unwrap();
        let linked = std::fs::metadata(directory.join("2026-01-01T01-00-00.000Z").join(path)).unwrap();
        assert_eq!((original.dev(), original.ino()), (linked.dev(), linked.ino()));
        assert!(linked.nlink() >= 2);
        std::fs::write(second.join(path), b"changed bytes").unwrap();
        let (size, sha256) = checksum_file(&second.join(path)).unwrap();
        let changed = ManifestFile { path: path.into(), size, sha256, home_copy: None };
        let mut changed_manifest = manifest("2026-01-01T02-00-00.000Z");
        changed_manifest.files = vec![changed];
        send_to_directory(
            &second,
            &directory,
            "2026-01-01T02-00-00.000Z",
            &changed_manifest,
            &HashMap::new(),
            &Installation::for_test(),
        )
        .unwrap();
        let changed_inode = std::fs::metadata(directory.join("2026-01-01T02-00-00.000Z").join(path)).unwrap();
        assert_ne!(linked.ino(), changed_inode.ino());
        let _ = std::fs::remove_dir_all(root);
    }

    fn state(root: &Path) -> AppState {
        AppState::for_test(root)
    }

    struct CountingStore {
        inner: crate::file_store::LocalFolder,
        gets: Arc<std::sync::atomic::AtomicUsize>,
        get_bytes: Arc<std::sync::atomic::AtomicU64>,
    }

    impl crate::file_store::FileStore for CountingStore {
        fn kind(&self) -> &'static str {
            self.inner.kind()
        }
        fn put<'a>(
            &'a self,
            deployment: &'a str,
            file: &'a str,
            source: &'a Path,
        ) -> crate::file_store::BoxFuture<'a, Result<()>> {
            self.inner.put(deployment, file, source)
        }
        fn get<'a>(
            &'a self,
            deployment: &'a str,
            file: &'a str,
            range: Option<std::ops::Range<u64>>,
        ) -> crate::file_store::BoxFuture<'a, Result<Option<crate::file_store::Blob>>> {
            let gets = self.gets.clone();
            let get_bytes = self.get_bytes.clone();
            let future = self.inner.get(deployment, file, range);
            Box::pin(async move {
                let blob = future.await?;
                if let Some(blob) = blob {
                    gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    get_bytes.fetch_add(blob.length, std::sync::atomic::Ordering::SeqCst);
                    Ok(Some(blob))
                } else {
                    Ok(None)
                }
            })
        }
        fn delete<'a>(&'a self, deployment: &'a str, file: &'a str) -> crate::file_store::BoxFuture<'a, Result<()>> {
            self.inner.delete(deployment, file)
        }
        fn objects<'a>(
            &'a self,
            deployment: &'a str,
        ) -> crate::file_store::BoxFuture<'a, Result<Vec<crate::file_store::StoredObject>>> {
            self.inner.objects(deployment)
        }
        fn deployments(&self) -> crate::file_store::BoxFuture<'_, Result<Vec<String>>> {
            self.inner.deployments()
        }
    }

    #[tokio::test]
    async fn staging_reads_each_indexed_blob_and_accepts_an_import_under_the_same_id() {
        let (source, copies, restored) =
            (scratch("copy-state-source"), scratch("copy-state-target"), scratch("copy-state-restored"));
        let (deployment, _) = seed(&source);
        let files = crate::layout::files(&source, &deployment.id);
        let index: Value = serde_json::from_slice(&std::fs::read(files.join("index.json")).unwrap()).unwrap();
        let id = index[0]["id"].as_str().unwrap().to_owned();
        let gets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let get_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut state = state(&source);
        state.files.store = Arc::new(CountingStore {
            inner: crate::file_store::LocalFolder::new(&source),
            gets: gets.clone(),
            get_bytes: get_bytes.clone(),
        });
        run_copy(&state, &[Target::Directory(copies.clone())]).await.unwrap();
        assert_eq!(gets.load(std::sync::atomic::Ordering::SeqCst), 1);
        run_copy(&state, &[Target::Directory(copies.clone())]).await.unwrap();
        assert_eq!(
            gets.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the second copy verifies the source bytes again"
        );
        tokio::time::sleep(Duration::from_millis(3)).await;
        let import_dir = scratch("copy-state-import");
        std::fs::create_dir_all(&import_dir).unwrap();
        std::fs::write(
            import_dir.join("index.json"),
            json!([{"id": id, "name": "attachment", "size": 10, "visibility": "private"}]).to_string(),
        )
        .unwrap();
        std::fs::write(import_dir.join(format!("{id}.blob")), b"imported!!").unwrap();
        let archive = import_dir.join("files.tar");
        crate::package::folder_files_tar(&import_dir, &archive).unwrap();
        let accounts = Connection::open_in_memory().unwrap();
        accounts.execute_batch("CREATE TABLE app_users(id TEXT PRIMARY KEY);").unwrap();
        let blobs = crate::file_store::BlockingFiles::new(state.files.store.clone(), &deployment.id);
        tokio::task::spawn_blocking(move || {
            crate::package::unpack_into(&archive, &accounts, &files, &blobs, &Default::default())
        })
        .await
        .unwrap()
        .unwrap();
        run_copy(&state, &[Target::Directory(copies.clone())]).await.unwrap();
        assert_eq!(
            gets.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "the import reused an ID with different bytes and the copy read it fresh"
        );
        restore(
            &Source::Directory(copies.clone()),
            None,
            &restored,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(crate::layout::files(&restored, &deployment.id).join(format!("{id}.blob"))).unwrap(),
            b"imported!!"
        );
        std::fs::remove_file(source.join(".copy-state.json")).unwrap();
        run_copy(&state, &[Target::Directory(copies.clone())]).await.unwrap();
        assert_eq!(gets.load(std::sync::atomic::Ordering::SeqCst), 4, "missing state forces a full blob read");
        for path in [source, copies, restored, import_dir] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    fn seed(root: &Path) -> (Deployment, String) {
        let app_id = uuid::Uuid::new_v4().to_string();
        let deployment = Deployment {
            id: app_id.clone(),
            project_id: app_id,
            project_name: "Copy test".into(),
            slug: "app".into(),
            url: "http://copy-test.localhost".into(),
            created_at: now_ms(),
            released_at: 0,
            source_digest: None,
            manifest: json!({"visibility": "public"}),
            hostname: "copy-test.localhost".into(),
            actions: "{}".into(),
            artifact_version: "v1".into(),
            signup_policy: SignupPolicy::default(),
            sign_in_methods: crate::default_sign_in_methods(),
            contact_email: None,
            modules: crate::modules::auth_enabled_defaults(),
            released_schema: String::new(),
            server: None,
        };
        let folder = crate::layout::folder(root, &deployment.id);
        std::fs::create_dir_all(folder.join("dist")).unwrap();
        std::fs::write(folder.join("dist/index.html"), "<main>copied app</main>").unwrap();
        crate::write_record_for_test(root, &deployment);
        std::fs::create_dir_all(folder.join("data")).unwrap();
        initialize_database(&folder.join("data/database.sqlite")).unwrap();
        Connection::open(folder.join("data/database.sqlite"))
            .unwrap()
            .execute_batch("CREATE TABLE notes(body TEXT); INSERT INTO notes VALUES ('kept');")
            .unwrap();
        let session = AuthService::open(folder.join("data/identity.sqlite"))
            .unwrap()
            .signup("writer@copy.test", "correct horse battery")
            .unwrap();
        std::fs::create_dir_all(folder.join("data/files")).unwrap();
        let file_id = uuid::Uuid::new_v4().to_string();
        std::fs::write(folder.join("data/files").join(format!("{file_id}.blob")), b"attachment").unwrap();
        std::fs::write(folder.join("data/files/index.json"), json!([{"id": file_id, "size": 10}]).to_string()).unwrap();
        std::fs::write(folder.join("data/files/.index.json.tmp-x"), "temporary").unwrap();
        std::fs::create_dir_all(folder.join(".konae/backups")).unwrap();
        let backup_id = uuid::Uuid::new_v4().to_string();
        let backup_dir = crate::layout::backups(root, &deployment.id);
        let snapshot = backup_dir.join(format!("{backup_id}.sqlite"));
        vacuum_into(&folder.join("data/database.sqlite"), &snapshot).unwrap();
        let record = json!({"id": backup_id, "key": format!("{backup_id}.sqlite"), "sizeBytes": snapshot.metadata().unwrap().len(), "label": "Manual", "createdAt": 1});
        std::fs::write(backup_dir.join(format!("{backup_id}.json")), record.to_string()).unwrap();
        std::fs::write(folder.join(".konae/backups/portable-data-x.sqlite"), "scratch").unwrap();
        crate::http::secrets_call(
            &crate::http::secrets_store(root, &deployment.id).unwrap(),
            &deployment.id,
            None,
            "secret_set",
            &json!({"name": "hook", "value": "a-copied-route-secret"}),
        )
        .unwrap();
        AuthService::open(root.join("accounts.sqlite"))
            .unwrap()
            .signup("operator@copy.test", "correct horse battery")
            .unwrap();
        (deployment, session.token)
    }

    fn count(path: &Path, sql: &str) -> i64 {
        Connection::open(path).unwrap().query_row(sql, [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn copy_ids_are_sortable_utc_timestamps() {
        let at = 1_793_973_600_123;
        assert_eq!(copy_id(at), "2026-11-06T14-00-00.123Z");
        assert_eq!(parse_copy_id(&copy_id(at)), Some(at));
        assert_eq!(parse_copy_id("2026-02-30T00-00-00.000Z"), None);
        assert_eq!(parse_copy_id(".partial-2026-11-06T14-00-00.123Z"), None);
        assert!(copy_id(at) < copy_id(at + 1));
    }

    #[test]
    fn retention_keeps_24_recent_copies_and_one_a_day_for_30_days() {
        let now = 1_793_973_600_000;
        let hour = 3_600_000;
        let ids = (0..40 * 24).map(|n| copy_id(now - n * hour)).collect::<Vec<_>>();
        let mut kept = ids.clone();
        let expired = expired_copies(&ids, now);
        kept.retain(|id| !expired.contains(id));
        kept.sort();
        kept.reverse();
        assert_eq!(&kept[..24], &ids[..24], "the 24 newest stay");
        let older = &kept[24..];
        let days = older.iter().map(|id| parse_copy_id(id).unwrap() / DAY_MS).collect::<HashSet<_>>();
        assert_eq!(days.len(), older.len(), "one copy a day beyond the newest 24");
        assert!(older.iter().all(|id| now - parse_copy_id(id).unwrap() <= 30 * DAY_MS));
        assert!(older.len() >= 29, "about 30 daily copies, kept {}", older.len());
        assert!(expired_copies(&["not-a-copy".into()], now).is_empty());
    }

    #[test]
    fn copy_settings_refuse_unsafe_targets() {
        let data = Path::new("/srv/konae/data");
        assert!(CopyConfig::parse(Vec::new(), None, None, None, data, false).unwrap().is_none());
        let config = CopyConfig::parse(Vec::new(), Some("/mnt/second"), Some("1"), None, data, true).unwrap().unwrap();
        assert_eq!(
            config.targets,
            vec![Target::Directory("/mnt/second".into()), Target::S3 { prefix: "copies/".into() }]
        );
        assert_eq!(config.interval, Duration::from_secs(3600));
        let refuse = |dir, copy_s3, interval, s3| {
            CopyConfig::parse(Vec::new(), dir, copy_s3, interval, data, s3).unwrap_err().to_string()
        };
        assert!(refuse(Some("/srv/konae/data/copies"), None, None, false).contains("outside"));
        assert!(
            refuse(None, Some("1"), None, false).starts_with("KONAE_COPY_S3=1 needs a configured copy destination.")
        );
        assert_eq!(refuse(None, Some("copies/"), None, true), "KONAE_COPY_S3 must be 1 when set.");
        assert!(refuse(Some("/mnt/second"), None, Some("0"), false).contains("above zero"));
    }

    #[tokio::test]
    async fn a_copy_of_an_s3_installation_carries_the_file_bytes() {
        let (source, copies, restored) =
            (scratch("copy-s3-source"), scratch("copy-s3-target"), scratch("copy-s3-restored"));
        let (deployment, _) = seed(&source);
        let mut state = state(&source);
        let s3: Arc<dyn crate::file_store::FileStore> = Arc::new(crate::file_store::tests::test_s3_store().await);
        state.files.store = s3.clone();
        let files = crate::layout::files(&source, &deployment.id);
        let seeded: Value = serde_json::from_slice(&std::fs::read(files.join("index.json")).unwrap()).unwrap();
        let kept = seeded[0]["id"].as_str().unwrap().to_owned();
        let vanished = uuid::Uuid::new_v4().to_string();
        s3.put(&deployment.id, &kept, &files.join(format!("{kept}.blob"))).await.unwrap();
        std::fs::remove_file(files.join(format!("{kept}.blob"))).unwrap();
        std::fs::write(
            files.join("index.json"),
            json!([{"id": kept, "size": 10}, {"id": vanished, "size": 12}]).to_string(),
        )
        .unwrap();

        let error = run_copy(&state, &[Target::Directory(copies.clone())]).await.unwrap_err();
        assert!(error.to_string().contains(&vanished), "{error}");
        std::fs::write(files.join("index.json"), seeded.to_string()).unwrap();
        run_copy(&state, &[Target::Directory(copies.clone())]).await.unwrap();
        restore(
            &Source::Directory(copies.clone()),
            None,
            &restored,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .unwrap();
        let folder = crate::layout::files(&restored, &deployment.id);
        assert_eq!(std::fs::read(folder.join(format!("{kept}.blob"))).unwrap(), b"attachment");
        let index: Value = serde_json::from_slice(&std::fs::read(folder.join("index.json")).unwrap()).unwrap();
        assert_eq!(index, seeded);
        assert!(!restored.join(crate::file_store::MARKER_FILE).exists(), "a restore starts on its folder");
        for path in [source, copies, restored] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn an_s3_copy_destination_keeps_live_file_bytes_on_disk() {
        let (source, restored) = (scratch("copy-local-live"), scratch("copy-local-restored"));
        let (deployment, _) = seed(&source);
        let files = crate::layout::files(&source, &deployment.id);
        let index: Value = serde_json::from_slice(&std::fs::read(files.join("index.json")).unwrap()).unwrap();
        let file_id = index[0]["id"].as_str().unwrap();
        let live_path = files.join(format!("{file_id}.blob"));
        assert_eq!(std::fs::read(&live_path).unwrap(), b"attachment");

        let mut state = state(&source);
        let client = fake_s3_client().await;
        state.copy_s3 = Some((client.clone(), "copy-only".into()));
        Arc::get_mut(&mut state.copies).unwrap().key = Some(Arc::new(CopyKey::derive(TEST_SECRET)));
        assert_eq!(state.files.store.kind(), "local");

        let target = Target::S3 { prefix: S3_PREFIX.into() };
        let id = run_copy(&state, std::slice::from_ref(&target)).await.unwrap();
        assert_eq!(std::fs::read(&live_path).unwrap(), b"attachment", "a copy does not move the live attachment");
        let remote = Source::S3 { client, bucket: "copy-only".into(), prefix: S3_PREFIX.into() };
        restore(&remote, Some(&id), &restored, state.copies.key(), &crate::installation::Installation::for_test())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(crate::layout::files(&restored, &deployment.id).join(format!("{file_id}.blob"))).unwrap(),
            b"attachment"
        );

        let _ = std::fs::remove_dir_all(source);
        let _ = std::fs::remove_dir_all(restored);
    }

    #[tokio::test]
    async fn a_copy_restores_the_same_app_into_an_empty_data_directory() {
        let (source, copies, restored) = (scratch("copy-source"), scratch("copy-target"), scratch("copy-restored"));
        let (deployment, old_token) = seed(&source);
        let state = state(&source);
        let id = run_copy(&state, &[Target::Directory(copies.clone())]).await.unwrap();
        assert!(!source.join(".copy-staging").exists(), "staging is removed after a copy");
        let health = state.copies.health();
        assert_eq!(health["targets"].as_array().unwrap().len(), 0, "no configured targets in this state");

        let copied = crate::layout::folder(&copies.join(&id), &deployment.id);
        assert!(!copied.join("files/.index.json.tmp-x").exists(), "temporary files stay behind");
        assert!(!copied.join(".konae/backups/portable-data-x.sqlite").exists(), "export scratch stays behind");

        let summary = restore(
            &Source::Directory(copies.clone()),
            None,
            &restored,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .unwrap();
        assert_eq!((summary.copy_id.as_str(), summary.deployments), (id.as_str(), 1));
        let loaded = load_deployments(&restored, "http://localhost").await.unwrap();
        let served = loaded.get("copy-test.localhost").expect("the restored Kernel knows the app");
        assert_eq!(
            read_artifact(&self::state(&restored), served, "index.html").await.unwrap(),
            b"<main>copied app</main>"
        );
        let folder = crate::layout::folder(&restored, &deployment.id);
        assert_eq!(count(&folder.join("data/database.sqlite"), "SELECT COUNT(*) FROM notes"), 1);
        let identity = AuthService::open(folder.join("data/identity.sqlite")).unwrap();
        assert!(matches!(identity.authenticate(Some(&old_token)), Ok(None)), "the old session is gone");
        identity.login("writer@copy.test", "correct horse battery").expect("the account and password survive");
        AuthService::open(restored.join("accounts.sqlite"))
            .unwrap()
            .login("operator@copy.test", "correct horse battery")
            .expect("the installation account survives");
        assert_eq!(
            count(&restored.join("accounts.sqlite"), "SELECT COUNT(*) FROM app_sessions"),
            1,
            "only the new login"
        );
        let index: Value =
            serde_json::from_slice(&std::fs::read(folder.join("data/files/index.json")).unwrap()).unwrap();
        let file_id = index[0]["id"].as_str().unwrap();
        assert_eq!(std::fs::read(folder.join("data/files").join(format!("{file_id}.blob"))).unwrap(), b"attachment");
        assert_eq!(
            std::fs::read_dir(folder.join(".konae/backups")).unwrap().count(),
            2,
            "the backup record and its database travel"
        );
        assert!(
            crate::http::holds_route_secret(
                &crate::http::secrets_store(&restored, &deployment.id).unwrap(),
                "a-copied-route-secret"
            )
            .unwrap(),
            "the app's secrets travel in a copy"
        );
        assert!(
            std::fs::read_dir(&restored).unwrap().all(|entry| !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".restore-"))
        );

        let message = restore(
            &Source::Directory(copies.clone()),
            None,
            &restored,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(message.contains("not empty"), "{message}");
        for path in [source, copies, restored] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn a_restore_applies_the_revocation_record_or_holds_without_it() {
        let (source, copies, restored, held) =
            (scratch("record-source"), scratch("record-target"), scratch("record-restored"), scratch("record-held"));
        let (deployment, _) = seed(&source);
        let state = state(&source);
        run_copy(&state, &[Target::Directory(copies.clone())]).await.unwrap();
        assert!(
            copies.join(recovery::LEDGER_DIR).join(recovery::LEDGER_START).is_file(),
            "the first copy starts the record"
        );
        let identity = crate::layout::identity(&source, &deployment.id);
        let user: String =
            Connection::open(&identity).unwrap().query_row("SELECT id FROM app_users", [], |r| r.get(0)).unwrap();
        let entry = recovery::Entry::new("app-user", Some(&deployment.id), &user, "suspended");
        recovery::write(&[Target::Directory(copies.clone())], None, "data", &entry, None).await.unwrap();

        let summary = restore(
            &Source::Directory(copies.clone()),
            None,
            &restored,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .unwrap();
        assert!(summary.reconciled.as_ref().is_ok_and(|changed| *changed >= 1), "{:?}", summary.reconciled);
        assert!(recovery::hold(&restored).is_none());
        let folder = crate::layout::folder(&restored, &deployment.id);
        let restored_auth = AuthService::open(folder.join("data/identity.sqlite")).unwrap();
        assert!(
            restored_auth.login("writer@copy.test", "correct horse battery").is_err(),
            "the suspension survives the restore"
        );

        std::fs::remove_file(copies.join(recovery::LEDGER_DIR).join(recovery::LEDGER_START)).unwrap();
        let summary = restore(
            &Source::Directory(copies.clone()),
            None,
            &held,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .unwrap();
        assert!(summary.reconciled.as_ref().is_err_and(|reason| reason.contains("started.json")));
        assert!(recovery::hold(&held).is_some(), "an unreadable record keeps the installation in maintenance");
        assert!(crate::maintenance::pause(&held, &deployment.id).is_some());
        for path in [source, copies, restored, held] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn a_copy_carries_the_maintenance_state() {
        let (source, copies, restored) =
            (scratch("marker-source"), scratch("marker-target"), scratch("marker-restored"));
        let (deployment, _) = seed(&source);
        std::fs::create_dir_all(crate::layout::private(&source, &deployment.id)).unwrap();
        std::fs::write(
            crate::layout::private(&source, &deployment.id).join(crate::maintenance::MARKER_FILE),
            json!({"since": 1}).to_string(),
        )
        .unwrap();
        run_copy(&state(&source), &[Target::Directory(copies.clone())]).await.unwrap();
        restore(
            &Source::Directory(copies.clone()),
            None,
            &restored,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .unwrap();
        let message =
            crate::maintenance::pause(&restored, &deployment.id).expect("the restored app stays in maintenance");
        assert!(message.contains("in maintenance"));
        for path in [source, copies, restored] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    fn seal_copy(plain: &Path, sealed: &Path, id: &str, key: &CopyKey) {
        let manifest: Manifest =
            serde_json::from_slice(&std::fs::read(plain.join(id).join(MANIFEST)).unwrap()).unwrap();
        for file in &manifest.files {
            let target = sealed.join(id).join(&file.path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(
                &target,
                key.seal(id, &file.path, std::fs::read(plain.join(id).join(&file.path)).unwrap()).unwrap(),
            )
            .unwrap();
        }
        std::fs::write(sealed.join(id).join(MANIFEST), serde_json::to_vec(&sealed_manifest(&manifest, key)).unwrap())
            .unwrap();
        copy_tree(&plain.join(recovery::LEDGER_DIR), &sealed.join(recovery::LEDGER_DIR)).unwrap();
    }

    #[tokio::test]
    async fn an_encrypted_copy_restores_only_with_its_secret() {
        let (source, plain, sealed) = (scratch("sealed-source"), scratch("sealed-plain"), scratch("sealed-copy"));
        let (deployment, _) = seed(&source);
        let id = run_copy(&state(&source), &[Target::Directory(plain.clone())]).await.unwrap();
        let key = CopyKey::derive("a copy secret that is long enough for tests");
        seal_copy(&plain, &sealed, &id, &key);
        let database = format!("apps/{}/data/database.sqlite", deployment.id);
        let bytes = std::fs::read(sealed.join(&id).join(&database)).unwrap();
        assert!(!bytes.windows(4).any(|w| w == b"kept"), "rows are not readable at rest");

        let refused_root = scratch("sealed-refused");
        let without = restore(
            &Source::Directory(sealed.clone()),
            None,
            &refused_root,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(without.contains("is encrypted") && without.contains("KONAE_COPY_SECRET"), "{without}");
        let wrong = CopyKey::derive("another secret that is long enough for tests");
        let refused = restore(
            &Source::Directory(sealed.clone()),
            None,
            &refused_root,
            Some(&wrong),
            &crate::installation::Installation::for_test(),
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(refused.contains("does not open"), "{refused}");

        let identity = format!("apps/{}/data/identity.sqlite", deployment.id);
        let moved = scratch("sealed-moved-copy");
        copy_tree(&sealed, &moved).unwrap();
        std::fs::copy(moved.join(&id).join(&identity), moved.join(&id).join(&database)).unwrap();
        let damaged = restore(
            &Source::Directory(moved.clone()),
            Some(&id),
            &refused_root,
            Some(&key),
            &crate::installation::Installation::for_test(),
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(damaged.contains("does not decrypt"), "{damaged}");

        let restored = scratch("sealed-restored");
        restore(
            &Source::Directory(sealed.clone()),
            Some(&id),
            &restored,
            Some(&key),
            &crate::installation::Installation::for_test(),
        )
        .await
        .unwrap();
        let folder = crate::layout::folder(&restored, &deployment.id);
        assert_eq!(count(&folder.join("data/database.sqlite"), "SELECT COUNT(*) FROM notes"), 1);
        AuthService::open(folder.join("data/identity.sqlite"))
            .unwrap()
            .login("writer@copy.test", "correct horse battery")
            .unwrap();
        assert_eq!(installed_entries(&refused_root), 0, "a refused restore installs nothing");
        for path in [source, plain, sealed, restored, moved, refused_root] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    async fn fake_s3_client() -> S3Client {
        fake_s3_client_with_metrics().await.0
    }

    async fn fake_s3_client_with_metrics() -> (S3Client, crate::file_store::tests::FakeS3Metrics) {
        let credentials = aws_credential_types::Credentials::new("konae", "konae-secret", None, None, "copies-test");
        let (endpoint, metrics) = crate::file_store::tests::fake_s3_with_metrics().await;
        let config = aws_sdk_s3::config::Builder::new()
            .behavior_version(aws_sdk_s3::config::BehaviorVersion::latest())
            .region(aws_sdk_s3::config::Region::new("us-east-1"))
            .credentials_provider(credentials)
            .endpoint_url(endpoint)
            .force_path_style(true)
            .request_checksum_calculation(aws_sdk_s3::config::RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(aws_sdk_s3::config::ResponseChecksumValidation::WhenRequired)
            .build();
        (S3Client::from_conf(config), metrics)
    }

    type S3MetricTotals = HashMap<&'static str, (usize, u64, u64)>;

    fn s3_metrics_delta(
        before: &[crate::file_store::tests::FakeS3Request],
        after: &[crate::file_store::tests::FakeS3Request],
    ) -> (S3MetricTotals, Vec<crate::file_store::tests::FakeS3Request>) {
        let new = after[before.len()..].to_vec();
        let mut totals = HashMap::new();
        for request in &new {
            let entry = totals.entry(request.method).or_insert((0, 0, 0));
            entry.0 += 1;
            entry.1 += request.request_bytes;
            entry.2 += request.response_bytes;
        }
        (totals, new)
    }

    fn s3_metrics_text(totals: &S3MetricTotals) -> String {
        ["GET", "PUT", "LIST", "DELETE"]
            .into_iter()
            .map(|method| {
                let (count, request_bytes, response_bytes) = totals.get(method).copied().unwrap_or_default();
                format!("{method}={count} request_bytes={request_bytes} response_bytes={response_bytes}")
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    #[tokio::test]
    async fn s3_copies_upload_only_changed_objects_and_restore_v2_references() {
        let (source, restored) = (scratch("incremental-s3-source"), scratch("incremental-s3-restored"));
        let (deployment, _) = seed(&source);
        let blob_dir = crate::layout::files(&source, &deployment.id);
        let index: Value = serde_json::from_slice(&std::fs::read(blob_dir.join("index.json")).unwrap()).unwrap();
        let blob_id = index[0]["id"].as_str().unwrap();
        let mut state = state(&source);
        let (client, metrics) = fake_s3_client_with_metrics().await;
        state.copy_s3 = Some((client.clone(), "data".into()));
        Arc::get_mut(&mut state.copies).unwrap().key = Some(Arc::new(CopyKey::derive(TEST_SECRET)));
        let target = s3_target();
        let store_gets = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let store_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        state.files.store = Arc::new(CountingStore {
            inner: crate::file_store::LocalFolder::new(&source),
            gets: store_gets.clone(),
            get_bytes: store_bytes.clone(),
        });
        let before_first = metrics.snapshot();
        let first = run_copy(&state, std::slice::from_ref(&target)).await.unwrap();
        let (first_s3, _) = s3_metrics_delta(&before_first, &metrics.snapshot());
        let first_downloaded = store_bytes.load(std::sync::atomic::Ordering::SeqCst);
        let first_store_gets = store_gets.load(std::sync::atomic::Ordering::SeqCst);
        let first_sizes = s3_object_sizes(&client, "data", &format!("copies/{first}/")).await.unwrap();
        let first_uploaded: u64 =
            first_sizes.iter().filter(|(key, _)| !key.ends_with(MANIFEST)).map(|(_, size)| size).sum();
        let first_manifest_bytes = read_s3_bytes(&client, "data", &format!("copies/{first}/{MANIFEST}")).await.unwrap();
        let mut legacy: Manifest = serde_json::from_slice(&first_manifest_bytes).unwrap();
        legacy.version = 1;
        for file in &mut legacy.files {
            file.home_copy = None;
        }
        let legacy = sealed_manifest(&legacy, state.copies.key().unwrap());
        client
            .put_object()
            .bucket("data")
            .key(format!("copies/{first}/{MANIFEST}"))
            .body(ByteStream::from(serde_json::to_vec(&legacy).unwrap()))
            .send()
            .await
            .unwrap();
        let copy_state_path = source.join(".copy-state.json");
        let mut copy_state: CopyState = serde_json::from_slice(&std::fs::read(&copy_state_path).unwrap()).unwrap();
        copy_state.s3_manifests.insert(manifest_cache_key(&s3_source(&client), &first), legacy);
        std::fs::write(copy_state_path, serde_json::to_vec(&copy_state).unwrap()).unwrap();
        tokio::time::sleep(Duration::from_millis(2)).await;
        let before_second = metrics.snapshot();
        let second_store_gets_before = store_gets.load(std::sync::atomic::Ordering::SeqCst);
        let second = run_copy(&state, std::slice::from_ref(&target)).await.unwrap();
        let (second_s3, second_requests) = s3_metrics_delta(&before_second, &metrics.snapshot());
        let second_store_gets = store_gets.load(std::sync::atomic::Ordering::SeqCst) - second_store_gets_before;
        let second_downloaded = store_bytes.load(std::sync::atomic::Ordering::SeqCst) - first_downloaded;
        let second_keys = list_s3_keys(&client, "data", &format!("copies/{second}/")).await.unwrap();
        let second_sizes = s3_object_sizes(&client, "data", &format!("copies/{second}/")).await.unwrap();
        let second_uploaded: u64 =
            second_sizes.iter().filter(|(key, _)| !key.ends_with(MANIFEST)).map(|(_, size)| size).sum();
        assert_eq!(second_keys, vec![format!("copies/{second}/{MANIFEST}")]);
        assert_eq!(second_store_gets, 1);
        assert_eq!(second_downloaded, 10);
        assert!(second_requests.iter().any(|request| request.method == "GET" && request.key.ends_with(".blob")));
        tokio::time::sleep(Duration::from_millis(2)).await;
        std::fs::write(blob_dir.join(format!("{blob_id}.blob")), b"new attachment bytes").unwrap();
        let updated_index =
            json!([{"id": blob_id, "size": 20, "sha256": hex::encode(Sha256::digest(b"new attachment bytes"))}]);
        std::fs::write(blob_dir.join("index.json"), updated_index.to_string()).unwrap();
        tokio::time::sleep(Duration::from_millis(3)).await;
        let before_third = metrics.snapshot();
        let third_store_gets_before = store_gets.load(std::sync::atomic::Ordering::SeqCst);
        let downloaded_before_third = store_bytes.load(std::sync::atomic::Ordering::SeqCst);
        let third = run_copy(&state, std::slice::from_ref(&target)).await.unwrap();
        let (third_s3, third_requests) = s3_metrics_delta(&before_third, &metrics.snapshot());
        let third_store_gets = store_gets.load(std::sync::atomic::Ordering::SeqCst) - third_store_gets_before;
        let changed_downloaded = store_bytes.load(std::sync::atomic::Ordering::SeqCst) - downloaded_before_third;
        let third_keys = list_s3_keys(&client, "data", &format!("copies/{third}/")).await.unwrap();
        let third_sizes = s3_object_sizes(&client, "data", &format!("copies/{third}/")).await.unwrap();
        let third_uploaded: u64 =
            third_sizes.iter().filter(|(key, _)| !key.ends_with(MANIFEST)).map(|(_, size)| size).sum();
        assert_eq!(third_keys.len(), 3, "the changed blob, index and manifest were written");
        let third_prefix = format!("data/copies/{third}/");
        let third_file_puts: Vec<_> = third_requests
            .iter()
            .filter(|request| {
                request.method == "PUT"
                    && request.key.starts_with(&third_prefix)
                    && !request.key.ends_with(&format!("/{MANIFEST}"))
            })
            .map(|request| request.key.as_str())
            .collect();
        assert_eq!(third_file_puts.len(), 2);
        assert!(third_file_puts.iter().any(|path| path.ends_with(&format!("/{blob_id}.blob"))));
        println!(
            "Copy {first}: file-store blob GETs {first_store_gets}, downloaded {first_downloaded} bytes; S3 {}; uploaded {first_uploaded} file bytes",
            s3_metrics_text(&first_s3)
        );
        println!(
            "Copy {second}: file-store blob GETs {second_store_gets}, downloaded {second_downloaded} bytes; S3 {}; uploaded {second_uploaded} file bytes",
            s3_metrics_text(&second_s3)
        );
        println!(
            "Copy {third}: file-store blob GETs {third_store_gets}, downloaded {changed_downloaded} bytes; S3 {}; uploaded {third_uploaded} file bytes",
            s3_metrics_text(&third_s3)
        );
        println!(
            "S3 copy objects after three copies: {}",
            list_s3_keys(&client, "data", "copies/").await.unwrap().len()
        );
        let bytes = read_s3_bytes(&client, "data", &format!("copies/{third}/{MANIFEST}")).await.unwrap();
        let manifest: Manifest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(manifest.version, 2);
        assert!(
            manifest.files.iter().any(|file| file.path.ends_with(&format!("{blob_id}.blob"))
                && file.home_copy.as_deref() == Some(third.as_str()))
        );
        assert!(
            manifest
                .files
                .iter()
                .filter(|file| !file.path.ends_with(&format!("{blob_id}.blob"))
                    && !file.path.ends_with("/files/index.json"))
                .all(|file| file.home_copy.as_deref() == Some(first.as_str()))
        );
        client.delete_object().bucket("data").key(format!("copies/{first}/{MANIFEST}")).send().await.unwrap();
        restore(
            &s3_source(&client),
            Some(&third),
            &restored,
            Some(state.copies.key().unwrap()),
            &crate::installation::Installation::for_test(),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(crate::layout::files(&restored, &deployment.id).join(format!("{blob_id}.blob"))).unwrap(),
            b"new attachment bytes"
        );
        for file in &manifest.files {
            if file.path.ends_with("/identity.sqlite") || file.path == "accounts.sqlite" {
                continue;
            }
            let source_file = source.join(&file.path);
            let restored_file = restored.join(&file.path);
            if file.path.ends_with("/database.sqlite") {
                let source_note: String = Connection::open(source_file)
                    .unwrap()
                    .query_row("SELECT body FROM notes", [], |row| row.get(0))
                    .unwrap();
                let restored_note: String = Connection::open(restored_file)
                    .unwrap()
                    .query_row("SELECT body FROM notes", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(source_note, restored_note, "{}", file.path);
                continue;
            }
            if file.path.ends_with("/secrets.sqlite") {
                let read = |path: &Path| {
                    let connection = Connection::open(path).unwrap();
                    let mut query = connection.prepare("SELECT name, value, use FROM secrets ORDER BY name").unwrap();
                    query
                        .query_map([], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
                        })
                        .unwrap()
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .unwrap()
                };
                assert_eq!(read(&source_file), read(&restored_file), "{}", file.path);
                continue;
            }
            if file.path.ends_with("/index.json") {
                let source_index: Value = serde_json::from_slice(&std::fs::read(source_file).unwrap()).unwrap();
                let restored_index: Value = serde_json::from_slice(&std::fs::read(restored_file).unwrap()).unwrap();
                assert_eq!(source_index, restored_index, "{}", file.path);
                continue;
            }
            assert_eq!(checksum_file(&source_file).unwrap(), (file.size, file.sha256.clone()), "source {}", file.path);
            assert_eq!(checksum_file(&restored_file).unwrap(), (file.size, file.sha256.clone()), "{}", file.path);
        }
        let before_fourth = metrics.snapshot();
        let fourth = run_copy(&state, std::slice::from_ref(&target)).await.unwrap();
        let (_, fourth_requests) = s3_metrics_delta(&before_fourth, &metrics.snapshot());
        assert_eq!(
            list_s3_keys(&client, "data", &format!("copies/{fourth}/")).await.unwrap(),
            vec![format!("copies/{fourth}/{MANIFEST}")]
        );
        let fourth_prefix = format!("data/copies/{fourth}/");
        let fourth_puts: Vec<_> = fourth_requests
            .iter()
            .filter(|request| request.method == "PUT" && request.key.starts_with(&fourth_prefix))
            .collect();
        assert_eq!(fourth_puts.len(), 1);
        assert!(fourth_puts[0].key.ends_with(&format!("/{MANIFEST}")));
        assert!(
            fourth_requests
                .iter()
                .all(|request| request.method != "GET" || request.key != format!("data/copies/{first}/{MANIFEST}"))
        );
        assert_eq!(store_gets.load(std::sync::atomic::Ordering::SeqCst), 4);
        let mut tampered = manifest.clone();
        tampered.files[0].home_copy = Some("2026-11-17T00-00-00.000Z".into());
        client
            .put_object()
            .bucket("data")
            .key(format!("copies/{third}/{MANIFEST}"))
            .body(ByteStream::from(serde_json::to_vec(&tampered).unwrap()))
            .send()
            .await
            .unwrap();
        let refused = scratch("tampered-reference");
        assert!(
            restore(
                &s3_source(&client),
                Some(&third),
                &refused,
                Some(state.copies.key().unwrap()),
                &crate::installation::Installation::for_test()
            )
            .await
            .is_err()
        );
        assert_eq!(installed_entries(&refused), 0);
        client
            .put_object()
            .bucket("data")
            .key(format!("copies/{third}/{MANIFEST}"))
            .body(ByteStream::from(bytes))
            .send()
            .await
            .unwrap();
        let missing_file = manifest
            .files
            .iter()
            .find(|file| file.home_copy.as_deref() == Some(first.as_str()) && !file.path.ends_with(".sqlite"))
            .unwrap();
        client
            .delete_object()
            .bucket("data")
            .key(format!("copies/{}/{}", first, missing_file.path))
            .send()
            .await
            .unwrap();
        let refused_missing = scratch("missing-reference");
        assert!(
            restore(
                &s3_source(&client),
                Some(&third),
                &refused_missing,
                Some(state.copies.key().unwrap()),
                &crate::installation::Installation::for_test()
            )
            .await
            .is_err()
        );
        assert_eq!(installed_entries(&refused_missing), 0);
        for path in [source, restored, refused, refused_missing] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn s3_pruning_keeps_referenced_home_objects_and_removes_expired_objects() {
        let client = fake_s3_client().await;
        let now = now_ms();
        let home = copy_id(now - 40 * DAY_MS);
        let expired = copy_id(now - 41 * DAY_MS);
        let unfinished = copy_id(now - 3_600_000);
        let retained = copy_id(now);
        let path = "apps/app/data/files/one.blob";
        let content = b"retained bytes";
        let file = ManifestFile {
            path: path.into(),
            size: content.len() as u64,
            sha256: hex::encode(Sha256::digest(content)),
            home_copy: Some(home.clone()),
        };
        for (key, bytes) in [
            (format!("copies/{home}/{path}"), content.to_vec()),
            (format!("copies/{home}/unused.bin"), b"unused".to_vec()),
            (format!("copies/{expired}/old.bin"), b"old".to_vec()),
            (format!("copies/{unfinished}/apps/app/app/{MANIFEST}"), b"{}".to_vec()),
        ] {
            client.put_object().bucket("data").key(key).body(ByteStream::from(bytes)).send().await.unwrap();
        }
        let old = Manifest {
            version: 1,
            copy_id: expired.clone(),
            created_at: now - 41 * DAY_MS,
            files: vec![ManifestFile {
                path: "old.bin".into(),
                size: 3,
                sha256: hex::encode(Sha256::digest(b"old")),
                home_copy: None,
            }],
            encryption: None,
            mac: None,
        };
        let keep = Manifest {
            version: 2,
            copy_id: retained.clone(),
            created_at: now,
            files: vec![file],
            encryption: None,
            mac: None,
        };
        put_manifest(&client, &expired, &old).await;
        put_manifest(&client, &retained, &keep).await;
        for hour in 0..25 {
            let id = copy_id(now - 40 * DAY_MS + hour * 3_600_000);
            if id != expired && id != retained {
                put_manifest(
                    &client,
                    &id,
                    &Manifest {
                        version: 1,
                        copy_id: id.clone(),
                        created_at: now,
                        files: Vec::new(),
                        encryption: None,
                        mac: None,
                    },
                )
                .await;
            }
        }
        assert!(prune_s3(&client, "data", "copies/", &retained, now).await.unwrap() >= 1);
        let keys = list_s3_keys(&client, "data", "copies/").await.unwrap();
        assert!(keys.contains(&format!("copies/{home}/{path}")));
        assert!(!keys.contains(&format!("copies/{home}/unused.bin")));
        assert!(!keys.contains(&format!("copies/{expired}/{MANIFEST}")));
        assert!(!keys.contains(&format!("copies/{expired}/old.bin")));
        assert!(keys.contains(&format!("copies/{retained}/{MANIFEST}")));
    }

    async fn send_and_prune_s3(
        client: &S3Client,
        key: &CopyKey,
        staging: &Path,
        file: &ManifestFile,
        id: String,
        at: u64,
    ) -> Result<()> {
        let manifest = Manifest {
            version: 2,
            copy_id: id.clone(),
            created_at: at,
            files: vec![file.clone()],
            encryption: None,
            mac: None,
        };
        let mut cache = ManifestCache::new();
        send_to_s3(
            S3CopyTarget { client, bucket: "data", prefix: "copies/", key: Some(key) },
            staging,
            &manifest,
            &id,
            &mut cache,
            &HashMap::new(),
            &Installation::for_test(),
        )
        .await?;
        prune_s3_cached(client, "data", "copies/", &id, at, &mut cache).await?;
        Ok(())
    }

    #[tokio::test]
    async fn s3_long_retention_restores_after_home_manifest_expiry() {
        let (client, metrics) = fake_s3_client_with_metrics().await;
        let key = CopyKey::derive(TEST_SECRET);
        let start = now_ms() - 100 * DAY_MS;
        let deployment = uuid::Uuid::new_v4();
        let path = format!("apps/{deployment}/app/index.html");
        let staging = scratch("long-retention-staging");
        std::fs::create_dir_all(staging.join(Path::new(&path).parent().unwrap())).unwrap();
        let bytes = b"<main>same snapshot</main>";
        std::fs::write(staging.join(&path), bytes).unwrap();
        let template = ManifestFile {
            path: path.clone(),
            size: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(bytes)),
            home_copy: None,
        };
        let home = copy_id(start);
        send_and_prune_s3(&client, &key, &staging, &template, home.clone(), start).await.unwrap();
        let home_bytes = read_s3_bytes(&client, "data", &format!("copies/{home}/{MANIFEST}")).await.unwrap();
        let mut legacy: Manifest = serde_json::from_slice(&home_bytes).unwrap();
        legacy.version = 1;
        for file in &mut legacy.files {
            file.home_copy = None;
        }
        let legacy = sealed_manifest(&legacy, &key);
        client
            .put_object()
            .bucket("data")
            .key(format!("copies/{home}/{MANIFEST}"))
            .body(ByteStream::from(serde_json::to_vec(&legacy).unwrap()))
            .send()
            .await
            .unwrap();
        client
            .put_object()
            .bucket("data")
            .key(format!("copies/{home}/orphan.bin"))
            .body(ByteStream::from_static(b"orphan"))
            .send()
            .await
            .unwrap();
        let mut last = String::new();
        for hour in 1..26 {
            let at = start + hour * 3_600_000;
            last = copy_id(at);
            send_and_prune_s3(&client, &key, &staging, &template, last.clone(), at).await.unwrap();
        }
        for day in 1..=35 {
            let at = start + 26 * 3_600_000 + day * DAY_MS;
            last = copy_id(at);
            send_and_prune_s3(&client, &key, &staging, &template, last.clone(), at).await.unwrap();
        }
        let keys = list_s3_keys(&client, "data", "copies/").await.unwrap();
        assert!(!keys.contains(&format!("copies/{home}/{MANIFEST}")));
        assert!(keys.contains(&format!("copies/{home}/{path}")));
        assert!(!keys.contains(&format!("copies/{home}/orphan.bin")));
        let source = s3_source(&client);
        let retained = source.complete_copies().await.unwrap();
        let oldest = retained.first().unwrap().clone();
        for id in [&oldest, &last] {
            let destination = scratch("long-retention-restore");
            restore(&source, Some(id), &destination, Some(&key), &crate::installation::Installation::for_test())
                .await
                .unwrap();
            assert_eq!(std::fs::read(destination.join(&path)).unwrap(), bytes);
            let _ = std::fs::remove_dir_all(destination);
        }
        let at = start + 26 * 3_600_000 + 36 * DAY_MS;
        let unchanged = copy_id(at);
        let stable_manifest = Manifest {
            version: 2,
            copy_id: unchanged.clone(),
            created_at: at,
            files: vec![template],
            encryption: None,
            mac: None,
        };
        let before_stable = metrics.snapshot();
        let mut cache = ManifestCache::new();
        send_to_s3(
            S3CopyTarget { client: &client, bucket: "data", prefix: "copies/", key: Some(&key) },
            &staging,
            &stable_manifest,
            &unchanged,
            &mut cache,
            &HashMap::new(),
            &Installation::for_test(),
        )
        .await
        .unwrap();
        prune_s3_cached(&client, "data", "copies/", &unchanged, at, &mut cache).await.unwrap();
        let (stable_s3, stable_requests) = s3_metrics_delta(&before_stable, &metrics.snapshot());
        assert_eq!(
            list_s3_keys(&client, "data", &format!("copies/{unchanged}/")).await.unwrap(),
            vec![format!("copies/{unchanged}/{MANIFEST}")]
        );
        assert_eq!(stable_s3.get("PUT").map(|counts| counts.0), Some(1));
        assert!(stable_requests.iter().all(|request| request.key != format!("data/copies/{home}/{MANIFEST}")));
        assert!(
            stable_requests
                .iter()
                .any(|request| request.method == "GET" && request.key == format!("data/copies/{home}/{path}"))
        );
        assert!(last > oldest);
        let _ = std::fs::remove_dir_all(staging);
    }

    const TEST_SECRET: &str = "a copy secret that is long enough for tests";

    fn s3_source(client: &S3Client) -> Source {
        Source::S3 { client: client.clone(), bucket: "data".into(), prefix: "copies/".into() }
    }

    fn s3_target() -> Target {
        Target::S3 { prefix: "copies/".into() }
    }

    async fn upload_plain(client: &S3Client, copy: &Path, id: &str) {
        let mut paths = list_files(copy).unwrap().into_iter().map(|file| file.path).collect::<Vec<_>>();
        paths.push(MANIFEST.into());
        for path in paths {
            let body = ByteStream::from(std::fs::read(copy.join(&path)).unwrap());
            client.put_object().bucket("data").key(format!("copies/{id}/{path}")).body(body).send().await.unwrap();
        }
    }

    async fn send_genuine(client: &S3Client, copy: &Path, id: &str, key: Option<&CopyKey>) {
        let manifest: Manifest = serde_json::from_slice(&std::fs::read(copy.join(MANIFEST)).unwrap()).unwrap();
        let mut cache = ManifestCache::new();
        send_to_s3(
            S3CopyTarget { client, bucket: "data", prefix: "copies/", key: key.map(CopyKey::files) },
            copy,
            &manifest,
            id,
            &mut cache,
            &HashMap::new(),
            &Installation::for_test(),
        )
        .await
        .unwrap();
        recovery::start(&s3_target(), Some(client), "data").await.unwrap();
    }

    async fn plain_copy(label: &str) -> (PathBuf, PathBuf, String, Deployment) {
        let (source, copies) = (scratch(&format!("{label}-source")), scratch(&format!("{label}-copies")));
        let (deployment, _) = seed(&source);
        let id = run_copy(&state(&source), &[Target::Directory(copies.clone())]).await.unwrap();
        (source, copies, id, deployment)
    }

    #[tokio::test]
    async fn a_planted_plain_copy_is_refused_when_a_secret_is_set() {
        let (source, copies, id, _) = plain_copy("planted").await;
        let client = fake_s3_client().await;
        upload_plain(&client, &copies.join(&id), &id).await;
        recovery::start(&s3_target(), Some(&client), "data").await.unwrap();
        let key = CopyKey::derive(TEST_SECRET);
        let restored = scratch("planted-restored");
        let refused =
            restore(&s3_source(&client), None, &restored, Some(&key), &crate::installation::Installation::for_test())
                .await
                .err()
                .expect("a plain copy is refused while a secret is set")
                .to_string();
        assert!(
            refused.contains("is not encrypted")
                && refused.contains("KONAE_COPY_SECRET")
                && refused.contains("Nothing was installed"),
            "{refused}"
        );
        assert_eq!(installed_entries(&restored), 0, "a refused restore installs nothing");
        for path in [source, copies, restored] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    const LATER_ID: &str = "2099-01-01T00-00-00.000Z";

    async fn put_manifest(client: &S3Client, id: &str, manifest: &Manifest) {
        client
            .put_object()
            .bucket("data")
            .key(format!("copies/{id}/{MANIFEST}"))
            .body(ByteStream::from(serde_json::to_vec_pretty(manifest).unwrap()))
            .send()
            .await
            .unwrap();
    }

    async fn restored_notes(
        source: &Source,
        copy: Option<&str>,
        label: &str,
        deployment: &Deployment,
        key: &CopyKey,
    ) -> (String, Result<String>) {
        let root = scratch(label);
        let outcome = restore(source, copy, &root, Some(key), &crate::installation::Installation::for_test()).await;
        let outcome = outcome.map(|summary| {
            assert_eq!(
                count(
                    &crate::layout::folder(&root, &deployment.id).join("data/database.sqlite"),
                    "SELECT COUNT(*) FROM notes"
                ),
                1
            );
            summary.copy_id
        });
        let installed = installed_entries(&root);
        let _ = std::fs::remove_dir_all(&root);
        (installed.to_string(), outcome)
    }

    #[tokio::test]
    async fn a_planted_plain_copy_does_not_hide_the_genuine_copy_from_the_default_choice() {
        let (source, copies, id, deployment) = plain_copy("planted-later").await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        send_genuine(&client, &copies.join(&id), &id, Some(&key)).await;
        upload_plain(&client, &copies.join(&id), LATER_ID).await;
        let (_, outcome) = restored_notes(&s3_source(&client), None, "planted-later-restored", &deployment, &key).await;
        assert_eq!(outcome.expect("the genuine copy is installed"), id);
        for path in [source, copies] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn a_planted_sealed_looking_copy_with_a_wrong_or_missing_mac_is_skipped() {
        let (source, copies, id, deployment) = plain_copy("planted-mac").await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        send_genuine(&client, &copies.join(&id), &id, Some(&key)).await;
        let genuine: Manifest =
            serde_json::from_slice(&read_s3_bytes(&client, "data", &format!("copies/{id}/{MANIFEST}")).await.unwrap())
                .unwrap();
        put_manifest(&client, "2099-01-01T00-00-00.000Z", &genuine).await;
        let mut unsigned = genuine.clone();
        unsigned.mac = None;
        put_manifest(&client, "2099-01-02T00-00-00.000Z", &unsigned).await;
        let mut forged = genuine.clone();
        forged.mac = Some("not hex".into());
        put_manifest(&client, "2099-01-03T00-00-00.000Z", &forged).await;
        let (_, outcome) = restored_notes(&s3_source(&client), None, "planted-mac-restored", &deployment, &key).await;
        assert_eq!(outcome.expect("the genuine copy is installed"), id);
        for path in [source, copies] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn with_only_planted_copies_restore_refuses_and_installs_nothing() {
        let (source, copies, id, deployment) = plain_copy("planted-only").await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        upload_plain(&client, &copies.join(&id), &id).await;
        upload_plain(&client, &copies.join(&id), LATER_ID).await;
        recovery::start(&s3_target(), Some(&client), "data").await.unwrap();
        let (installed, outcome) =
            restored_notes(&s3_source(&client), None, "planted-only-restored", &deployment, &key).await;
        let refused = outcome.err().expect("no copy can be authenticated").to_string();
        assert!(refused.contains("2 skipped") && refused.contains("Nothing was installed"), "{refused}");
        assert_eq!(installed, "0");
        for path in [source, copies] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn naming_a_planted_copy_is_refused_without_telling_the_operator_to_unset_the_secret() {
        let (source, copies, id, deployment) = plain_copy("planted-named").await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        send_genuine(&client, &copies.join(&id), &id, Some(&key)).await;
        upload_plain(&client, &copies.join(&id), LATER_ID).await;
        let (installed, outcome) =
            restored_notes(&s3_source(&client), Some(LATER_ID), "planted-named-restored", &deployment, &key).await;
        let refused = outcome.err().expect("a planted copy is refused when named").to_string();
        assert!(
            refused.contains("is not encrypted")
                && refused.contains("KONAE_COPY_SECRET")
                && refused.contains("--copy")
                && refused.contains("Nothing was installed"),
            "{refused}"
        );
        assert!(!refused.to_lowercase().contains("unset"), "{refused}");
        assert_eq!(installed, "0");
        for path in [source, copies] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    async fn second_copy(source: &Path, copies: &Path) -> String {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        run_copy(&state(source), &[Target::Directory(copies.to_owned())]).await.unwrap()
    }

    #[tokio::test]
    async fn the_default_choice_needs_a_mac() {
        let (source, copies, id, deployment) = plain_copy("override-default").await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        send_genuine(&client, &copies.join(&id), &id, Some(&key)).await;
        let mut planted: Manifest =
            serde_json::from_slice(&read_s3_bytes(&client, "data", &format!("copies/{id}/{MANIFEST}")).await.unwrap())
                .unwrap();
        planted.mac = None;
        put_manifest(&client, LATER_ID, &planted).await;
        let root = scratch("override-default-restored");
        let summary =
            restore(&s3_source(&client), None, &root, Some(&key), &crate::installation::Installation::for_test())
                .await
                .expect("the verified copy is chosen");
        assert_eq!(summary.copy_id, id);
        assert_eq!(
            count(
                &crate::layout::folder(&root, &deployment.id).join("data/database.sqlite"),
                "SELECT COUNT(*) FROM notes"
            ),
            1
        );
        for path in [source, copies, root] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn a_genuine_folder_whose_manifest_was_replaced_by_an_unsigned_subset_is_skipped() {
        let (source, copies, older, deployment) = plain_copy("override-subset").await;
        let newer = second_copy(&source, &copies).await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        send_genuine(&client, &copies.join(&older), &older, Some(&key)).await;
        send_genuine(&client, &copies.join(&newer), &newer, Some(&key)).await;
        let mut subset: Manifest = serde_json::from_slice(
            &read_s3_bytes(&client, "data", &format!("copies/{newer}/{MANIFEST}")).await.unwrap(),
        )
        .unwrap();
        subset.mac = None;
        let artifact = format!("apps/{}/dist/index.html", deployment.id);
        subset.files.retain(|file| file.path != artifact);
        put_manifest(&client, &newer, &subset).await;
        let root = scratch("override-subset-restored");
        let summary =
            restore(&s3_source(&client), None, &root, Some(&key), &crate::installation::Installation::for_test())
                .await
                .expect("the older verified copy is installed");
        assert_eq!(summary.copy_id, older);
        assert!(
            crate::layout::folder(&root, &deployment.id).join("dist/index.html").is_file(),
            "the whole copy is installed"
        );
        for path in [source, copies, root] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn each_copy_the_default_choice_passes_over_is_reported_with_its_reason() {
        let (source, copies, older, _) = plain_copy("skip-lines").await;
        let newer = second_copy(&source, &copies).await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        send_genuine(&client, &copies.join(&older), &older, Some(&key)).await;
        send_genuine(&client, &copies.join(&newer), &newer, Some(&key)).await;
        let mut subset: Manifest = serde_json::from_slice(
            &read_s3_bytes(&client, "data", &format!("copies/{newer}/{MANIFEST}")).await.unwrap(),
        )
        .unwrap();
        subset.mac = None;
        put_manifest(&client, &newer, &subset).await;
        upload_plain(&client, &copies.join(&older), LATER_ID).await;
        let mut lines = Vec::new();
        let chosen = newest_authentic_copy(&s3_source(&client), &key, &mut |line| lines.push(line)).await.unwrap();
        assert_eq!(chosen, older);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with(&format!("Skipped copy {LATER_ID}: ")) && lines[0].contains("is not encrypted"),
            "{lines:?}"
        );
        assert!(
            lines[1].starts_with(&format!("Skipped copy {newer}: ")) && lines[1].contains("no manifest MAC"),
            "{lines:?}"
        );
        assert!(lines.iter().all(|line| !line.contains("restore it anyway")), "{lines:?}");
        for path in [source, copies] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    async fn s3_that_refuses_the_newest_manifest(
        newest: &str,
        older: &str,
    ) -> (S3Client, Arc<std::sync::atomic::AtomicUsize>) {
        use axum::{Router, extract::Path as UrlPath, http::StatusCode, response::IntoResponse, routing::get};
        let listing = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult><Name>data</Name><Prefix>copies/</Prefix><KeyCount>2</KeyCount><IsTruncated>false</IsTruncated>\
             <Contents><Key>copies/{older}/{MANIFEST}</Key><Size>1</Size></Contents><Contents><Key>copies/{newest}/{MANIFEST}</Key><Size>1</Size></Contents></ListBucketResult>"
        );
        let list = move || {
            let body = listing.clone();
            async move { ([("content-type", "application/xml")], body) }
        };
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = asked.clone();
        let older = older.to_owned();
        let app = Router::new().route("/{bucket}", get(list.clone())).route("/{bucket}/", get(list)).route(
            "/{bucket}/{*key}",
            get(move |UrlPath((_, key)): UrlPath<(String, String)>| async move {
                if key.contains(&older) {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                (StatusCode::FORBIDDEN, "<Error><Code>AccessDenied</Code><Message>denied</Message></Error>")
                    .into_response()
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let credentials = aws_credential_types::Credentials::new("konae", "konae-secret", None, None, "copies-test");
        let config = aws_sdk_s3::config::Builder::new()
            .behavior_version(aws_sdk_s3::config::BehaviorVersion::latest())
            .region(aws_sdk_s3::config::Region::new("us-east-1"))
            .credentials_provider(credentials)
            .endpoint_url(format!("http://{address}"))
            .force_path_style(true)
            .build();
        (S3Client::from_conf(config), asked)
    }

    #[tokio::test]
    async fn a_read_error_on_the_newest_copy_stops_the_restore_instead_of_rolling_back() {
        let (client, older_asked) = s3_that_refuses_the_newest_manifest(LATER_ID, "2020-01-01T00-00-00.000Z").await;
        let root = scratch("read-error-restored");
        let key = CopyKey::derive(TEST_SECRET);
        let refused =
            restore(&s3_source(&client), None, &root, Some(&key), &crate::installation::Installation::for_test())
                .await
                .err()
                .expect("a read error is not a verdict")
                .to_string();
        assert!(refused.contains(LATER_ID) && refused.contains("Nothing was installed"), "{refused}");
        assert_eq!(
            older_asked.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the restore did not roll back to the older copy"
        );
        assert_eq!(installed_entries(&root), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_manifest_over_four_mebibytes_is_refused() {
        let (source, copies, id, deployment) = plain_copy("big-manifest").await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        send_genuine(&client, &copies.join(&id), &id, Some(&key)).await;
        let mut manifest: Manifest =
            serde_json::from_slice(&read_s3_bytes(&client, "data", &format!("copies/{id}/{MANIFEST}")).await.unwrap())
                .unwrap();
        manifest.files.push(ManifestFile {
            path: "x".repeat(5 * 1024 * 1024),
            size: 0,
            sha256: String::new(),
            home_copy: None,
        });
        put_manifest(&client, LATER_ID, &manifest).await;
        let (installed, outcome) =
            restored_notes(&s3_source(&client), Some(LATER_ID), "big-manifest-restored", &deployment, &key).await;
        let refused = outcome.err().expect("an oversized manifest is refused").to_string();
        assert!(refused.contains("4 MiB") && refused.contains("Nothing was installed"), "{refused}");
        assert_eq!(installed, "0");
        for path in [source, copies] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn the_default_choice_gives_up_after_fifty_skipped_copies() {
        let (source, copies, id, deployment) = plain_copy("fifty").await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        send_genuine(&client, &copies.join(&id), &id, Some(&key)).await;
        let manifest: Manifest =
            serde_json::from_slice(&std::fs::read(copies.join(&id).join(MANIFEST)).unwrap()).unwrap();
        for second in 0..51 {
            put_manifest(&client, &format!("2099-01-01T00-00-{second:02}.000Z"), &manifest).await;
        }
        let (installed, outcome) = restored_notes(&s3_source(&client), None, "fifty-restored", &deployment, &key).await;
        let refused = outcome.err().expect("the genuine copy is out of reach").to_string();
        assert!(refused.contains("50 skipped") && refused.contains("Nothing was installed"), "{refused}");
        assert_eq!(installed, "0");
        for path in [source, copies] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[test]
    fn a_restore_signs_out_sessions_in_tables_spelled_in_capitals() {
        let root = scratch("signout-case");
        let identity = crate::layout::apps(&root).join("one").join("data").join("identity.sqlite");
        std::fs::create_dir_all(identity.parent().unwrap()).unwrap();
        let db = Connection::open(&identity).unwrap();
        db.execute_batch(
            "CREATE TABLE app_users(id TEXT PRIMARY KEY);
             CREATE TABLE APP_SESSIONS(token_hash TEXT); INSERT INTO app_sessions VALUES('session');
             CREATE TABLE Account_Challenges(token_hash TEXT); INSERT INTO account_challenges VALUES('link');",
        )
        .unwrap();
        drop(db);
        let removed = invalidate_sessions(&root, &crate::installation::Installation::for_test()).unwrap();
        let db = Connection::open(&identity).unwrap();
        let left: i64 = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM app_sessions) + (SELECT COUNT(*) FROM account_challenges)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0, "sessions or links survived the restore");
        assert_eq!(removed, 2);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_sealed_copy_with_an_entry_removed_from_its_manifest_is_refused() {
        let (source, copies, id, deployment) = plain_copy("trimmed").await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        send_genuine(&client, &copies.join(&id), &id, Some(&key)).await;
        let sealed_manifest_bytes = read_s3_bytes(&client, "data", &format!("copies/{id}/{MANIFEST}")).await.unwrap();
        let mut manifest: Manifest = serde_json::from_slice(&sealed_manifest_bytes).unwrap();
        let artifact = format!("apps/{}/dist/index.html", deployment.id);
        let before = manifest.files.len();
        manifest.files.retain(|file| file.path != artifact);
        assert_eq!(manifest.files.len() + 1, before, "the artifact was listed");
        client
            .put_object()
            .bucket("data")
            .key(format!("copies/{id}/{MANIFEST}"))
            .body(ByteStream::from(serde_json::to_vec_pretty(&manifest).unwrap()))
            .send()
            .await
            .unwrap();
        let restored = scratch("trimmed-restored");
        let refused =
            restore(&s3_source(&client), None, &restored, Some(&key), &crate::installation::Installation::for_test())
                .await
                .err()
                .expect("an altered manifest is refused")
                .to_string();
        assert!(refused.contains("Nothing was installed"), "{refused}");
        assert_eq!(installed_entries(&restored), 0);
        for path in [source, copies, restored] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn a_forged_revocation_entry_does_not_suspend_an_account_when_a_secret_is_set() {
        let (source, copies, id, deployment) = plain_copy("forged").await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        send_genuine(&client, &copies.join(&id), &id, Some(&key)).await;
        let identity = crate::layout::identity(&source, &deployment.id);
        let user: String =
            Connection::open(&identity).unwrap().query_row("SELECT id FROM app_users", [], |r| r.get(0)).unwrap();
        let forged = recovery::Entry::new("app-user", Some(&deployment.id), &user, "suspended");
        let name = format!("copies/{}/0000000000001-forged.json", recovery::LEDGER_DIR);
        client
            .put_object()
            .bucket("data")
            .key(name)
            .body(ByteStream::from(serde_json::to_vec(&forged).unwrap()))
            .send()
            .await
            .unwrap();
        let restored = scratch("forged-restored");
        let summary =
            restore(&s3_source(&client), None, &restored, Some(&key), &crate::installation::Installation::for_test())
                .await
                .unwrap();
        assert!(
            summary.reconciled.is_err(),
            "an entry without a valid MAC makes the record unreadable: {:?}",
            summary.reconciled
        );
        assert!(recovery::hold(&restored).is_some(), "the installation holds");
        let state: String = Connection::open(crate::layout::identity(&restored, &deployment.id))
            .unwrap()
            .query_row("SELECT state FROM app_users", [], |r| r.get(0))
            .unwrap();
        assert_ne!(state, "suspended", "the forged entry changed nothing");
        for path in [source, copies, restored] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn copies_made_with_a_secret_and_without_one_restore_as_before() {
        let (source, copies, id, deployment) = plain_copy("pairs").await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        let stores = crate::installation::Installation::for_test();
        let verify = |root: &Path| {
            assert_eq!(
                count(
                    &crate::layout::folder(root, &deployment.id).join("data/database.sqlite"),
                    "SELECT COUNT(*) FROM notes"
                ),
                1
            )
        };

        send_genuine(&client, &copies.join(&id), &id, Some(&key)).await;
        let sealed_root = scratch("pairs-sealed");
        restore(&s3_source(&client), None, &sealed_root, Some(&key), &stores).await.unwrap();
        verify(&sealed_root);

        let other = fake_s3_client().await;
        send_genuine(&other, &copies.join(&id), &id, None).await;
        let open_root = scratch("pairs-open");
        restore(&s3_source(&other), None, &open_root, None, &stores).await.unwrap();
        verify(&open_root);

        let directory_root = scratch("pairs-directory");
        restore(&Source::Directory(copies.clone()), None, &directory_root, Some(&key), &stores).await.unwrap();
        verify(&directory_root);
        for path in [source, copies, sealed_root, open_root, directory_root] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn the_writers_mac_is_the_one_the_reader_recomputes_after_a_round_trip_through_json() {
        let (source, copies, id, _) = plain_copy("roundtrip").await;
        let key = CopyKey::derive(TEST_SECRET);
        let manifest: Manifest =
            serde_json::from_slice(&std::fs::read(copies.join(&id).join(MANIFEST)).unwrap()).unwrap();
        let sealed = sealed_manifest(&manifest, &key);
        let mac = sealed.mac.clone().expect("a sealed manifest carries a MAC");
        for bytes in [serde_json::to_vec(&sealed).unwrap(), serde_json::to_vec_pretty(&sealed).unwrap()] {
            let read: Manifest = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(read.mac.as_deref(), Some(mac.as_str()));
            assert!(key.verify_manifest(&id, &read, &mac));
            assert!(!key.verify_manifest("2020-01-01T00-00-00.000Z", &read, &mac), "the MAC is bound to the copy ID");
        }
        let mut shorter = sealed.clone();
        shorter.files.pop();
        assert!(!key.verify_manifest(&id, &shorter, &mac), "a dropped entry changes the MAC");
        assert!(!CopyKey::derive("another secret that is long enough for tests").verify_manifest(&id, &sealed, &mac));
        assert!(!key.verify_manifest(&id, &sealed, "not hex"));
        assert_ne!(mac, key.fingerprint());
        for path in [source, copies] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn a_sealed_copy_without_a_mac_does_not_restore() {
        let (source, copies, id, deployment) = plain_copy("unsigned").await;
        let client = fake_s3_client().await;
        let key = CopyKey::derive(TEST_SECRET);
        send_genuine(&client, &copies.join(&id), &id, Some(&key)).await;
        let bytes = read_s3_bytes(&client, "data", &format!("copies/{id}/{MANIFEST}")).await.unwrap();
        let mut manifest: Manifest = serde_json::from_slice(&bytes).unwrap();
        manifest.mac = None;
        client
            .put_object()
            .bucket("data")
            .key(format!("copies/{id}/{MANIFEST}"))
            .body(ByteStream::from(serde_json::to_vec_pretty(&manifest).unwrap()))
            .send()
            .await
            .unwrap();
        let stores = crate::installation::Installation::for_test();
        let refused_root = scratch("unsigned-refused");
        let refused = restore(&s3_source(&client), None, &refused_root, Some(&key), &stores)
            .await
            .err()
            .expect("no MAC, no restore")
            .to_string();
        assert!(
            refused.contains("no manifest MAC")
                && refused.contains("was altered")
                && refused.contains("Nothing was installed"),
            "{refused}"
        );
        assert_eq!(installed_entries(&refused_root), 0);
        assert!(!crate::layout::folder(&refused_root, &deployment.id).exists());
        for path in [source, copies, refused_root] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn a_signed_revocation_entry_applies_and_an_unsigned_one_holds_the_installation() {
        let (source, copies, id, deployment) = plain_copy("signed").await;
        let key = CopyKey::derive(TEST_SECRET);
        let stores = crate::installation::Installation::for_test();
        let identity = crate::layout::identity(&source, &deployment.id);
        let user: String =
            Connection::open(&identity).unwrap().query_row("SELECT id FROM app_users", [], |r| r.get(0)).unwrap();
        let suspended = |root: &Path| -> String {
            Connection::open(crate::layout::identity(root, &deployment.id))
                .unwrap()
                .query_row("SELECT state FROM app_users", [], |r| r.get(0))
                .unwrap()
        };

        let client = fake_s3_client().await;
        send_genuine(&client, &copies.join(&id), &id, Some(&key)).await;
        let entry = recovery::Entry::new("app-user", Some(&deployment.id), &user, "suspended");
        recovery::write(&[s3_target()], Some(&client), "data", &entry, Some(&key)).await.unwrap();
        let applied = scratch("signed-applied");
        let summary = restore(&s3_source(&client), None, &applied, Some(&key), &stores).await.unwrap();
        assert!(summary.reconciled.as_ref().is_ok_and(|changed| *changed >= 1), "{:?}", summary.reconciled);
        assert_eq!(suspended(&applied), "suspended");

        let other = fake_s3_client().await;
        send_genuine(&other, &copies.join(&id), &id, Some(&key)).await;
        let wrong = CopyKey::derive("another secret that is long enough for tests");
        recovery::write(&[s3_target()], Some(&other), "data", &entry, Some(&wrong)).await.unwrap();
        let wrong_root = scratch("signed-wrong");
        let summary = restore(&s3_source(&other), None, &wrong_root, Some(&key), &stores).await.unwrap();
        assert!(
            summary.reconciled.as_ref().is_err_and(|reason| reason.contains("does not verify")),
            "{:?}",
            summary.reconciled
        );
        assert_ne!(suspended(&wrong_root), "suspended");

        let unsigned = fake_s3_client().await;
        send_genuine(&unsigned, &copies.join(&id), &id, Some(&key)).await;
        recovery::write(&[s3_target()], Some(&unsigned), "data", &entry, None).await.unwrap();
        let held = scratch("signed-held");
        let summary = restore(&s3_source(&unsigned), None, &held, Some(&key), &stores).await.unwrap();
        assert!(
            summary.reconciled.as_ref().is_err_and(|reason| reason.contains("carries no MAC")),
            "{:?}",
            summary.reconciled
        );
        assert_ne!(suspended(&held), "suspended");

        let moved = fake_s3_client().await;
        send_genuine(&moved, &copies.join(&id), &id, Some(&key)).await;
        recovery::write(&[s3_target()], Some(&moved), "data", &entry, Some(&key)).await.unwrap();
        let original = format!("copies/{}/{}", recovery::LEDGER_DIR, entry.file_name_for_test());
        let bytes = read_s3_bytes(&moved, "data", &original).await.unwrap();
        moved.delete_object().bucket("data").key(&original).send().await.unwrap();
        moved
            .put_object()
            .bucket("data")
            .key(format!("copies/{}/0000000000001-moved.json", recovery::LEDGER_DIR))
            .body(ByteStream::from(bytes))
            .send()
            .await
            .unwrap();
        let moved_root = scratch("signed-moved");
        let summary = restore(&s3_source(&moved), None, &moved_root, Some(&key), &stores).await.unwrap();
        assert!(summary.reconciled.is_err());
        for path in [source, copies, applied, wrong_root, held, moved_root] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn a_restore_keeps_api_keys_live_and_an_import_revokes_them() {
        let (source, copies, restored) = (scratch("keys-source"), scratch("keys-target"), scratch("keys-restored"));
        let (deployment, _) = seed(&source);
        let folder = crate::layout::folder(&source, &deployment.id);
        Connection::open(folder.join("data/identity.sqlite"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS api_keys(
                   id TEXT PRIMARY KEY, token_hash TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
                   actions TEXT NOT NULL, files TEXT NOT NULL, created_at INTEGER NOT NULL, revoked_at INTEGER);
                 INSERT INTO api_keys VALUES ('key-live', 'hash-live', 'Orders', '[\"orders.receive\"]', '[]', 1, NULL);
                 INSERT INTO api_keys VALUES ('key-revoked', 'hash-revoked', 'Old', '[]', '[]', 1, 2);",
            )
            .unwrap();
        crate::usage::count(&source, &deployment.id, crate::usage::Operation::Login);
        crate::usage::flush();
        let id = run_copy(&state(&source), &[Target::Directory(copies.clone())]).await.unwrap();
        assert!(crate::layout::usage(&copies.join(&id), &deployment.id).is_file());
        restore(
            &Source::Directory(copies.clone()),
            None,
            &restored,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .unwrap();

        let restored_folder = crate::layout::folder(&restored, &deployment.id);
        let identity = restored_folder.join("data/identity.sqlite");
        assert_eq!(
            count(&identity, "SELECT COUNT(*) FROM api_keys WHERE revoked_at IS NULL"),
            1,
            "the live key stays live"
        );
        assert_eq!(count(&identity, "SELECT COUNT(*) FROM api_keys WHERE id='key-revoked' AND revoked_at=2"), 1);
        assert_eq!(
            count(
                &restored_folder.join("data").join(crate::usage::USAGE_DATABASE),
                "SELECT SUM(count) FROM usage_daily WHERE kind='login'"
            ),
            1
        );

        let small = restored.join("small-import.sqlite");
        std::fs::copy(&identity, &small).unwrap();
        crate::http::revoke_imported_keys(&Connection::open(&small).unwrap()).unwrap();
        assert_eq!(
            count(&small, "SELECT COUNT(*) FROM api_keys WHERE revoked_at IS NULL"),
            0,
            "project_export import revokes every key"
        );
        let package = restored.join("package-import.sqlite");
        std::fs::copy(&identity, &package).unwrap();
        crate::package::revoke_access(&package).unwrap();
        assert_eq!(
            count(&package, "SELECT COUNT(*) FROM api_keys WHERE revoked_at IS NULL"),
            0,
            "a package import holds no live key"
        );
        assert_eq!(
            count(&package, "SELECT COUNT(*) FROM api_keys WHERE id='key-live' AND revoked_reason='import'"),
            1,
            "the live key arrives revoked at import"
        );
        assert_eq!(
            count(
                &package,
                "SELECT COUNT(*) FROM api_keys WHERE id='key-revoked' AND revoked_at=2 AND revoked_reason IS NULL"
            ),
            1
        );
        for path in [source, copies, restored] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn a_copy_carries_the_mail_queue_and_a_restore_sends_none_of_its_pending_jobs() {
        let (source, copies, restored) = (scratch("mail-source"), scratch("mail-target"), scratch("mail-restored"));
        seed(&source);
        let mail = Connection::open(source.join(crate::mail::MAIL_DATABASE)).unwrap();
        crate::mail::install(&mail).unwrap();
        mail.execute_batch(
            "INSERT INTO jobs (id, purpose, recipient, scope, app_name, token_hash, link_nonce, link_sealed, link_expires_at,
               state, next_attempt_at, created_at, updated_at)
             VALUES ('pending-job', 'recovery', 'p@copy.test', 'installation', 'Konae', 'h', x'00', x'00', 9999999999, 'pending', 0, 0, 0),
                    ('sent-job', 'recovery', 'p@copy.test', 'installation', 'Konae', 'h', NULL, NULL, 9999999999, 'delivered', 0, 0, 0);",
).unwrap();
        drop(mail);
        let id = run_copy(&state(&source), &[Target::Directory(copies.clone())]).await.unwrap();
        assert!(copies.join(&id).join(crate::mail::MAIL_DATABASE).is_file());
        restore(
            &Source::Directory(copies.clone()),
            None,
            &restored,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .unwrap();
        let restored_mail = restored.join(crate::mail::MAIL_DATABASE);
        let states: Vec<(String, String, bool)> = Connection::open(&restored_mail)
            .unwrap()
            .prepare("SELECT id, state, link_sealed IS NULL FROM jobs ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            states,
            vec![("pending-job".into(), "failed".into(), true), ("sent-job".into(), "delivered".into(), true)]
        );
        for path in [source, copies, restored] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn restore_refuses_a_damaged_or_unfinished_copy_and_installs_nothing() {
        let (source, copies) = (scratch("damaged-source"), scratch("damaged-copies"));
        let (deployment, _) = seed(&source);
        let id = run_copy(&state(&source), &[Target::Directory(copies.clone())]).await.unwrap();

        let unfinished = copies.join(copy_id(parse_copy_id(&id).unwrap() + 1));
        copy_tree(&copies.join(&id), &unfinished).unwrap();
        std::fs::remove_file(unfinished.join(MANIFEST)).unwrap();
        let destination = scratch("damaged-restore");
        let latest = restore(
            &Source::Directory(copies.clone()),
            None,
            &destination,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .unwrap();
        assert_eq!(latest.copy_id, id, "a copy without a manifest is never picked");
        let named = unfinished.file_name().unwrap().to_str().unwrap();
        let empty = scratch("damaged-empty");
        let message = restore(
            &Source::Directory(copies.clone()),
            Some(named),
            &empty,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(message.contains("incomplete"), "{message}");

        let artifact = crate::layout::dist(&copies.join(&id), &deployment.id).join("index.html");
        std::fs::write(&artifact, "<main>tampered</main>").unwrap();
        let message = restore(
            &Source::Directory(copies.join(&id)),
            None,
            &empty,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(message.contains("does not match its checksum"), "{message}");
        assert_eq!(installed_entries(&empty), 0, "a refused restore leaves the directory empty");

        let manifest_path = copies.join(&id).join(MANIFEST);
        let mut manifest: Value = serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        manifest["files"][0]["path"] = json!("../outside.sqlite");
        std::fs::write(&manifest_path, manifest.to_string()).unwrap();
        let message = restore(
            &Source::Directory(copies.join(&id)),
            None,
            &empty,
            None,
            &crate::installation::Installation::for_test(),
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(message.contains("outside a data directory"), "{message}");
        for path in [source, copies, destination, empty] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn a_copy_waits_for_a_write_in_progress_and_includes_it() {
        let (source, copies) = (scratch("lock-source"), scratch("lock-copies"));
        let (deployment, _) = seed(&source);
        let state = state(&source);
        let held = state.copies.operations.read().await;
        let copying = tokio::spawn({
            let (state, copies) = (state.clone(), copies.clone());
            async move { run_copy(&state, &[Target::Directory(copies)]).await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!copying.is_finished(), "the copy waits for the admitted operation");
        let database = crate::layout::database(&source, &deployment.id);
        Connection::open(&database).unwrap().execute("INSERT INTO notes VALUES ('during')", []).unwrap();
        drop(held);
        let id = copying.await.unwrap().unwrap();
        let copied = crate::layout::database(&copies.join(id), &deployment.id);
        assert_eq!(count(&copied, "SELECT COUNT(*) FROM notes"), 2);
        for path in [source, copies] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[tokio::test]
    async fn a_failed_copy_shows_in_health_and_the_app_keeps_serving() {
        let source = scratch("failing-source");
        let (deployment, _) = seed(&source);
        let blocker = scratch("failing-target");
        std::fs::write(&blocker, "a file where the copy directory should be").unwrap();
        let config =
            CopyConfig { targets: vec![Target::Directory(blocker.clone())], interval: Duration::from_secs(3600) };
        let mut state = state(&source);
        state.copies = Arc::new(CopyStatus::new(Some(&config)));
        assert!(run_copy(&state, &config.targets).await.is_err());
        let health = state.copies.health();
        assert_eq!(health["intervalSeconds"], 3600);
        assert_eq!(health["targets"][0]["kind"], "directory");
        assert!(health["targets"][0]["lastSuccessAt"].is_null());
        assert!(health["alert"].as_str().unwrap().contains("directory target failed"), "{health}");
        assert_eq!(read_artifact(&state, &deployment, "index.html").await.unwrap(), b"<main>copied app</main>");

        std::fs::remove_file(&blocker).unwrap();
        run_copy(&state, &config.targets).await.unwrap();
        let health = state.copies.health();
        assert!(health["alert"].is_null(), "a later success clears the alert: {health}");
        assert!(health["targets"][0]["lastCopyId"].is_string());
        for path in [source, blocker] {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

#[cfg(test)]
mod pilot;
