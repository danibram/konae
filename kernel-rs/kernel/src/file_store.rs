use crate::boxed_async::boxed_async;

use std::{
    future::Future,
    ops::Range,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
};

use crate::temporary::TemporaryFile;
use anyhow::{Context, Result, bail, ensure};
use konae_backup::database_log::BucketLayout;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

mod migration;
mod placement;
mod s3;
pub use migration::{Migrated, migrate};
pub(crate) use migration::{convert_files, upload_again, upload_keys};
pub(crate) use s3::parse_flag;
pub use s3::{S3Settings, S3Store, s3_client};

const MIB: u64 = 1024 * 1024;
pub const DEFAULT_QUOTA_BYTES: u64 = 20 * MIB;
pub const DEFAULT_FILE_MAX_BYTES: u64 = 2 * MIB;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub struct UploadStream<'a> {
    pub body: axum::body::Body,
    pub size: u64,
    pub sha256: &'a str,
}

#[derive(Debug)]
pub enum UploadStreamError {
    Receive(anyhow::Error),
    Flush(std::io::Error),
    Store(anyhow::Error),
}

pub struct Blob {
    pub length: u64,
    pub reader: Pin<Box<dyn AsyncRead + Send>>,
}

pub(crate) struct UntilOpened<G> {
    _guard: Option<G>,
}

impl<G> UntilOpened<G> {
    pub(crate) fn hold(store: &dyn FileStore, guard: G) -> Self {
        Self { _guard: (!store.keeps_uploads_for_cuts()).then_some(guard) }
    }
}

pub type VersionedBlob = (Blob, Option<String>);

pub trait FileStore: Send + Sync {
    fn kind(&self) -> &'static str;
    fn put<'a>(&'a self, deployment: &'a str, file: &'a str, source: &'a Path) -> BoxFuture<'a, Result<()>>;
    fn put_stream<'a>(
        &'a self,
        deployment: &'a str,
        file: &'a str,
        staging: &'a Path,
        stream: UploadStream<'a>,
    ) -> BoxFuture<'a, Result<(), UploadStreamError>> {
        Box::pin(async move {
            let staged = stage_upload(staging, file, stream).await?;
            self.put(deployment, file, staged.path()).await.map_err(UploadStreamError::Store)
        })
    }
    fn get<'a>(
        &'a self,
        deployment: &'a str,
        file: &'a str,
        range: Option<Range<u64>>,
    ) -> BoxFuture<'a, Result<Option<Blob>>>;
    fn get_for_copy<'a>(&'a self, deployment: &'a str, file: &'a str) -> BoxFuture<'a, Result<Option<VersionedBlob>>> {
        Box::pin(async move { Ok(self.get(deployment, file, None).await?.map(|blob| (blob, None))) })
    }
    fn confirms_version<'a>(
        &'a self,
        _deployment: &'a str,
        _file: &'a str,
        _version: &'a str,
        _size: u64,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
    fn delete<'a>(&'a self, deployment: &'a str, file: &'a str) -> BoxFuture<'a, Result<()>>;
    /// Whether an app cut names the objects of this store instead of copying their bytes.
    /// `delete` then leaves an object for the sweep, because an earlier cut can need it.
    fn keeps_uploads_for_cuts(&self) -> bool {
        false
    }
    fn list<'a>(&'a self, deployment: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move { Ok(self.objects(deployment).await?.into_iter().map(|object| object.id).collect()) })
    }
    fn objects<'a>(&'a self, deployment: &'a str) -> BoxFuture<'a, Result<Vec<StoredObject>>>;
    fn deployments(&self) -> BoxFuture<'_, Result<Vec<String>>>;
    fn owns_object<'a>(&'a self, _deployment: &'a str, _file: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredObject {
    pub id: String,
    pub size: u64,
    pub modified_ms: Option<u64>,
}

pub struct LocalFolder {
    root: PathBuf,
}

impl LocalFolder {
    pub fn new(data_root: &Path) -> Self {
        Self { root: data_root.to_owned() }
    }

    fn path(&self, deployment: &str, file: &str) -> PathBuf {
        crate::layout::files(&self.root, deployment).join(format!("{file}.blob"))
    }

    pub async fn receive_upload(
        &self,
        deployment: &str,
        file: &str,
        body: axum::body::Body,
        expected_size: u64,
        expected_sha256: &str,
    ) -> Result<()> {
        let target = self.path(deployment, file);
        let directory = target.parent().context("A file has no folder.")?;
        let stream = UploadStream { body, size: expected_size, sha256: expected_sha256 };
        let (staged, output) = receive_stream(directory, file, stream).await?;
        commit_blob(staged, output, &target).await
    }
}

