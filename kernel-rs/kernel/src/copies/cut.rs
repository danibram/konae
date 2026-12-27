use super::history;
use crate::{
    app_recovery::{CopyReadFence, ProtectedConnection, Store, open_read_for_copy, open_read_for_response},
    file_store::Blob,
    layout, AppState,
};
use anyhow::{ensure, Context, Result};
use futures_util::{stream, StreamExt, TryStreamExt};
use konae_backup::{SqliteSnapshot, database_log::CopyObjects};
#[cfg(any(test, unix))]
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, Metadata},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_WRITER_PAUSE: Duration = Duration::from_secs(2);
const RELEASE_MARGIN: Duration = Duration::from_millis(150);
const PAUSE: Duration = MAX_WRITER_PAUSE.saturating_sub(RELEASE_MARGIN);

fn regular(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(meta.is_file(), "Expected a regular file at {}.", path.display());
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

struct Budget {
    deadline: Instant,
    bytes: u64,
    readers: usize,
}

impl Budget {
    fn check(&self) -> Result<()> {
        ensure!(Instant::now() < self.deadline, "The copy exceeded its staging pause.");
        Ok(())
    }

    fn reserve(&mut self, bytes: u64) -> Result<()> {
        self.check()?;
        reserve_bytes(&mut self.bytes, bytes)
    }

    fn reader(&mut self) -> Result<()> {
        self.readers = self.readers.checked_sub(1).context("The copy exceeded its reader limit.")?;
        Ok(())
    }

    fn file(&mut self, from: &Path, to: &Path) -> Result<u64> {
        let mut input = File::open(from)?;
        let mut output = File::create(to)?;
        let mut total = 0;
        let mut buf = [0; 64 * 1024];
        loop {
            self.check()?;
            let n = input.read(&mut buf)?;
            if n == 0 {
                return Ok(total);
            }
            self.reserve(n as u64)?;
            output.write_all(&buf[..n])?;
            total += n as u64;
        }
    }
}

struct Image {
    raw: PathBuf,
    target: PathBuf,
    wal: Option<SqliteSnapshot>,
}

struct Attachment {
    id: String,
    path: String,
    size: u64,
    expected: Option<String>,
    legacy: bool,
}

impl Attachment {
    async fn open(self, state: &AppState, app: &str) -> Result<PinnedAttachment> {
        let id = &self.id;
        let (blob, version) = state
            .files
.store.get_for_copy(app, id).await?.with_context(|| format!("Indexed file {id} is missing from the file store."))?;
        ensure!(
            blob.length == self.size,
            "File {id} has {} bytes in the store. The index requires {}.",
            blob.length,
            self.size);
        Ok(PinnedAttachment { file: self, blob, version })
    }

    fn checked(self, digest: String, version: Option<String>) -> CheckedFile {
        CheckedFile { path: self.path, size: self.size, digest, legacy: self.legacy, version }
    }
}

struct PinnedAttachment {
    file: Attachment,
    blob: Blob,
    version: Option<String>,
}

impl PinnedAttachment {
    async fn save(self, staging: &Path) -> Result<CheckedFile> {
        let Self { file, blob, version } = self;
        let (size, digest) = crate::file_store::save_blob(blob, &staging.join(&file.path)).await?;
        ensure!(size == file.size, "Read {size} bytes for {}. The index requires {}.", file.path, file.size);
        ensure!(
            file.expected.as_ref().is_none_or(|hash| hash == &digest),
            "File {} does not match its recorded SHA-256.",
            file.path);
        Ok(file.checked(digest, version))
    }
}

struct Cut {
    budget: Budget,
    images: Vec<Image>,
    fences: Vec<CopyReadFence>,
    pinned_blobs: Vec<PinnedAttachment>,
    checked_blobs: Vec<CheckedFile>,
    durable: Vec<crate::import::DurableBackup>,
}

impl Cut {
    fn database(&mut self, source: &Path, target: PathBuf) -> Result<()> {
        self.budget.check()?;
        let (pin, fence) = crate::app_recovery::pin_for_copy(source)
            .with_context(|| format!("Could not pin {}", source.display()))?;
        self.fences.extend(fence);
        self.budget.reserve(pin.bytes.saturating_mul(2))?;
        let raw = target.with_extension("copy-image");
        let wal = if pin.wal {
            self.budget.reader()?;
            Some(pin) } else { pin.stage_for_vacuum(&raw, || self.budget.check())?;
            None };
        self.images.push(Image { raw, target, wal });
        Ok(())
    }

    fn deployment(&mut self, source: &Path, target: &Path, app: &str) -> Result<()> {
        fs::create_dir_all(target)?;
        for entry in fs::read_dir(source)? {
            self.budget.check()?;
            let entry = entry?;
            let name = entry.file_name();
            let (from, to) = (entry.path(), target.join(&name));
            let kind = entry.file_type()?;
            match name.to_str() {
                Some(layout::SETTINGS_FILE) if kind.is_file() => {
                    self.budget.file(&from, &to)?;
                }
                Some("app" | "assets" | "dist" | "server") if kind.is_dir() => self.tree(&from, &to)?,
                Some("data") if kind.is_dir() => {
                    fs::create_dir_all(&to)?;
                    for name in layout::DEPLOYMENT_DATABASES {
                        let path = from.join(name);
                        if regular(&path)? {
                            self.database(&path, to.join(name))?;
                        }
                    }
                    let directory = from.join("files");
                    if directory.try_exists()? {
                        ensure!(directory.symlink_metadata()?.is_dir(), "Expected an app files directory.");
                    }
                    let index = directory.join("index.json");
                    if regular(&index)? {
                        fs::create_dir_all(to.join("files"))?;
                        self.budget.file(&index, &to.join("files/index.json"))?;
                    }
                }
                Some(".konae") => {
                    ensure!(kind.is_dir(), "The app's .konae path must be a directory.");
                    fs::create_dir_all(&to)?;
                    for name in [
                        "deployment.json",
                        "sources.json",
                        crate::installation::source_objects::DISK_RELEASE,
                        crate::maintenance::MARKER_FILE,
                        crate::domain::RECORD_FILE,
                        crate::path::RECORD_FILE,
                        crate::hostname::RECORD_FILE,
                    ] {
                        let path = from.join(name);
                        if regular(&path)? {
                            self.budget.file(&path, &to.join(name))?;
                        }
                    }
                    let history_dir = from.join("backups");
                    if history_dir.try_exists()? {
                        ensure!(
                            history_dir.symlink_metadata()?.is_dir(),
                            "The app's backups path must be a directory.");
                        let excluded = self
                            .durable
                            .iter()
                            .filter(|backup| backup.app == app)
.map(|backup| backup.record.id.clone()).collect::<std::collections::HashSet<_>>();
                        history::stage_records_excluding(
                            &history_dir,
                            &to.join("backups"),
                            &excluded,
                            |a, b| self.budget.file(a, b),
                        )?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn tree(&mut self, source: &Path, target: &Path) -> Result<()> {
        fs::create_dir_all(target)?;
        for entry in fs::read_dir(source)? {
            self.budget.check()?;
            let entry = entry?;
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') && name != ".konae" {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                self.tree(&entry.path(), &target.join(name))?;
            } else if kind.is_file() {
                self.budget.file(&entry.path(), &target.join(name))?;
            }
        }
        Ok(())
    }

    async fn attachments(
        &mut self,
        state: &AppState,
        staging: &Path,
        app: &str,
        prior: &HashMap<&str, &str>,
    ) -> Result<()> {
        let index = layout::files(staging, app).join("index.json");
        let index_bytes = match fs::read(index) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => b"[]".to_vec(),
            Err(error) => return Err(error.into()),
        };
        let references = crate::modules::blob_references_for_copy(&state.data_root, app, open_read_for_copy)?;
        if !references.is_empty() {
            fs::create_dir_all(layout::files(staging, app))?;
        }
        for file in attachments(app, &index_bytes, prior, references)? {
            self.budget.reserve(file.size)?;
            self.budget.reader()?;
            self.pinned_blobs.push(file.open(state, app).await?);
        }
        Ok(())
    }
}

fn attachments(
    app: &str,
    index: &[u8],
    prior: &HashMap<&str, &str>,
    references: Vec<crate::modules::BlobReference>,
) -> Result<Vec<Attachment>> {
    let entries: Vec<serde_json::Value> = serde_json::from_slice(index)?;
    let indexed = entries.iter().map(|entry| {
        let id = entry["id"].as_str().context("The file index has an invalid ID.")?;
        Ok::<_, anyhow::Error>((id.to_owned(), entry)) }).collect::<Result<HashMap<_, _>>>()?;
    references.into_iter().map(|reference| {
            let id = reference.id.as_str();
            ensure!(crate::files::valid_file_id(id), "Blob reference {id} has an invalid ID.");
            let entry = indexed.get(id).copied();
            let size = reference.size;
            let indexed_digest = entry.and_then(|entry| entry
.get("sha256")).map(|v| v.as_str().context("Invalid indexed SHA-256.")).transpose()?;
            let path = format!("apps/{app}/data/files/{id}.blob");
            Ok(Attachment {
                id: id.to_owned(),
                expected: indexed_digest
                    .or_else(|| prior.get(path.as_str()).copied())
                    .map(str::to_owned),
                path,
                size,
                legacy: indexed_digest.is_none(),
            })
        })
        .collect()
}

struct Index {
    _pinned_inode: File,
    metadata: Metadata,
    bytes: Vec<u8>,
}

struct AppInventory {
    index: Option<Index>,
    references: Vec<crate::modules::BlobReference>,
}

impl AppInventory {
    fn matches(&self, current: &Self) -> bool {
        let index_matches = match (&self.index, &current.index) {
            (Some(old), Some(new)) => old.matches(new),
            (None, None) => true,
            _ => false,
        };
        index_matches && self.references == current.references
    }
}

impl Index {
    fn open(path: &Path) -> Result<Option<Self>> {
        if !regular(path)? {
            return Ok(None);
        }
        let Some(mut file) = crate::optional_file(File::open(path))? else { return Ok(None); };
        let metadata = file.metadata()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Some(Self {
            _pinned_inode: file,
            metadata,
            bytes,
        }))
    }

    fn matches(&self, current: &Self) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if self.metadata.dev() != current.metadata.dev()
                || self.metadata.ino() != current.metadata.ino() { return false;
            }
        }
        self.metadata.modified().ok() == current.metadata.modified().ok()
            && self.bytes == current.bytes
    }
}

fn indexes(
    root: &Path,
    open: fn(&Path) -> Result<ProtectedConnection>,
    mut visit: impl FnMut(String, AppInventory) -> Result<()>,
) -> Result<()> {
    for entry in fs::read_dir(layout::apps(root))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let app = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid app folder name."))?;
        let index = Index::open(&layout::files(root, &app).join("index.json"))?;
        let references = crate::modules::blob_references_for_copy(root, &app, open)?;
        if index.is_some() || !references.is_empty() {
            visit(app, AppInventory { index, references })?;
        }
    }
    Ok(())
}