async fn commit_blob(staged: TemporaryFile, file: tokio::fs::File, target: &Path) -> Result<()> {
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(staged.path(), target).await?;
    let directory = target.parent().context("A file has no folder.")?.to_owned();
    tokio::task::spawn_blocking(move || {
        std::fs::File::open(&directory)?.sync_all()?;
        if let Some(parent) = directory.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok::<_, std::io::Error>(())
    })
    .await??;
    Ok(())
}

pub(crate) async fn stage_upload(
    directory: &Path,
    file: &str,
    stream: UploadStream<'_>,
) -> Result<TemporaryFile, UploadStreamError> {
    let (staged, mut output) = receive_stream(directory, file, stream).await.map_err(UploadStreamError::Receive)?;
    output.flush().await.map_err(UploadStreamError::Flush)?;
    Ok(staged)
}

async fn receive_stream(
    directory: &Path,
    file: &str,
    upload: UploadStream<'_>,
) -> Result<(TemporaryFile, tokio::fs::File)> {
    tokio::fs::create_dir_all(directory).await?;
    let path = directory.join(format!(".{file}.blob.upload-{}", uuid::Uuid::new_v4()));
    let (staged, mut output) = TemporaryFile::create_async(path).await?;
    let (size, sha256) = crate::body_file::write(upload.body, &mut output, upload.size).await?;
    ensure!(size == upload.size && sha256 == upload.sha256, "Upload size or SHA-256 mismatch.");
    Ok((staged, output))
}

impl FileStore for LocalFolder {
    fn kind(&self) -> &'static str {
        "local"
    }

    boxed_async! {
            async fn put_stream<'a>(
                &'a self,
                deployment: &'a str,
                file: &'a str,
                _staging: &'a Path,
                stream: UploadStream<'a>,
            ) -> Result<(), UploadStreamError> {
                self.receive_upload(deployment, file, stream.body, stream.size, stream.sha256)
                    .await
                    .map_err(UploadStreamError::Receive)
            }

            async fn put<'a>(&'a self, deployment: &'a str, file: &'a str, source: &'a Path) -> Result<()> {
                let target = self.path(deployment, file);
                let directory = target.parent().context("A file has no folder.")?;
                tokio::fs::create_dir_all(directory).await?;
                let temp = directory.join(format!(".{file}.blob.tmp-{}", uuid::Uuid::new_v4()));
                let (staged, mut output) = TemporaryFile::create_async(temp).await?;
                let mut input = tokio::fs::File::open(source).await?;
                tokio::io::copy(&mut input, &mut output).await?;
                commit_blob(staged, output, &target).await
            }

            async fn get<'a>(&'a self, deployment: &'a str, file: &'a str, range: Option<Range<u64>>) -> Result<Option<Blob>> {
                let Some(mut handle) = crate::optional_file(tokio::fs::File::open(self.path(deployment, file)).await)? else {
                    return Ok(None);
                };
                let size = handle.metadata().await?.len();
                let range = range.unwrap_or(0..size);
                ensure!(range.start <= range.end && range.end <= size, "The range lies outside the file.");
                handle.seek(std::io::SeekFrom::Start(range.start)).await?;
                let length = range.end - range.start;
                Ok(Some(Blob { length, reader: Box::pin(handle.take(length)) }))
            }

            async fn delete<'a>(&'a self, deployment: &'a str, file: &'a str) -> Result<()> {
                match tokio::fs::remove_file(self.path(deployment, file)).await {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
                    _ => Ok(()),
                }
            }

            async fn objects<'a>(&'a self, deployment: &'a str) -> Result<Vec<StoredObject>> {
                let mut objects = Vec::new();
                let Some(mut entries) = read_dir_optional(&crate::layout::files(&self.root, deployment)).await? else {
                    return Ok(objects);
                };
                while let Some(entry) = entries.next_entry().await? {
                    if let Some(id) = entry.file_name().to_str().and_then(|name| name.strip_suffix(".blob"))
                        && crate::files::valid_file_id(id) {
                            let metadata = entry.metadata().await?;
                            let modified_ms = metadata
                                .modified()
    .ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok()).map(|elapsed| elapsed.as_millis() as u64);
                            objects.push(StoredObject { id: id.to_owned(), size: metadata.len(), modified_ms });
                        }
                }
                objects.sort_by(|a, b| a.id.cmp(&b.id));
                Ok(objects)
            }

            async fn deployments<'a>(&'a self) -> Result<Vec<String>> {
                let mut ids = Vec::new();
                let Some(mut entries) = read_dir_optional(&crate::layout::apps(&self.root)).await? else {
                    return Ok(ids);
                };
                while let Some(entry) = entries.next_entry().await? {
                    if entry.file_type().await?.is_dir()
                        && let Some(name) = entry.file_name().to_str() {
                            ids.push(name.to_owned());
                        }
                }
                ids.sort();
                Ok(ids)
            }
        }
}

pub type Vars<'a> = &'a dyn Fn(&str) -> Option<String>;

pub fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|value| value.trim().to_owned()).filter(|value| !value.is_empty())
}

pub(crate) const MAX_ARCHIVED_FILE_BYTES: u64 = 8 * 1024 * MIB - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileLimits {
    pub max_count: usize,
    pub quota_bytes: u64,
    pub max_file_bytes: u64,
}

impl Default for FileLimits {
    fn default() -> Self {
        Self {
            max_count: crate::files::MAX_FILES,
            quota_bytes: DEFAULT_QUOTA_BYTES,
            max_file_bytes: DEFAULT_FILE_MAX_BYTES,
        }
    }
}

impl FileLimits {
    pub(crate) fn check_count(&self, count: usize) -> Result<()> {
        ensure!(count <= self.max_count, "Too many files for the destination installation.");
        Ok(())
    }

    pub fn from_env() -> Result<Self> {
        let mut limits = Self::parse(
            std::env::var("KONAE_FILES_QUOTA_BYTES").ok().as_deref(),
            std::env::var("KONAE_FILE_MAX_BYTES").ok().as_deref(),
        )?;
        if let Some(count) = env_var("KONAE_FILES_MAX_COUNT") {
            limits.max_count = count
                .parse()
                .ok()
                .filter(|n| (1..=20_000).contains(n))
                .context("KONAE_FILES_MAX_COUNT must be an integer between 1 and 20000.")?;
        }
        Ok(limits)
    }

    pub fn parse(quota: Option<&str>, max_file: Option<&str>) -> Result<Self> {
        let number = |name: &str, value: Option<&str>, default: u64| -> Result<u64> {
            match value.map(str::trim).filter(|value| !value.is_empty()) {
                None => Ok(default),
                Some(value) => match value.parse::<u64>() {
                    Ok(bytes) if bytes > 0 => Ok(bytes),
                    _ => bail!("{name} must be a whole number of bytes above 0, not {value:?}."),
                },
            }
        };
        let limits = Self {
            max_count: crate::files::MAX_FILES,
            quota_bytes: number("KONAE_FILES_QUOTA_BYTES", quota, DEFAULT_QUOTA_BYTES)?,
            max_file_bytes: number("KONAE_FILE_MAX_BYTES", max_file, DEFAULT_FILE_MAX_BYTES)?,
        };
        ensure!(
            limits.max_file_bytes <= limits.quota_bytes,
            "KONAE_FILE_MAX_BYTES ({}) is larger than KONAE_FILES_QUOTA_BYTES ({}), so no file that size could be stored.",
            human_bytes(limits.max_file_bytes),
            human_bytes(limits.quota_bytes)
        );
        ensure!(
            limits.max_file_bytes <= MAX_ARCHIVED_FILE_BYTES,
            "KONAE_FILE_MAX_BYTES ({}) is larger than {}, the largest file an app export or backup can hold.",
            human_bytes(limits.max_file_bytes),
            human_bytes(MAX_ARCHIVED_FILE_BYTES)
        );
        Ok(limits)
    }

    pub fn quota(&self) -> String {
        human_bytes(self.quota_bytes)
    }

    pub fn max_file(&self) -> String {
        human_bytes(self.max_file_bytes)
    }

    pub fn quota_reached(&self) -> String {
        format!("This deployment has reached its {} file quota.", self.quota())
    }

    pub fn file_size_refused(&self) -> String {
        format!("Files must be between 1 byte and {}.", self.max_file())
    }
}

pub fn human_bytes(bytes: u64) -> String {
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB && bytes.is_multiple_of(GIB) {
        format!("{} GiB", bytes / GIB)
    } else if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else if bytes >= 1024 && bytes.is_multiple_of(1024) {
        format!("{} KiB", bytes / 1024)
    } else if bytes == 1 {
        "1 byte".into()
    } else {
        format!("{bytes} bytes")
    }
}

#[derive(Clone)]
pub struct Files {
    pub store: Arc<dyn FileStore>,
    pub limits: FileLimits,
}

impl Files {
    #[cfg(any(test, feature = "testing"))]
    pub fn local(data_root: impl AsRef<Path>) -> Self {
        Self::new(Arc::new(LocalFolder::new(data_root.as_ref())), FileLimits::default())
    }