pub(super) struct CheckedFile {
    pub path: String,
    pub size: u64,
    pub digest: String,
    pub legacy: bool,
    version: Option<String>,
}

#[derive(Default)]
pub(super) struct SourceCache(Option<RetainedFiles>);

struct RetainedFiles {
    directory: super::Staging,
    files: HashMap<String, CachedFile>,
}

struct CachedFile {
    size: u64,
    digest: String,
    version: String,
}

impl SourceCache {
    pub(super) fn keep(&mut self, staging: &Path, files: Vec<CheckedFile>) -> Result<()> {
        let files: Vec<_> = files.into_iter().filter_map(|file| { let version = file.version?;
                Some((file.path, CachedFile { size: file.size, digest: file.digest, version })) }).collect();
        if files.is_empty() {
            self.0 = None;
            return Ok(());
        }
        let parent = staging.parent().context("The copy has no staging directory.")?;
        let cache = super::Staging(parent.join(format!("cache-{}", uuid::Uuid::new_v4())));
        crate::private_dir_builder().create(&cache.0)?;
        let mut entries = HashMap::new();
        for (path, file) in files {
            let target = cache.0.join(&path);
            fs::create_dir_all(target.parent().context("The cached file has no directory.")?)?;
            fs::hard_link(staging.join(&path), target)?;
            entries.insert(path, file);
        }
        self.0 = Some(RetainedFiles {
            directory: cache,
            files: entries,
        });
        Ok(())
    }