    pub fn new(store: Arc<dyn FileStore>, limits: FileLimits) -> Self {
        Self { store, limits }
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn with_limits(mut self, limits: FileLimits) -> Self {
        self.limits = limits;
        self
    }
}

pub struct BlockingFiles {
    store: Arc<dyn FileStore>,
    deployment: String,
    handle: tokio::runtime::Handle,
    history: Option<konae_backup::database_log::Repository>,
}

impl BlockingFiles {
    pub fn new(store: Arc<dyn FileStore>, deployment: &str) -> Self {
        Self { store, deployment: deployment.to_owned(), handle: tokio::runtime::Handle::current(), history: None }
    }

    /// Names the history of an app whose restore points can need the uploads in the
    /// store, so `put` never replaces one of them with other bytes.
    pub(crate) fn beside_history(mut self, history: Option<konae_backup::database_log::Repository>) -> Self {
        self.history = history;
        self
    }

    pub(crate) async fn run<T: Send + 'static>(
        store: Arc<dyn FileStore>,
        deployment: &str,
        operation: impl FnOnce(Self) -> T + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        let files = Self::new(store, deployment);
        tokio::task::spawn_blocking(move || operation(files)).await
    }

    pub fn open(&self, file: &str) -> Result<Option<(u64, impl std::io::Read + use<>)>> {
        let blob = self.handle.block_on(self.store.get(&self.deployment, file, None))?;
        Ok(blob
            .map(|blob| (blob.length, tokio_util::io::SyncIoBridge::new_with_handle(blob.reader, self.handle.clone()))))
    }

    pub fn put(&self, file: &str, source: &Path) -> Result<()> {
        let Some(history) = &self.history else {
            return self.handle.block_on(self.store.put(&self.deployment, file, source));
        };
        let (size, sha256) = crate::copies::checksum_file(source)?;
        let blob = crate::app_recovery::repository::RestoredBlob {
            id: file.to_owned(),
            path: source.to_owned(),
            size,
            sha256,
        };
        self.handle.block_on(crate::app_recovery::repository::return_upload(
            history,
            self.store.as_ref(),
            &self.deployment,
            &blob,
        ))
    }
}

pub const MARKER_FILE: &str = "files-store.json";
const ORPHAN_GRACE_MS: u64 = 60 * 60 * 1000;

async fn read_dir_optional(path: &Path) -> Result<Option<tokio::fs::ReadDir>> {
    match tokio::fs::read_dir(path).await {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn describe(settings: Option<&S3Settings>) -> serde_json::Value {
    match settings {
        None => serde_json::json!({"store": "local"}),
        Some(s3) => {
            let mut marker = serde_json::json!({"store": "s3", "endpoint": s3.endpoint, "bucket": s3.bucket});
            if s3.layout == BucketLayout::V2 {
                marker["layout"] = 2.into();
            }
            marker
        }
    }
}

pub(crate) fn spoken(recorded: &serde_json::Value) -> String {
    match recorded["store"].as_str() {
        Some("s3") => format!(
            "s3://{}/{} at {}",
            recorded["bucket"].as_str().unwrap_or("?"),
            if recorded["layout"] == 2 { "apps/<app>/files" } else { "<app>" },
            recorded["endpoint"].as_str().unwrap_or("?")
        ),
        _ => "the data directory".into(),
    }
}

pub(crate) async fn read_marker(data_root: &Path) -> Result<Option<serde_json::Value>> {
    let Some(bytes) = crate::optional_file(tokio::fs::read(data_root.join(MARKER_FILE)).await)? else {
        return Ok(None);
    };
    let marker: serde_json::Value =
        serde_json::from_slice(&bytes).with_context(|| format!("{MARKER_FILE} is not valid JSON."))?;
    ensure!(
        marker.get("prefix").is_none_or(|prefix| prefix == ""),
        "{MARKER_FILE} records an unsupported S3 key layout. Upgrade the file store with version 0.14.4 before starting this version."
    );
    Ok(Some(marker))
}

pub(crate) async fn write_marker(data_root: &Path, value: &serde_json::Value) -> Result<()> {
    crate::write_atomic(&data_root.join(MARKER_FILE), &serde_json::to_vec_pretty(value)?).await?;
    Ok(())
}

async fn local_bytes_remain(data_root: &Path) -> Result<bool> {
    let local = LocalFolder::new(data_root);
    for deployment in local.deployments().await? {
        if !local.list(&deployment).await?.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn local_files_empty(data_root: &Path) -> Result<bool> {
    if local_bytes_remain(data_root).await? {
        return Ok(false);
    }
    for id in LocalFolder::new(data_root).deployments().await? {
        if indexed_files(data_root, &id).await?.is_some_and(|files| !files.is_empty()) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn configured_s3() -> Result<Option<S3Settings>> {
    match crate::app_recovery::StorageConfig::from_env()? {
        Some(config) => Ok(Some(config.s3)),
        None => S3Settings::from_env(),
    }
}

impl Files {
    pub async fn from_env(data_root: &Path) -> Result<Self> {
        Self::open(data_root, FileLimits::from_env()?, configured_s3()?).await
    }

    pub(crate) async fn conversion_source(data_root: &Path, target: &S3Settings) -> Result<Self> {
        let limits = FileLimits::from_env()?;
        let recorded = read_marker(data_root).await?.unwrap_or_else(|| describe(None));
        let wanted = describe(Some(target));
        let settings =
            if root_marker_matches(&recorded, &wanted) { Some(target.clone()) } else { S3Settings::from_env()? };
        Self::open(data_root, limits, settings).await
    }

    pub async fn open(data_root: &Path, limits: FileLimits, settings: Option<S3Settings>) -> Result<Self> {
        let wanted = describe(settings.as_ref());
        match read_marker(data_root).await? {
            Some(recorded) if root_marker_matches(&recorded, &wanted) => {
                if recorded != wanted {
                    write_marker(data_root, &wanted).await?;
                }
            }
            Some(recorded)
                if recorded["store"] == "local" && settings.is_some() && local_files_empty(data_root).await? =>
            {
                write_marker(data_root, &wanted).await?;
            }
            Some(recorded) => {
                let command = match (recorded["store"].as_str(), settings.is_some()) {
                    (Some("s3"), false) => format!(
                        "Set the S3 settings it was started with again, or run {} files-migrate --to local with them set.",
                        crate::program()
                    ),
                    (Some("s3"), true) => format!(
                        "Set the S3 settings it was started with again. To move the files to this bucket, stop the Kernel, run {program} files-migrate --to local with the settings it was started with, then {program} files-migrate --to s3 with these.",
                        program = crate::program()
                    ),
                    _ => format!(
                        "Stop the Kernel and run {} files-migrate --to s3 with these settings first.",
                        crate::program()
                    ),
                };
                bail!(
                    "The files of this installation are in {}, but the settings name {}. {command}",
                    spoken(&recorded),
                    spoken(&wanted)
                );
            }
            None => {
                if settings.is_some() && local_bytes_remain(data_root).await? {
                    bail!(
                        "The settings name {}, but the files of this installation are in the data directory. Stop the Kernel and run {} files-migrate --to s3 first.",
                        spoken(&wanted),
                        crate::program()
                    );
                }
                write_marker(data_root, &wanted).await?;
            }
        }
        let store: Arc<dyn FileStore> = match settings {
            Some(settings) => Arc::new(S3Store::open(settings)),
            None => Arc::new(LocalFolder::new(data_root)),
        };
        Ok(Self::new(store, limits))
    }
}

fn same_s3_bucket(recorded: &serde_json::Value, wanted: &serde_json::Value) -> bool {
    recorded["store"] == "s3"
        && wanted["store"] == "s3"
        && recorded["endpoint"] == wanted["endpoint"]
        && recorded["bucket"] == wanted["bucket"]
        && recorded["layout"] == wanted["layout"]
}

fn root_marker_matches(recorded: &serde_json::Value, wanted: &serde_json::Value) -> bool {
    recorded == wanted || (recorded["prefix"] == "" && same_s3_bucket(recorded, wanted))
}

pub async fn indexed_files(data_root: &Path, deployment: &str) -> Result<Option<Vec<(String, u64)>>> {
    let path = crate::layout::files(data_root, deployment).join("index.json");
    let references = crate::modules::blob_references(data_root, deployment)?;
    let exists = tokio::fs::try_exists(path).await?;
    Ok((exists || !references.is_empty())
        .then(|| references.into_iter().map(|reference| (reference.id, reference.size)).collect()))
}

pub(crate) fn file_index_references_in(directory: &Path) -> Result<Vec<(String, u64)>> {
    let path = directory.join("index.json");
    let Some(bytes) = crate::optional_file(std::fs::read(&path))? else {
        return Ok(Vec::new());
    };
    parse_indexed_files(&bytes, &path)
}

pub(crate) fn file_references_with_pending_uploads(directory: &Path, database: &Path) -> Result<Vec<(String, u64)>> {
    let connection = crate::app_db::database_entry_present(database)?
        .then(|| rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY))
        .transpose()
        .with_context(|| format!("Could not read FTPS receipts from {}.", database.display()))?;
    file_references_from_view(directory, connection.as_ref())
}

pub(crate) fn file_references_from_view(
    directory: &Path,
    connection: Option<&rusqlite::Connection>,
) -> Result<Vec<(String, u64)>> {
    let mut references = file_index_references_in(directory)?;
    if let Some(connection) = connection
        && crate::exact_table_exists(connection, "__konae_ftps_uploads")?
    {
        let pending = crate::query_rows(
            connection,
            "SELECT file_id,metadata_json FROM __konae_ftps_uploads WHERE state='pending'",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        // Small batches avoid hashing the whole file index. Larger batches
        // track only pending IDs and consume them in receipt order.
        let index_pending_at = if references.len() < 256 { 128 } else { 32 };
        let mut unseen = (pending.len() >= index_pending_at).then(|| {
            let mut ids = pending.iter().map(|(id, _)| id.clone()).collect::<std::collections::HashSet<_>>();
            for (id, _) in &references {
                ids.remove(id);
            }
            ids
        });
        for (id, metadata) in pending {
            let is_new = match &mut unseen {
                Some(ids) => ids.remove(&id),
                None => !references.iter().any(|(existing, _)| existing == &id),
            };
            if !is_new {
                continue;
            }
            let metadata: serde_json::Value = serde_json::from_str(&metadata)?;
            let size = metadata["size"].as_u64().context("Pending FTPS receipt has no size.")?;
            references.push((id, size));
        }
    }
    Ok(references)
}

pub(crate) fn parse_indexed_files(bytes: &[u8], path: &Path) -> Result<Vec<(String, u64)>> {
    anyhow::ensure!(
        crate::modules::object_inventory("files") == Some("file-index"),
        "The Files module has no registered blob reference inventory."
    );
    let index: Vec<serde_json::Value> =
        serde_json::from_slice(bytes).with_context(|| format!("{} is not valid JSON.", path.display()))?;
    index
        .iter()
        .map(|file| {
            let id = file["id"]
                .as_str()
                .filter(|id| crate::files::valid_file_id(id))
                .with_context(|| format!("{} names an invalid file id.", path.display()))?;
            Ok((id.to_owned(), file["size"].as_u64().unwrap_or(0)))
        })
        .collect::<Result<Vec<_>>>()
}

pub async fn forget_deployment(store: &dyn FileStore, deployment: &str) {
    match store.list(deployment).await {
        Ok(ids) => {
            for id in ids {
                if let Err(error) = store.delete(deployment, &id).await {
                    eprintln!("konae: could not remove file {id} of Deployment {deployment}: {error:#}");
                }
            }
        }
        Err(error) => eprintln!("konae: could not list the files of Deployment {deployment}: {error:#}"),
    }
}

pub async fn save_blob(blob: Blob, target: &Path) -> Result<(u64, String)> {
    save_blob_to(blob, tokio::fs::File::create(target).await?).await
}

async fn save_blob_to(blob: Blob, output: tokio::fs::File) -> Result<(u64, String)> {
    measure_blob(blob, Some(output)).await
}

pub(crate) async fn blob_digest(blob: Blob) -> Result<(u64, String)> {
    measure_blob(blob, None).await
}

async fn measure_blob(mut blob: Blob, mut output: Option<tokio::fs::File>) -> Result<(u64, String)> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut length = 0u64;
    loop {
        let read = blob.reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        let bytes = &buffer[..read];
        if let Some(output) = &mut output {
            ensure!(length.saturating_add(read as u64) <= blob.length, "The file store sent more bytes than declared.");
            output.write_all(bytes).await?;
        }
        hasher.update(bytes);
        length = length.checked_add(read as u64).context("Restored Files size overflow.")?;
    }
    if let Some(output) = output {
        output.sync_all().await?;
    }
    Ok((length, hex::encode(hasher.finalize())))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub removed: usize,
    pub kept_recent: usize,
    pub kept_unowned: usize,
    pub left_to_sweep: usize,
}

pub async fn reconcile(data_root: &Path, store: &dyn FileStore, now_ms: u64, dry_run: bool) -> Result<Reconciled> {
    let mut summary = Reconciled::default();
    let mut deletions = Vec::new();
    let mut owned: std::collections::HashSet<_> = LocalFolder::new(data_root)
        .deployments()
        .await?
        .into_iter()
        .filter(|id| crate::runtime::valid_app_id(id))
        .collect();
    if crate::installation::database::path(data_root).try_exists()? {
        owned.extend(crate::app_recovery::storage::list_apps(data_root)?);
    }
    for deployment in store.deployments().await? {
        if !owned.contains(&deployment) {
            continue;
        }
        let indexed_files = indexed_files(data_root, &deployment).await?;
        if !crate::layout::files(data_root, &deployment).join("index.json").try_exists()?
            && crate::layout::folder(data_root, &deployment).exists()
        {
            anyhow::bail!("Deployment {deployment} has no readable Files index. Nothing was deleted.");
        }
        let indexed: std::collections::HashSet<String> =
            indexed_files.unwrap_or_default().into_iter().map(|(id, _)| id).collect();
        let mut unreferenced = Vec::new();
        for object in store.objects(&deployment).await? {
            if indexed.contains(&object.id) {
                continue;
            }
            if !store.owns_object(&deployment, &object.id).await? {
                summary.kept_unowned += 1;
                continue;
            }
            if object.modified_ms.is_none_or(|at| now_ms.saturating_sub(at) < ORPHAN_GRACE_MS) {
                summary.kept_recent += 1;
                continue;
            }
            if store.keeps_uploads_for_cuts() {
                summary.left_to_sweep += 1;
                continue;
            }
            if !dry_run {
                unreferenced.push(object.id);
            }
            summary.removed += 1;
        }
        if !unreferenced.is_empty() {
            deletions.push((deployment, unreferenced));
        }
    }
    for (deployment, ids) in deletions {
        for id in ids {
            store.delete(&deployment, &id).await?;
        }
    }
    Ok(summary)
}

pub const KERNEL_LOCK_FILE: &str = "kernel.lock";

fn lock_kernel_file(data_root: &Path, blocked: impl FnOnce() -> String) -> Result<std::fs::File> {
    std::fs::create_dir_all(data_root)?;
    let path = data_root.join(KERNEL_LOCK_FILE);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("Could not open {}.", path.display()))?;
    match file.try_lock() {
        Ok(()) => {
            if std::env::var_os("KONAE_STORAGE_SECRET").is_some() && file.metadata()?.len() == 0 {
                use std::io::Write;
                file.write_all(uuid::Uuid::new_v4().to_string().as_bytes())?;
                file.sync_all()?;
                std::fs::File::open(data_root)?.sync_all()?;
            }
            Ok(file)
        }
        Err(std::fs::TryLockError::WouldBlock) => bail!(blocked()),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

#[derive(Debug)]
pub struct KernelLock {
    _local: std::fs::File,
    _authority: Option<std::fs::File>,
}

pub fn hold_kernel_lock(data_root: &Path) -> Result<KernelLock> {
    let file = lock_kernel_file(data_root, || {
        format!(
            "Another Kernel or a files command is using {}. Stop it before starting this Kernel.",
            data_root.display(),
        )
    })?;
    crate::copies::check_activation(data_root)?;
    Ok(KernelLock { _local: file, _authority: crate::copies::disk::writer_lock(data_root)? })
}

pub fn external_operation(root: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(root)?;
    let volume = std::fs::File::open(root)?;
    volume.lock_shared()?;
    Ok(volume)
}

#[derive(Debug)]
pub struct StoppedVolume {
    _kernel: KernelLock,
    _volume: std::fs::File,
}

pub fn hold_while_stopped(data_root: &Path, command: &str) -> Result<StoppedVolume> {
    let file = lock_kernel_file(data_root, || {
        format!(
            "A Kernel is running on {}. Stop it before {command}, so no upload lands while the command reads the files.",
            data_root.display(),
        )
    })?;
    let volume = std::fs::File::open(data_root)?;
    volume
        .try_lock()
        .with_context(|| format!("An operator command is using the volume. Retry {command} after it exits."))?;
    let lock = KernelLock { _local: file, _authority: crate::copies::disk::enrolled_writer_lock(data_root)? };
    Ok(StoppedVolume { _kernel: lock, _volume: volume })
}

fn migrate_usage() -> String {
    format!("Usage: {} files-migrate --to s3|local", crate::program())
}

fn reconcile_usage() -> String {
    format!("Usage: {} files-reconcile [--dry-run]", crate::program())
}

async fn recover_files_command(
    root: &Path,
    installation: &crate::installation::Installation,
) -> Result<crate::AppState> {
    let startup = crate::Startup::from_env()?;
    let state =
        crate::state_from_env(&startup, installation.clone(), &crate::operator::mail_key(root)?, Vec::new(), None)
            .await?
            .0;
    if crate::app_recovery::StorageConfig::from_env()?.is_some() {
        state.app_recovery.verify_available("installation").await?;
        for id in crate::app_recovery::storage::list_apps(root)? {
            state.app_recovery.verify_available(&id).await?;
        }
    }
    Ok(state)
}

pub async fn operator_command(installation: &crate::installation::Installation) -> Result<bool> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let data_root = PathBuf::from(std::env::var("KONAE_DATA_DIR").unwrap_or_else(|_| "/data".into()));
    match args.first().map(String::as_str) {
        Some("files-place") => {
            placement::command(&data_root, installation, &args[1..]).await?;
            Ok(true)
        }
        Some("files-migrate") => {
            let to = match args.get(1..).unwrap_or_default() {
                [flag, to] if flag == "--to" && (to == "s3" || to == "local") => to.as_str(),
                _ => bail!("{}", migrate_usage()),
            };
            let _stopped = hold_while_stopped(&data_root, "files-migrate")?;
            crate::copies::disk::admit(&data_root)?;
            ensure!(
                !crate::copies::disk::selected(),
                "Disk replication requires local files. Use storage-migrate stage-s3 to move a copy."
            );
            let storage = crate::app_recovery::StorageConfig::settled(&data_root).await?;
            ensure!(
                storage.is_none() || to == "s3",
                "Installation S3 storage keeps its live files in its bucket. Export app folders to carry local files elsewhere."
            );
            if let Some(config) = &storage {
                config.require_enforced_conditions().await?;
            }
            let settings = storage
                .as_ref()
                .map_or_else(S3Settings::from_env, |config| Ok(Some(config.s3.clone())))?
                .context("files-migrate needs the S3 settings of the bucket, in both directions.")?;
            let recorded = read_marker(&data_root).await?.unwrap_or_else(|| describe(None));
            let bucket = describe(Some(&settings));
            let recovery = if storage.as_ref().is_some_and(|config| !config.bootstrap) {
                Some(recover_files_command(&data_root, installation).await?)
            } else {
                None
            };
            let local = LocalFolder::new(&data_root);
            let s3 = S3Store::open(settings);
            let recorded =
                if recovery.is_some() { read_marker(&data_root).await?.unwrap_or(recorded) } else { recorded };
            let (source, target, marker): (&dyn FileStore, &dyn FileStore, serde_json::Value) = match to {
                "s3" if root_marker_matches(&recorded, &bucket) => {
                    if recorded != bucket {
                        write_marker(&data_root, &bucket).await?;
                    }
                    println!("The files are already in {}.", spoken(&bucket));
                    return Ok(true);
                }
                "s3" if recorded["store"] == "local" => (&local, &s3, bucket),
                "local" if recorded["store"] == "local" => {
                    println!("The files are already in the data directory.");
                    return Ok(true);
                }
                "local" if root_marker_matches(&recorded, &bucket) => (&s3, &local, describe(None)),
                _ => bail!(
                    "The files are in {}, which is not {}. files-migrate moves files between the data directory and the bucket the settings name.",
                    spoken(&recorded),
                    spoken(&bucket)
                ),
            };
            let summary = migrate(&data_root, source, target, &marker).await?;
            println!(
                "Moved {} files ({} bytes) of {} Deployments to {}, each read back with the same SHA-256. Start the Kernel with {}.",
                summary.files,
                summary.bytes,
                summary.deployments,
                spoken(&marker),
                if to == "s3" { "the same S3 settings" } else { "no KONAE_S3_BUCKET" }
            );
            Ok(true)
        }
        Some("files-reconcile") => {
            let dry_run = match args.get(1..).unwrap_or_default() {
                [] => false,
                [flag] if flag == "--dry-run" => true,
                _ => bail!("{}", reconcile_usage()),
            };
            let _stopped = hold_while_stopped(&data_root, "files-reconcile")?;
            let storage = crate::app_recovery::StorageConfig::from_env()?;
            let _state =
                if storage.is_some() { Some(recover_files_command(&data_root, installation).await?) } else { None };
            let files = Files::from_env(&data_root).await?;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as u64;
            let summary = reconcile(&data_root, files.store.as_ref(), now, dry_run).await?;
            println!(
                "{} {} files no index names from {}; kept {} younger than an hour and {} without Konae ownership metadata.",
                if dry_run { "Would remove" } else { "Removed" },
                summary.removed,
                files.store.kind(),
                summary.kept_recent,
                summary.kept_unowned
            );
            if summary.left_to_sweep > 0 {
                println!(
                    "Left {} files to the bucket's sweep, which removes each one after no version or restore point names it.",
                    summary.left_to_sweep
                );
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cfg(any(test, feature = "testing"))]
pub async fn read_all(store: &dyn FileStore, deployment: &str, file: &str) -> Result<Option<Vec<u8>>> {
    let Some(mut blob) = store.get(deployment, file, None).await? else { return Ok(None) };
    let mut bytes = Vec::with_capacity(blob.length as usize);
    blob.reader.read_to_end(&mut bytes).await?;
    Ok(Some(bytes))
}

#[cfg(test)]
mod paused_reads_tests;
#[cfg(test)]
pub mod tests;