    fn evict_if_space_is_low(&mut self, available: u64) {
        if self.0.as_ref().is_some_and(|cache| {
            available / 2 < cache.files.values().map(|file| file.size).sum::<u64>() }) { self.0 = None;
        }
    }

    async fn reuse(
        &self,
        state: &AppState,
        app: &str,
        staging: &Path,
        file: &Attachment,
    ) -> Option<(String, String)> {
        let cache = self.0.as_ref()?;
        let cached = cache.files.get(&file.path)?;
        if !file
            .expected
            .as_ref()
            .is_none_or(|expected| expected == &cached.digest)
            || !state.files.store.confirms_version(app, &file.id, &cached.version, file.size).await { return None;
        }
        let source = cache.directory.0.join(&file.path);
        let target = staging.join(&file.path);
        let size = file.size;
        let digest = cached.digest.clone();
        let reused = tokio::task::spawn_blocking(move || -> Result<bool> {
            if super::checksum_file(&source)? != (size, digest) {
                return Ok(false);
            }
            fs::hard_link(source, target)?;
            Ok(true) }).await.is_ok_and(|outcome| outcome.unwrap_or_default());
        reused.then(|| (cached.digest.clone(), cached.version.clone()))
    }
}

struct Prepared {
    scratch: super::Staging,
    indexes: HashMap<String, AppInventory>,
    blobs: Result<Vec<CheckedFile>>,
}

impl Prepared {
    async fn read(
        state: &AppState,
        staging: &Path,
        prior: &HashMap<&str, &str>,
        bytes: u64,
        cache: &SourceCache,
    ) -> Result<Self> {
        let started = Instant::now();
        let scratch = super::Staging(staging.join(format!(".prepare-{}", uuid::Uuid::new_v4())));
        let staging = &scratch.0;
        fs::create_dir_all(layout::apps(staging))?;
        let mut captured = HashMap::new();
        indexes(&state.data_root, open_read_for_response, |app, inventory| {
            captured.insert(app, inventory);
            Ok(()) })?;
        let blobs = tokio::time::timeout(Duration::from_secs(60), async {
            let mut pending = Vec::new();
            let mut remaining = bytes;
            for (app, inventory) in &captured {
                let index = inventory.index.as_ref().map_or(&b"[]"[..], |index| index.bytes.as_slice());
                let files = attachments(app, index, prior, inventory.references.clone())?;
                for file in &files {
                    remaining = remaining
.checked_sub(file.size).context("Insufficient staging space for the copy.")?;
                }
                if !files.is_empty() {
                    fs::create_dir_all(layout::files(staging, app))?;
                }
                pending.extend(files.into_iter().map(|file| (app.clone(), file)));
            }
            stream::iter(pending)
                .map(|(app, file)| async move {
                    if let Some((digest, version)) = cache.reuse(state, &app, staging, &file).await {
                        return Ok(file.checked(digest, Some(version)));
                    }
                    file.open(state, &app).await?.save(staging).await
                })
                .buffer_unordered(8)
                .try_collect::<Vec<_>>()
.await }).await.context("Timed out preparing files from the file store.").and_then(|outcome| outcome);
        if let Ok(blobs) = &blobs {
            println!(
                "Copy prepared {} remote files ({} bytes) in {} ms.",
                blobs.len(),
                blobs.iter().map(|file| file.size).sum::<u64>(),
                started.elapsed().as_millis());
        }
        Ok(Self {
            scratch,
            indexes: captured,
            blobs,
        })
    }

    fn install(&mut self, staging: &Path) -> Result<Vec<CheckedFile>> {
        let blobs = std::mem::replace(&mut self.blobs, Ok(Vec::new()))?;
        let apps = layout::apps(staging);
        merge_tree(&layout::apps(&self.scratch.0), &apps)?;
        fs::remove_dir_all(layout::apps(&self.scratch.0))?;
        Ok(blobs)
    }

    fn matches(&self, root: &Path, deadline: Instant) -> Result<bool> {
        let mut count = 0;
        let mut matches = true;
        indexes(root, open_read_for_copy, |app, current| {
            ensure!(Instant::now() < deadline, "The copy exceeded its staging pause.");
            count += 1;
            matches &= self.indexes.get(&app).is_some_and(|old| old.matches(&current));
            Ok(()) })?;
        Ok(matches && count == self.indexes.len())
    }
}

fn reserve_bytes(remaining: &mut u64, bytes: u64) -> Result<()> {
    *remaining = remaining.checked_sub(bytes).context("Insufficient staging space for the copy.")?;
    Ok(())
}

fn limit(name: &str, default: u64) -> Result<u64> {
    match crate::optional_env(name)? {
        Some(value) => value.parse().with_context(|| format!("Expected an unsigned integer for {name}.")),
        None => Ok(default),
    }
}

async fn volume(root: &Path) -> Result<File> {
    let volume = File::open(root)?;
    loop {
        match volume.try_lock() {
            Ok(()) => return Ok(volume),
            Err(std::fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(Duration::from_millis(5)).await
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

struct Views {
    at: u64,
    images: PinnedImages,
    fences: Vec<CopyReadFence>,
    pinned_blobs: Vec<PinnedAttachment>,
    checked_blobs: Vec<CheckedFile>,
}

/// Pins the four authenticated app database heads under one app-scoped
/// admission barrier, then validates their immutable object graphs after the
/// barrier has been released. No app SQLite file is opened or materialized.
#[allow(dead_code)]
pub(super) async fn confirmed_app_histories(
    state: &AppState,
    app: &str,
) -> Result<ConfirmedAppHistorySet> {
    let storage = crate::app_recovery::StorageConfig::from_env()?
        .context("Per-app history capture requires installation storage.")?;
    ensure!(
        crate::app_recovery::storage::confirmed_apps_for_copy(&state.data_root)?
            .iter().any(|id| id == app),
        "App {app} is missing from the confirmed catalog."
    );
    confirmed_app_histories_with_storage(state, app, &storage).await
}

fn ensure_no_pending_import(state: &AppState, app: &str) -> Result<()> {
    ensure!(
        !crate::import::has_pending(&state.data_root, app)?,
        "App {app} has a pending cross-store import. Resume it before copying."
    );
    Ok(())
}

async fn confirmed_app_histories_with_storage(
    state: &AppState,
    app: &str,
    storage: &crate::app_recovery::StorageConfig,
) -> Result<ConfirmedAppHistorySet> {
    capture_histories(state, app, storage, None).await
}

pub(super) async fn capture_histories(
    state: &AppState,
    app: &str,
    storage: &crate::app_recovery::StorageConfig,
    exclusive: Option<&crate::app_lifecycle::AppCopyGuard>,
) -> Result<ConfirmedAppHistorySet> {
    capture_heads(state, app, storage, exclusive).await?.inventory(storage, app).await
}

/// The heads of an app's four databases at one moment, before anything reads the
/// objects they name.
pub(super) struct CapturedHeads {
    pub sources: Option<super::blocks::AppSources>,
    pub heads: Vec<(String, konae_backup::database_log::Repository, konae_backup::database_log::ConfirmedHead)>,
}

pub(super) async fn capture_heads(
    state: &AppState,
    app: &str,
    storage: &crate::app_recovery::StorageConfig,
    exclusive: Option<&crate::app_lifecycle::AppCopyGuard>,
) -> Result<CapturedHeads> {
    tokio::time::timeout(PAUSE, async {
        let guards = if exclusive.is_none() {
            let barrier = state.app_lifecycle.copy_barrier(app).await?;
            let publication = crate::AppLock::Publication.acquire(state, app, false).await;
            Some((barrier, publication))
        } else {
            None
        };
        state.app_recovery.ensure_history_copy_safe(app)?;
        ensure_no_pending_import(state, app)?;
        let sources = super::blocks::source_references_for_app(&state.data_root, app)?;

        let repositories = Store::of_app(app).into_iter()
            .map(|store| Ok((store.identity()?, storage.app_repository(&state.data_root, store)?)))
            .collect::<Result<Vec<_>>>()?;
        let heads = stream::iter(repositories)
            .map(|(identity, repository)| async move {
                let head = repository.capture_confirmed_head().await?;
                Ok::<_, anyhow::Error>((identity, repository, head))
            })
            .buffer_unordered(4)
            .try_collect::<Vec<_>>()
            .await?;
        drop(guards);
        Ok::<_, anyhow::Error>(CapturedHeads { sources, heads })
    })
    .await
    .with_context(|| format!("Timed out pinning confirmed database heads for app {app}."))?
}

impl CapturedHeads {
    /// Validates the immutable objects that the captured heads name.
    pub(super) async fn inventory(
        self, storage: &crate::app_recovery::StorageConfig, app: &str,
    ) -> Result<ConfirmedAppHistorySet> {
        let Self { sources, heads } = self;
        let inventoried = stream::iter(heads)
            .map(|(identity, repository, head)| async move {
                let history = repository.inventory_confirmed_head(&head).await?;
                Ok::<_, anyhow::Error>((identity, repository, history))
            })
            .buffer_unordered(4)
            .try_collect::<Vec<_>>()
            .await?;
        let mut databases = Vec::new();
        let mut repositories = Vec::new();
        for (identity, repository, history) in inventoried {
            repositories.push((identity.clone(), repository));
            databases.push((identity, history));
        }
        let source_repository = sources
            .as_ref()
            .map(|_| storage.sources(app))
            .transpose()?;
        // Make the signed metadata independent of S3 completion order.
        // Read each distinct source once, when writing its verified bytes.
        databases.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(ConfirmedAppHistorySet { databases, repositories, source_repository, sources })
    }
}

pub(super) struct ConfirmedAppHistorySet {
    pub databases: Vec<(String, konae_backup::database_log::ConfirmedHistory)>,
    repositories: Vec<(String, konae_backup::database_log::Repository)>,
    source_repository: Option<konae_backup::database_log::Repository>,
    pub sources: Option<super::blocks::AppSources>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PortableAppHistory {
    pub version: u8,
    pub databases: Vec<PortableDatabaseHistory>,
    pub sources: Option<PortableSources>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PortableDatabaseHistory {
    pub identity: String,
    pub history: konae_backup::database_log::ConfirmedHistory,
    pub objects: BTreeMap<String, String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PortableSources {
    pub references: super::blocks::AppSources,
    pub objects: BTreeMap<String, String>,
}

fn checked_cut_files(
    staging: &Path,
    app: &str,
    files: &[konae_backup::database_log::ConfirmedAppCutFile],
) -> Result<Vec<CheckedFile>> {
    let directory = format!("apps/{app}/data/files/");
    let mut blobs = HashMap::new();
    let mut has_index = false;
    for file in files {
        let Some(name) = file.path.strip_prefix(&directory) else { continue; };
        if name == "index.json" {
            ensure!(!has_index, "Confirmed app cut repeats its file index.");
            has_index = true;
        } else if let Some(id) = name.strip_suffix(".blob") {
            ensure!(crate::files::valid_file_id(id), "Confirmed app cut has an invalid blob ID.");
            ensure!(blobs.insert(id, file).is_none(), "Confirmed app cut repeats blob {id}.");
        }
    }
    let index = if has_index {
        fs::read(layout::files(staging, app).join("index.json"))?
    } else {
        b"[]".to_vec()
    };
    let entries: Vec<serde_json::Value> = serde_json::from_slice(&index)?;
    let mut indexed = HashMap::new();
    for entry in &entries {
        let id = entry["id"].as_str().context("Confirmed file index has an invalid ID.")?;
        let blob = blobs.get(id).with_context(|| format!("Indexed file {id} is missing from the confirmed app cut."))?;
        ensure!(entry["size"].as_u64() == Some(blob.size), "Indexed file {id} differs in size from the confirmed app cut.");
        let digest = entry.get("sha256").map(|value| {
            value.as_str().context("Confirmed file index has an invalid SHA-256.")
        }).transpose()?;
        ensure!(digest.is_none_or(|digest| digest == blob.sha256), "Indexed file {id} differs in SHA-256 from the confirmed app cut.");
        ensure!(indexed.insert(id, digest).is_none(), "Confirmed file index repeats ID {id}.");
    }
    Ok(blobs.into_iter().map(|(id, file)| CheckedFile {
        path: file.path.clone(),
        size: file.size,
        digest: file.sha256.clone(),
        legacy: indexed.get(id).is_none_or(Option::is_none),
        version: None,
    }).collect())
}

impl ConfirmedAppHistorySet {
    fn main_cut(&self, app: &str) -> Result<&konae_backup::database_log::ConfirmedAppCut> {
        self.databases.iter()
            .find(|(identity, _)| identity == app)
            .context("App history is missing its business database.")?
            .1.app_cut.as_ref()
            .context("App history has no confirmed build cut.")
    }

    /// Writes verified encrypted history objects and app files after releasing the app barrier.
    pub(super) async fn persist(
        &self,
        staging: &Path,
        app: &str,
        remaining: &mut u64,
    ) -> Result<()> {
        ensure!(crate::runtime::valid_app_id(app), "Invalid app history identity.");
        let main = self.databases.iter().find(|(identity, _)| identity == app)
            .map(|(_, history)| history).context("App history is missing its business database.")?;
        for file in &self.main_cut(app)?.files {
            reserve_bytes(remaining, file.size)?;
        }
        let materialized = super::Staging(staging.join(format!(".confirmed-app-cut-{}", uuid::Uuid::new_v4())));
        let main_repository = self.repositories.iter().find(|(identity, _)| identity == app)
            .map(|(_, repository)| repository).context("App history has no source repository.")?;
        main_repository.materialize_confirmed_app_cut(main, &materialized.0).await?;
        let from = layout::folder(&materialized.0, app);
        ensure!(from.is_dir(), "Confirmed app cut omitted the app folder.");
        let app_root = layout::folder(staging, app);
        fs::create_dir_all(layout::apps(staging))?;
        fs::rename(from, &app_root)?;

        let mut durable = PortableAppHistory { version: 1, databases: Vec::new(), sources: None };
        for (identity, history) in &self.databases {
            let repository = self.repositories.iter().find(|(id, _)| id == identity)
                .map(|(_, repository)| repository).context("Captured app database has no repository.")?;
            let mut objects = BTreeMap::new();
            for object in history.objects() {
                if objects.contains_key(&object.key) {
                    continue;
                }
                let relative = history_object_path(identity, &object.key);
                ensure!(crate::safe_relative_path(&relative), "Confirmed durable object path is invalid.");
                let path = app_root.join(&relative);
                fs::create_dir_all(path.parent().context("Durable object path has no parent.")?)?;
                reserve_bytes(remaining, object.ciphertext_size)?;
                repository.write_confirmed_ciphertext(object, &path).await?;
                objects.insert(object.key.clone(), relative);
            }
            durable.databases.push(PortableDatabaseHistory {
                identity: identity.clone(),
                history: history.clone(),
                objects,
            });
        }
        if let Some(references) = &self.sources {
            let repository = self.source_repository.as_ref().context("Captured sources have no repository.")?;
            let mut objects = BTreeMap::new();
            for reference in [&references.draft, &references.released] {
                if objects.contains_key(reference) {
                    continue;
                }
                let relative = format!(".konae/durable-sources/{reference}.source");
                let path = app_root.join(&relative);
                fs::create_dir_all(path.parent().context("Durable source path has no parent.")?)?;
                let bytes = repository.read_source_object(reference).await?;
                ensure!(!bytes.is_empty() && crate::digest(&bytes) == *reference, "Confirmed source object is empty or its digest differs.");
                reserve_bytes(remaining, bytes.len() as u64)?;
                fs::write(path, bytes)?;
                objects.insert(reference.clone(), relative);
            }
            durable.sources = Some(PortableSources { references: references.clone(), objects });
        }
        let metadata = app_root.join(".konae/copy-v3-durable-history.json");
        fs::create_dir_all(metadata.parent().context("Durable history metadata has no parent.")?)?;
        let encoded = serde_json::to_vec(&durable)?;
        reserve_bytes(remaining, encoded.len() as u64)?;
        fs::write(metadata, encoded)?;
        Ok(())
    }
}

/// A stable path per object. A copy reuses every envelope that a change to the
/// same database left alone.
pub(super) fn history_object_path(identity: &str, key: &str) -> String {
    format!(".konae/durable/{identity}/{key}.envelope")
}

fn merge_tree(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            merge_tree(&from, &to)?;
        } else if kind.is_file() {
            fs::rename(from, to)?;
        } else {
            anyhow::bail!("Confirmed app cut contains a non-regular file.");
        }
    }
    Ok(())
}

#[cfg(any(test, unix))]
impl ConfirmedAppHistorySet {
    /// Stable content identity for comparing an app with its last completed
    /// copy. Store order and mutable database leases do not affect the digest.
    pub(super) fn fingerprint(&self) -> Result<String> {
        let histories = self
            .databases
            .iter()
            .map(|(identity, history)| (identity.as_str(), history.fingerprint()))
            .collect::<std::collections::BTreeMap<_, _>>();
        let content = serde_json::to_vec(&serde_json::json!({
            "histories": histories,
            "sources": &self.sources,
        }))?;
        Ok(hex::encode(Sha256::digest(content)))
    }
}

#[derive(Default)]
struct DurableCut {
    drafts: BTreeMap<String, String>,
    apps: BTreeMap<String, DurableBinding>,
    files: Vec<CheckedFile>,
}

#[derive(Default, Debug, Eq, PartialEq)]
struct DurableBinding {
    sources: Option<super::blocks::AppSources>,
    publication: Option<konae_backup::database_log::AppCutRef>,
}

fn durable_bindings(
    db: &rusqlite::Connection,
    apps: Vec<String>,
) -> Result<BTreeMap<String, DurableBinding>> {
    use rusqlite::OptionalExtension;

    let mut bindings = BTreeMap::new();
    let pending = crate::table_exists(db, "installation_app_imports")?;
    let sources = crate::table_exists(db, "source_versions")?;
    let publication = crate::table_has_column(db, "installation_app_catalog", "publication_cut")?;
    for app in apps {
        if pending {
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM installation_app_imports WHERE app_id=?1)",
                [&app],
                |row| row.get(0),
            )?;
            ensure!(!exists, "App {app} has a pending cross-store import. Resume it before copying.");
        }
        let mut binding = DurableBinding::default();
        if sources {
            let read = |kind| {
                db.query_row(
                    "SELECT reference FROM source_versions WHERE project=?1 AND kind=?2",
                    rusqlite::params![app, kind],
                    |row| row.get::<_, String>(0),
                ).optional()
            };
            binding.sources = match (read("draft")?, read("released")?) {
                (Some(draft), Some(released)) => {
                    ensure!(
                        crate::is_lower_sha256(&draft) && crate::is_lower_sha256(&released),
                        "App {app} has invalid saved source references."
                    );
                    Some(super::blocks::AppSources { draft, released })
                }
                (None, None) => None,
                _ => anyhow::bail!("App {app} has incomplete saved source references."),
            };
        }
        if publication {
            let stored: Option<String> = db.query_row(
                "SELECT publication_cut FROM installation_app_catalog WHERE app_id=?1",
                [&app],
                |row| row.get(0),
            ).optional()?.flatten();
            binding.publication = stored.map(|cut| serde_json::from_str(&cut)).transpose()
                .with_context(|| format!("App {app} has an invalid publication reference."))?;
        }
        bindings.insert(app, binding);
    }
    Ok(bindings)
}

impl DurableCut {
    fn verify(&self, state: &AppState, deadline: Instant) -> Result<()> {
        let db = open_read_for_copy(&crate::installation::database::path(&state.data_root))?;
        let catalog = crate::app_recovery::storage::confirmed_apps_on(&db)?;
        ensure!(super::portable::drafts(&db)? == self.drafts, "Drafts changed while preparing the copy. Retry the copy.");
        let current = durable_bindings(&db, catalog)?;
        ensure!(Instant::now() < deadline, "The copy exceeded its staging pause.");
        ensure!(
            current.len() == self.apps.len(),
            "The confirmed app catalog changed while preparing the copy. Retry the copy."
        );
        for (app, binding) in &self.apps {
            state.app_recovery.ensure_history_copy_safe(app)?;
            ensure!(
                current.get(app) == Some(binding),
                "App {app}'s catalog entry or source references changed while preparing the copy. Retry the copy."
            );
        }
        Ok(())
    }
}

async fn pin(
    state: &AppState,
    staging: &Path,
    prior: &HashMap<&str, &str>,
    bytes: u64,
    readers: usize,
    prepared: Option<Prepared>,
    history_root: &Path,
    durable: Vec<crate::import::DurableBackup>,
    durable_cut: Option<&DurableCut>,
    include_configuration: bool,
    pause: Duration,
) -> Result<Option<Views>> {
    let mut prepared = prepared;
    let start = Instant::now();
    let deadline = start + pause;
    let until = tokio::time::Instant::from_std(deadline);
    let drain = async {
        let gate = state.copies.operations.write().await;
        let external = volume(&state.data_root).await?;
        let imports = volume(&layout::apps(&state.data_root)).await?;
        let generations = state.copies.generations.clone().write_owned().await;
        ensure!(tokio::task::spawn_blocking(crate::usage::flush_status).await?, "Could not drain Usage.");
        Ok::<_, anyhow::Error>((gate, external, imports, generations)) };
    let (gate, external, imports, generations) = tokio::time::timeout_at(until, drain)
.await.context("The copy timed out draining operations.")??;
    let drained = start.elapsed();
    super::operation::check(&state.data_root)?;
    (state.installation.check_cut)(&state.data_root)?;
    if let Some(durable_cut) = durable_cut {
        durable_cut.verify(state, deadline)?;
        for entry in &durable {
            ensure!(durable_cut.apps.contains_key(&entry.app), "Backup {} belongs to app {}, which is missing from the confirmed catalog.", entry.record.id, entry.app);
        }
    }
    if !crate::import::backup_references_match(state, &durable)? {
        drop((gate, external, imports, generations));
        return Ok(None);
    }
    let remote = prepared.is_some();
    let blobs = if let Some(prepared) = prepared.as_mut() {
        let matches = prepared.matches(&state.data_root, deadline)?;
        ensure!(Instant::now() < deadline, "The copy exceeded its staging pause.");
        if !matches {
            drop((gate, external, imports, generations));
            println!("Copy released writers after {} ms (drain {} ms). The file index changed during preparation.",
                start.elapsed().as_millis(), drained.as_millis());
            return Ok(None);
        }
        prepared.indexes.clear();
        prepared.install(staging)? } else { Vec::new() };
    let at = crate::now_ms();
    let mut cut = Cut {
        budget: Budget {
            deadline,
            bytes,
            readers,
        },
        images: vec![],
        fences: Vec::new(),
        pinned_blobs: Vec::new(),
        checked_blobs: blobs,
        durable,
    };
    for file in &cut.checked_blobs {
        cut.budget.reserve(file.size)?;
    }
    tokio::time::timeout_at(until, async {
        if include_configuration {
            for name in crate::installation::configuration::FILES {
                let from = state.data_root.join(name);
                if regular(&from)? {
                    cut.budget.file(&from, &staging.join(name))?;
                }
            }
        }
        for db in &state.installation.databases {
            let source = state.data_root.join(db.file);
            if regular(&source)? {
                cut.database(&source, staging.join(db.file))?;
            }
        }
        if durable_cut.is_none() {
            for entry in fs::read_dir(layout::apps(&state.data_root))? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let app = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid app folder name."))?;
                state.app_recovery.ensure_copy_safe(&app)?;
                cut.deployment(&entry.path(), &layout::folder(staging, &app), &app)?;
                if !remote {
                    cut.attachments(state, staging, &app, prior).await?;
                }
            }
        }
        install_durable_history(history_root, staging, &cut.durable)?;
        cut.budget.check() }).await.context("The copy timed out staging the common cut.")??;
    drop((gate, external));
    let paused = start.elapsed();
    drop(prepared);
    println!(
        "Copy cut admitted writers after {} ms (drain {} ms, {} databases, {} open readers).",
        paused.as_millis(),
        drained.as_millis(),
        cut.images.len(),
        readers - cut.budget.readers);

    Ok(Some(Views {
        at,
        images: PinnedImages { images: cut.images, _imports: imports, _generations: generations },
        fences: cut.fences,
        pinned_blobs: cut.pinned_blobs,
        checked_blobs: cut.checked_blobs,
    }))
}

fn install_durable_history(
    source: &Path,
    staging: &Path,
    entries: &[crate::import::DurableBackup],
) -> Result<()> {
    for entry in entries {
        let from = layout::backups(source, &entry.app);
        let to = layout::backups(staging, &entry.app);
        fs::create_dir_all(&to)?;
        let source_payload = from.join(&entry.record.id);
        let source_record = from.join(format!("{}.json", entry.record.id));
        let target_payload = to.join(&entry.record.id);
        let target_record = to.join(format!("{}.json", entry.record.id));
        if target_payload.exists() {
            fs::remove_dir_all(&target_payload)?;
        }
        crate::optional_file(fs::remove_file(&target_record))?;
        fs::rename(source_payload, target_payload)?;
        fs::rename(source_record, target_record)?;
    }
    Ok(())
}

struct PinnedImages {
    images: Vec<Image>,
    _imports: File,
    _generations: tokio::sync::OwnedRwLockWriteGuard<()>,
}

impl PinnedImages {
    fn materialize_until_cancelled(
        mut self,
        mut stopped: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<Vec<(PathBuf, PathBuf)>> {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut paths = Vec::new();
        for image in self.images.drain(..) {
            if let Some(pin) = image.wal {
                pin.stage_for_vacuum(&image.raw, || {
                    ensure!(
                        stopped.try_recv() == Err(tokio::sync::oneshot::error::TryRecvError::Empty),
                        "The copy was cancelled.");
                    ensure!(Instant::now() < deadline, "Timed out copying WAL pages.");
                    Ok(()) })?;
            }
            paths.push((image.raw, image.target));
        }
        Ok(paths)
    }
}

impl Views {
    async fn write(self, staging: &Path) -> Result<Vec<CheckedFile>> {
        let Self { images, fences, pinned_blobs, mut checked_blobs, .. } = self;
        let (cancel, stopped) = tokio::sync::oneshot::channel::<()>();
        let compact = tokio::task::spawn_blocking(move || images.materialize_until_cancelled(stopped)).await??;
        drop(cancel);
        // The WAL readers and generation locks close before remote lease verification.
        stream::iter(fences)
.map(CopyReadFence::verify).buffer_unordered(8).try_for_each(|()| async { Ok(()) }).await?;
        for (raw, target) in compact {
            tokio::task::spawn_blocking(move || -> Result<()> {
                konae_backup::vacuum_into(&raw, &target)?;
                fs::remove_file(raw)?;
                Ok(()) }).await??;
        }
        for file in pinned_blobs {
            checked_blobs.push(file.save(staging).await?);
        }
        Ok(checked_blobs)
    }
}

pub(super) async fn stage(
    state: &AppState,
    staging: &Path,
    prior: &HashMap<&str, &str>,
    cache: &mut SourceCache,
    refresh: bool,
) -> Result<(u64, Vec<CheckedFile>)> {
    let Some(mut storage) = crate::app_recovery::StorageConfig::from_env()? else {
        return stage_with_storage(state, staging, prior, cache, None, false).await;
    };
    let root = state.data_root.join(".copy-objects");
    let objects = crate::package::free_bytes(&state.data_root)
        .and_then(|available| CopyObjects::open(&root, &storage.s3.endpoint, available, refresh));
    match objects {
        Ok(objects) => storage.copy_objects = Some(std::sync::Arc::new(objects)),
        Err(error) => eprintln!("This copy downloads the whole history: {error:#}"),
    }
    let objects = storage.copy_objects.clone();
    let staged = stage_with_storage(state, staging, prior, cache, Some(storage), false).await?;
    if let Some(Err(error)) = objects.map(|objects| objects.retain_used()) {
        eprintln!("Could not remove old history objects: {error:#}");
    }
    Ok(staged)
}

pub(super) async fn stage_with_storage(
    state: &AppState,
    staging: &Path,
    prior: &HashMap<&str, &str>,
    cache: &mut SourceCache,
    storage: Option<crate::app_recovery::StorageConfig>,
    include_configuration: bool,
) -> Result<(u64, Vec<CheckedFile>)> {
    fs::create_dir_all(layout::apps(staging))?;
    cache.evict_if_space_is_low(crate::package::free_bytes(staging)?);
    let mut bytes = limit("KONAE_COPY_STAGE_BYTES", u64::MAX)?.min(crate::package::free_bytes(staging)?);
    let mut durable_cut = None;
    if let Some(storage) = &storage {
        let mut cut = DurableCut::default();
        (cut.apps, cut.drafts) = {
            let db = open_read_for_response(&crate::installation::database::path(&state.data_root))?;
            let catalog = crate::app_recovery::storage::confirmed_apps_on(&db)?;
            let bindings = durable_bindings(&db, catalog)?;
            let drafts = super::portable::drafts(&db)?;
            db.verified_read((bindings, drafts))?
        };
        if !cut.drafts.is_empty() {
            for (id, reference) in &cut.drafts {
                let content = storage.sources(id)?.read_source_object(reference).await?;
                super::portable::check_draft(id, reference, &content)?;
                reserve_bytes(&mut bytes, content.len() as u64)?;
                let path = staging.join(super::portable::draft_path(reference));
                fs::create_dir_all(path.parent().unwrap())?;
                fs::write(path, content)?;
            }
        }
        for (app, binding) in &cut.apps {
            let history = confirmed_app_histories_with_storage(state, app, storage).await
                .with_context(|| format!("Cannot capture confirmed history for app {app}."))?;
            ensure!(
                history.sources == binding.sources,
                "App {app}'s source references changed while preparing the copy. Retry the copy."
            );
            if let Some(publication) = &binding.publication {
                let current = &history.main_cut(app)?.reference;
                ensure!(
                    current.published_revision == publication.published_revision
                        && current.permissions_sha256 == publication.permissions_sha256
                        && current.sequence >= publication.sequence,
                    "App {app}'s catalog publication does not match the confirmed cut."
                );
            }
            history.persist(staging, app, &mut bytes).await
                .with_context(|| format!("Cannot stage confirmed history for app {app}."))?;
            cut.files.extend(checked_cut_files(staging, app, &history.main_cut(app)?.files)?);
        }
        durable_cut = Some(cut);
    } else if layout::apps(&state.data_root).is_dir() {
        for entry in fs::read_dir(layout::apps(&state.data_root))? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let app = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid app folder name."))?;
            state.app_recovery.verify_available(&app).await?;
        }
    }
    let readers = usize::try_from(limit("KONAE_COPY_READERS", 512)?)?;
    let remote = durable_cut.is_none() && state.files.store.kind() != "local";
    let mut pause = PAUSE;
    let mut pinned = None;
    let mut retained_history = None;
    for _ in 0..3 {
        let history_scratch = super::Staging(
            staging.join(".history-prepare").join(uuid::Uuid::new_v4().to_string()));
        let mut remaining = bytes;
        let durable = crate::import::prepare_backups_for_copy(
            state,
            &history_scratch.0,
            |size| {
                remaining = remaining.checked_sub(size).context("Insufficient staging space for the copy.")?;
                Ok(()) }).await?;
        let prepared = if remote {
            Some(Prepared::read(state, staging, prior, remaining, cache).await?) } else { None };
        let start = Instant::now();
        pinned = pin(
            state,
            staging,
            prior,
            remaining,
            readers,
            prepared,
            &history_scratch.0,
            durable,
            durable_cut.as_ref(),
            include_configuration,
            pause,
).await?;
        if pinned.is_some() {
            retained_history = Some(history_scratch);
            break;
        }
        pause = pause.saturating_sub(start.elapsed());
        ensure!(!pause.is_zero(), "The copy exceeded its staging pause.");
    }
    let views = pinned.context("The file indexes kept changing while the copy prepared the files.")?;
    let at = views.at;
    let start = Instant::now();
    let mut files = tokio::time::timeout(Duration::from_secs(60), views.write(staging))
.await.context("Timed out materializing the pinned copy.")??;
    if let Some(durable_cut) = durable_cut {
        files.extend(durable_cut.files);
    }
    drop(retained_history);
    println!("Copy materialized the pinned database and file views in {} ms.", start.elapsed().as_millis());
    Ok((at, files))
}

#[cfg(test)]
pub(super) fn test_deployment(source: &Path, target: &Path) -> Result<()> {
    let budget = Budget {
        deadline: Instant::now() + PAUSE,
        bytes: u64::MAX,
        readers: 32,
    };
    Cut {
        budget,
        images: vec![],
        fences: Vec::new(),
        pinned_blobs: vec![],
        checked_blobs: vec![],
        durable: vec![],
    }
    .deployment(source, target, "")
}

#[cfg(test)]
mod tests;
