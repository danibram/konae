
use std::{
    future::Future,
    ops::Range,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

mod migration;
mod s3;
pub(crate) use migration::convert_files;
pub use migration::{Migrated, migrate};
pub use s3::{S3Settings, S3Store, s3_client};

const MIB: u64 = 1024 * 1024;
pub const DEFAULT_QUOTA_BYTES: u64 = 20 * MIB;
pub const DEFAULT_FILE_MAX_BYTES: u64 = 2 * MIB;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The bytes of one stored file, or of one range of them.
pub struct Blob {
    /// The bytes `reader` yields.
    pub length: u64,
    pub reader: Pin<Box<dyn AsyncRead + Send>>,
}

/// The bytes of a Deployment's files. Every method names the Deployment, so a
/// store never derives one Deployment's keys from another's.
pub trait FileStore: Send + Sync {
    fn kind(&self) -> &'static str;
    /// Stores the bytes of `source`, a local file, as `file`. A reader sees
    /// either the whole file or nothing.
    fn put<'a>(&'a self, deployment: &'a str, file: &'a str, source: &'a Path) -> BoxFuture<'a, Result<()>>;
    /// The file's bytes, or the `range` of them. Returns `None` for a missing file.
    fn get<'a>(&'a self, deployment: &'a str, file: &'a str, range: Option<Range<u64>>) -> BoxFuture<'a, Result<Option<Blob>>>;
    fn get_for_copy<'a>(&'a self, deployment: &'a str, file: &'a str) -> BoxFuture<'a, Result<Option<(Blob, Option<String>)>>> {
        Box::pin(async move { Ok(self.get(deployment, file, None).await?.map(|blob| (blob, None))) })
    }
    fn confirms_version<'a>(&'a self, _deployment: &'a str, _file: &'a str, _version: &'a str, _size: u64) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
    /// Removes the file. Removing a file that is not there succeeds.
    fn delete<'a>(&'a self, deployment: &'a str, file: &'a str) -> BoxFuture<'a, Result<()>>;
    fn list<'a>(&'a self, deployment: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move { Ok(self.objects(deployment).await?.into_iter().map(|object| object.id).collect()) })
    }
    fn objects<'a>(&'a self, deployment: &'a str) -> BoxFuture<'a, Result<Vec<StoredObject>>>;
    fn deployments(&self) -> BoxFuture<'_, Result<Vec<String>>>;
    fn owns_object<'a>(&'a self, _deployment: &'a str, _file: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

/// One file a store holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredObject {
    pub id: String,
    /// The number of bytes the store lists for this object.
    pub size: u64,
    /// Milliseconds since the epoch when the bytes were written, when the store says.
    pub modified_ms: Option<u64>,
}

/// The bytes sit beside the index in the app's `data/files/`.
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

    /// Receives one upload beside its final path and publishes it by rename.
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
        let (staged, output) = UploadBody::receive(directory, file, body, expected_size, expected_sha256).await?;
        output.sync_all().await?;
        drop(output);
        tokio::fs::rename(staged.path(), &target).await?;
        let directory = directory.to_owned();
        tokio::task::spawn_blocking(move || std::fs::File::open(directory)?.sync_all()).await??;
        Ok(())
    }
}

pub(crate) struct UploadBody(PathBuf);

impl UploadBody {
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) async fn receive(
        directory: &Path,
        file: &str,
        body: axum::body::Body,
        expected_size: u64,
        expected_sha256: &str,
    ) -> Result<(Self, tokio::fs::File)> {
        use futures_util::StreamExt;
        use sha2::Digest;

        tokio::fs::create_dir_all(directory).await?;
        let path = directory.join(format!(".{file}.blob.upload-{}", uuid::Uuid::new_v4()));
        let mut output = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await?;
        let staged = Self(path);
        let mut stream = body.into_data_stream();
        let mut hasher = sha2::Sha256::new();
        let mut size = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            size = size.saturating_add(chunk.len() as u64);
            ensure!(size <= expected_size, "Upload size or SHA-256 mismatch.");
            hasher.update(&chunk);
            output.write_all(&chunk).await?;
        }
        ensure!(
            size == expected_size && hex::encode(hasher.finalize()) == expected_sha256,
            "Upload size or SHA-256 mismatch."
        );
        Ok((staged, output))
    }
}

impl Drop for UploadBody {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl FileStore for LocalFolder {
    fn kind(&self) -> &'static str {
        "local"
    }

    fn put<'a>(&'a self, deployment: &'a str, file: &'a str, source: &'a Path) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let target = self.path(deployment, file);
            let directory = target.parent().context("A file has no folder.")?;
            tokio::fs::create_dir_all(directory).await?;
            let temp = directory.join(format!(".{file}.blob.tmp-{}", uuid::Uuid::new_v4()));
            let copied = async {
                tokio::fs::copy(source, &temp).await?;
                tokio::fs::File::open(&temp).await?.sync_all().await?;
                tokio::fs::rename(&temp, &target).await
            }
            .await;
            if copied.is_err() {
                let _ = tokio::fs::remove_file(&temp).await;
            }
            Ok(copied?)
        })
    }

    fn get<'a>(&'a self, deployment: &'a str, file: &'a str, range: Option<Range<u64>>) -> BoxFuture<'a, Result<Option<Blob>>> {
        Box::pin(async move {
            let mut handle = match tokio::fs::File::open(self.path(deployment, file)).await {
                Ok(handle) => handle,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let size = handle.metadata().await?.len();
            let range = range.unwrap_or(0..size);
            ensure!(range.start <= range.end && range.end <= size, "The range lies outside the file.");
            handle.seek(std::io::SeekFrom::Start(range.start)).await?;
            let length = range.end - range.start;
            Ok(Some(Blob { length, reader: Box::pin(handle.take(length)) }))
        })
    }

    fn delete<'a>(&'a self, deployment: &'a str, file: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            match tokio::fs::remove_file(self.path(deployment, file)).await {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
                _ => Ok(()),
            }
        })
    }

    fn objects<'a>(&'a self, deployment: &'a str) -> BoxFuture<'a, Result<Vec<StoredObject>>> {
        Box::pin(async move {
            let mut objects = Vec::new();
            let mut entries = match tokio::fs::read_dir(crate::layout::files(&self.root, deployment)).await {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(objects),
                Err(error) => return Err(error.into()),
            };
            while let Some(entry) = entries.next_entry().await? {
                if let Some(id) = entry.file_name().to_str().and_then(|name| name.strip_suffix(".blob")) {
                    if crate::files::valid_file_id(id) {
                        let metadata = entry.metadata().await?;
                        let modified_ms = metadata
                            .modified()
                            .ok()
                            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|elapsed| elapsed.as_millis() as u64);
                        objects.push(StoredObject { id: id.to_owned(), size: metadata.len(), modified_ms });
                    }
                }
            }
            objects.sort_by(|a, b| a.id.cmp(&b.id));
            Ok(objects)
        })
    }

    fn deployments(&self) -> BoxFuture<'_, Result<Vec<String>>> {
        Box::pin(async move {
            let mut ids = Vec::new();
            let mut entries = match tokio::fs::read_dir(crate::layout::apps(&self.root)).await {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(ids),
                Err(error) => return Err(error.into()),
            };
            while let Some(entry) = entries.next_entry().await? {
                if entry.file_type().await?.is_dir() {
                    if let Some(name) = entry.file_name().to_str() {
                        ids.push(name.to_owned());
                    }
                }
            }
            ids.sort();
            Ok(ids)
        })
    }
}

pub type Vars<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Reads one setting from the environment, trimmed. An empty value counts as unset.
pub fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|value| value.trim().to_owned()).filter(|value| !value.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileLimits {
    pub quota_bytes: u64,
    pub max_file_bytes: u64,
}

impl Default for FileLimits {
    fn default() -> Self {
        Self { quota_bytes: DEFAULT_QUOTA_BYTES, max_file_bytes: DEFAULT_FILE_MAX_BYTES }
    }
}

impl FileLimits {
    /// Reads `KONAE_FILES_QUOTA_BYTES` and `KONAE_FILE_MAX_BYTES`.
    pub fn from_env() -> Result<Self> {
        Self::parse(
            std::env::var("KONAE_FILES_QUOTA_BYTES").ok().as_deref(),
            std::env::var("KONAE_FILE_MAX_BYTES").ok().as_deref(),
        )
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
            quota_bytes: number("KONAE_FILES_QUOTA_BYTES", quota, DEFAULT_QUOTA_BYTES)?,
            max_file_bytes: number("KONAE_FILE_MAX_BYTES", max_file, DEFAULT_FILE_MAX_BYTES)?,
        };
        ensure!(
            limits.max_file_bytes <= limits.quota_bytes,
            "KONAE_FILE_MAX_BYTES ({}) is larger than KONAE_FILES_QUOTA_BYTES ({}), so no file that size could be stored.",
            human_bytes(limits.max_file_bytes),
            human_bytes(limits.quota_bytes)
        );
        Ok(limits)
    }

    pub fn quota(&self) -> String {
        human_bytes(self.quota_bytes)
    }

    pub fn max_file(&self) -> String {
        human_bytes(self.max_file_bytes)
    }

    /// The refusal for an upload past the quota.
    pub fn quota_reached(&self) -> String {
        format!("This deployment has reached its {} file quota.", self.quota())
    }

    /// The refusal for an empty file or one past the per-file cap.
    pub fn file_size_refused(&self) -> String {
        format!("Files must be between 1 byte and {}.", self.max_file())
    }
}

/// `20 MiB`, `64 KiB` or `1500 bytes`: the unit that writes the number exactly.
pub fn human_bytes(bytes: u64) -> String {
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB && bytes % GIB == 0 {
        format!("{} GiB", bytes / GIB)
    } else if bytes >= MIB && bytes % MIB == 0 {
        format!("{} MiB", bytes / MIB)
    } else if bytes >= 1024 && bytes % 1024 == 0 {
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

/// One Deployment's files for code that runs on a blocking thread, such as
/// the package capture and import, which read and write archives with
/// `std::io`. Calls from inside `spawn_blocking` only.
pub struct BlockingFiles {
    store: Arc<dyn FileStore>,
    deployment: String,
    handle: tokio::runtime::Handle,
}

impl BlockingFiles {
    /// Takes the current runtime, so call it before `spawn_blocking`.
    pub fn new(store: Arc<dyn FileStore>, deployment: &str) -> Self {
        Self { store, deployment: deployment.to_owned(), handle: tokio::runtime::Handle::current() }
    }

    /// The file's length and a reader over its bytes, or `None`.
    pub fn open(&self, file: &str) -> Result<Option<(u64, impl std::io::Read + use<>)>> {
        let blob = self.handle.block_on(self.store.get(&self.deployment, file, None))?;
        Ok(blob.map(|blob| (blob.length, tokio_util::io::SyncIoBridge::new_with_handle(blob.reader, self.handle.clone()))))
    }

    pub fn put(&self, file: &str, source: &Path) -> Result<()> {
        self.handle.block_on(self.store.put(&self.deployment, file, source))
    }
}


/// The file in the data directory that says which store holds the bytes.
pub const MARKER_FILE: &str = "files-store.json";
const ORPHAN_GRACE_MS: u64 = 60 * 60 * 1000;

pub(crate) fn describe(settings: Option<&S3Settings>) -> serde_json::Value {
    match settings {
        None => serde_json::json!({"store": "local"}),
        Some(s3) => serde_json::json!({"store": "s3", "endpoint": s3.endpoint, "bucket": s3.bucket}),
    }
}

pub(crate) fn spoken(recorded: &serde_json::Value) -> String {
    match recorded["store"].as_str() {
        Some("s3") => format!(
            "s3://{} at {}",
            recorded["bucket"].as_str().unwrap_or("?"),
            recorded["endpoint"].as_str().unwrap_or("?")
        ),
        _ => "the data directory".into(),
    }
}

pub(crate) async fn read_marker(data_root: &Path) -> Result<Option<serde_json::Value>> {
    match tokio::fs::read(data_root.join(MARKER_FILE)).await {
        Ok(bytes) => {
            let marker: serde_json::Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("{MARKER_FILE} is not valid JSON."))?;
            Ok(Some(marker))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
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
    if local_bytes_remain(data_root).await? { return Ok(false); }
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
    /// The store and limits the environment names, checked against the store
    /// `files-store.json` records. A Kernel never starts on a store that does
    /// not hold its files.
    pub async fn from_env(data_root: &Path) -> Result<Self> {
        Self::open(data_root, FileLimits::from_env()?, configured_s3()?).await
    }

    pub async fn open(data_root: &Path, limits: FileLimits, settings: Option<S3Settings>) -> Result<Self> {
        Self::open_with_namespace(data_root, limits, settings, String::new()).await
    }

    pub(crate) async fn conversion_source(data_root: &Path, target: &S3Settings) -> Result<Self> {
        let limits = FileLimits::from_env()?;
        let recorded = read_marker(data_root).await?.unwrap_or_else(|| describe(None));
        let wanted = describe(Some(target));
        let settings = if root_marker_matches(&recorded, &wanted) || legacy_marker_matches(&recorded, &wanted) {
            Some(target.clone())
        } else {
            S3Settings::from_env()?
        };
        if let Some(source) = settings.as_ref().filter(|source| legacy_marker_matches(&recorded, &describe(Some(source)))) {
            let store = S3Store::with_prefix(source.clone(), "files/".into());
            return Ok(Self::new(Arc::new(store), limits));
        }
        Self::open(data_root, limits, settings).await
    }

    async fn open_with_namespace(
        data_root: &Path,
        limits: FileLimits,
        settings: Option<S3Settings>,
        namespace: String,
    ) -> Result<Self> {
        let wanted = describe(settings.as_ref());
        match read_marker(data_root).await? {
            Some(recorded) if root_marker_matches(&recorded, &wanted) => {
                if recorded != wanted {
                    write_marker(data_root, &wanted).await?;
                }
            }
            Some(recorded) if legacy_marker_matches(&recorded, &wanted) => {
                let store = S3Store::with_prefix(settings.clone().context("Legacy S3 marker has no configured bucket.")?, namespace.clone());
                let legacy = S3Store::with_prefix(store.settings.clone(), format!("{namespace}files/"));
                for deployment in LocalFolder::new(data_root).deployments().await? {
                    let Some(files) = indexed_files(data_root, &deployment).await? else { continue };
                    for (id, size) in files {
                        let blob = store.get(&deployment, &id, None).await?
                            .with_context(|| format!("Indexed file {id} of Deployment {deployment} is not verified at the new S3 key. Run files-migrate --to s3 while the old bucket is configured."))?;
                        ensure!(blob.length == size, "Indexed file {id} of Deployment {deployment} has {} bytes at the new S3 key, expected {size}. Run files-migrate --to s3 while the old bucket is configured.", blob.length);
                        if let Some(old) = legacy.get(&deployment, &id, None).await? {
                            let (_, new_digest) = blob_digest(blob).await?;
                            let (_, old_digest) = blob_digest(old).await?;
                            ensure!(new_digest == old_digest, "Indexed file {id} of Deployment {deployment} differs between the old and new S3 keys. Run files-migrate --to s3 while the old bucket is configured.");
                        } else {
                            ensure!(store.owns_object(&deployment, &id).await?, "Indexed file {id} of Deployment {deployment} has no ownership metadata at the new S3 key. Run files-migrate --to s3 while the old bucket is configured.");
                        }
                    }
                }
                write_marker(data_root, &wanted).await?;
            }
            Some(recorded) if recorded["store"] == "local" && settings.is_some() && local_files_empty(data_root).await? => {
                write_marker(data_root, &wanted).await?;
            }
            Some(recorded) => {
                let command = match (recorded["store"].as_str(), settings.is_some()) {
                    (Some("s3"), false) => format!("Set the S3 settings it was started with again, or run {} files-migrate --to local with them set.", crate::program()),
                    (Some("s3"), true) => format!(
                        "Set the S3 settings it was started with again. To move the files to this bucket, stop the Kernel, run {program} files-migrate --to local with the settings it was started with, then {program} files-migrate --to s3 with these.",
                        program = crate::program()
                    ),
                    _ => format!("Stop the Kernel and run {} files-migrate --to s3 with these settings first.", crate::program()),
                };
                bail!("The files of this installation are in {}, but the settings name {}. {command}", spoken(&recorded), spoken(&wanted));
            }
            None => {
                if settings.is_some() && local_bytes_remain(data_root).await? {
                    bail!("The settings name {}, but the files of this installation are in the data directory. Stop the Kernel and run {} files-migrate --to s3 first.", spoken(&wanted), crate::program());
                }
                write_marker(data_root, &wanted).await?;
            }
        }
        let store: Arc<dyn FileStore> = match settings {
            Some(settings) => Arc::new(S3Store::with_prefix(settings, namespace)),
            None => Arc::new(LocalFolder::new(data_root)),
        };
        Ok(Self::new(store, limits))
    }
}

fn same_s3_bucket(recorded: &serde_json::Value, wanted: &serde_json::Value) -> bool {
    recorded["store"] == "s3" && wanted["store"] == "s3"
        && recorded["endpoint"] == wanted["endpoint"]
        && recorded["bucket"] == wanted["bucket"]
}

fn root_marker_matches(recorded: &serde_json::Value, wanted: &serde_json::Value) -> bool {
    recorded == wanted || (recorded["prefix"] == "" && same_s3_bucket(recorded, wanted))
}

fn legacy_marker_matches(recorded: &serde_json::Value, wanted: &serde_json::Value) -> bool {
    recorded["prefix"] == "files/" && same_s3_bucket(recorded, wanted)
}

/// The IDs and sizes a Deployment's index names, or none without an index.
pub async fn indexed_files(data_root: &Path, deployment: &str) -> Result<Option<Vec<(String, u64)>>> {
    let path = crate::layout::files(&data_root, &deployment).join("index.json");
    let references = crate::modules::blob_references(data_root, deployment)?;
    match tokio::fs::metadata(&path).await {
        Ok(_) => Ok(Some(references.into_iter().map(|reference| (reference.id, reference.size)).collect())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && references.is_empty() => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Some(references.into_iter().map(|reference| (reference.id, reference.size)).collect())),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn file_index_references_in(directory: &Path) -> Result<Vec<(String, u64)>> {
    let path = directory.join("index.json");
    let mut references = match std::fs::read(&path) {
        Ok(bytes) => parse_indexed_files(&bytes, &path)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    let database = directory.parent().map(|parent| parent.join("database.sqlite"));
    if let Some(database) = database.filter(|path| path.is_file()) {
        let connection = rusqlite::Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let has_journal: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='__konae_ftps_uploads')",
            [],
            |row| row.get(0),
        )?;
        if has_journal {
            let mut statement = connection.prepare("SELECT file_id,metadata_json FROM __konae_ftps_uploads WHERE state='pending'")?;
            let pending = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (id, metadata) in pending {
                if references.iter().any(|(existing, _)| existing == &id) { continue; }
                let metadata: serde_json::Value = serde_json::from_str(&metadata)?;
                let size = metadata["size"].as_u64().context("Pending FTPS receipt has no size.")?;
                references.push((id, size));
            }
        }
    }
    Ok(references)
}

pub(crate) fn parse_indexed_files(bytes: &[u8], path: &Path) -> Result<Vec<(String, u64)>> {
    anyhow::ensure!(crate::modules::object_inventory("files") == Some("file-index"), "The Files module has no registered blob reference inventory.");
    let index: Vec<serde_json::Value> = serde_json::from_slice(bytes).with_context(|| format!("{} is not valid JSON.", path.display()))?;
    index
        .iter()
        .map(|file| {
            let id = file["id"].as_str().filter(|id| crate::files::valid_file_id(id)).with_context(|| format!("{} names an invalid file id.", path.display()))?;
            Ok((id.to_owned(), file["size"].as_u64().unwrap_or(0)))
        })
        .collect::<Result<Vec<_>>>()
}

/// Removes every file the store holds for a Deployment whose folder is gone.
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

/// Copies `blob` into `target`, returning its length and SHA-256.
pub async fn save_blob(mut blob: Blob, target: &Path) -> Result<(u64, String)> {
    use tokio::io::AsyncWriteExt;
    let mut output = tokio::fs::File::create(target).await?;
    let mut hasher = sha2::Sha256::default();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut length = 0u64;
    loop {
        let read = blob.reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        ensure!(length.saturating_add(read as u64) <= blob.length, "The file store sent more bytes than declared.");
        sha2::Digest::update(&mut hasher, &buffer[..read]);
        output.write_all(&buffer[..read]).await?;
        length += read as u64;
    }
    output.sync_all().await?;
    Ok((length, hex::encode(sha2::Digest::finalize(hasher))))
}

pub(crate) async fn blob_digest(mut blob: Blob) -> Result<(u64, String)> {
    let mut hasher = sha2::Sha256::default();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut length = 0u64;
    loop {
        let read = blob.reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        sha2::Digest::update(&mut hasher, &buffer[..read]);
        length += read as u64;
    }
    Ok((length, hex::encode(sha2::Digest::finalize(hasher))))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub removed: usize,
    pub kept_recent: usize,
    pub kept_unowned: usize,
}

/// Removes owned files no readable index names after an hour. App folders and
/// the installation storage catalog prove which app prefixes belong here.
pub async fn reconcile(data_root: &Path, store: &dyn FileStore, now_ms: u64, dry_run: bool) -> Result<Reconciled> {
    let mut summary = Reconciled::default();
    let mut owned: std::collections::HashSet<_> = LocalFolder::new(data_root).deployments().await?
        .into_iter().filter(|id| crate::runtime::valid_app_id(id)).collect();
    if crate::installation::database::path(data_root).try_exists()? {
        owned.extend(crate::app_recovery::storage::list_apps(data_root)?);
    }
    for deployment in store.deployments().await? {
        if !owned.contains(&deployment) {
            continue;
        }
        let indexed_files = indexed_files(data_root, &deployment).await?;
        if !crate::layout::files(data_root, &deployment).join("index.json").try_exists()? && crate::layout::folder(data_root, &deployment).exists() {
            anyhow::bail!("Deployment {deployment} has no readable Files index. Nothing was deleted.");
        }
        let indexed: std::collections::HashSet<String> = indexed_files.unwrap_or_default()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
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
            if !dry_run {
                store.delete(&deployment, &object.id).await?;
            }
            summary.removed += 1;
        }
    }
    Ok(summary)
}

/// A running Kernel holds an exclusive lock on this file in its data
/// directory for as long as it serves, so an operator command that must not
/// race uploads can tell it is running.
pub const KERNEL_LOCK_FILE: &str = "kernel.lock";

fn lock_file(data_root: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(data_root)?;
    let path = data_root.join(KERNEL_LOCK_FILE);
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("Could not open {}.", path.display()))
}

/// The lock a serving Kernel holds. A second Kernel on the same data
/// directory, or one started while `files-migrate` runs, refuses to start.
pub fn hold_kernel_lock(data_root: &Path) -> Result<std::fs::File> {
    let file = lock_file(data_root)?;
    match file.try_lock() {
        Ok(()) => {
            crate::copies::check_activation(data_root)?;
            Ok(file)
        },
        Err(std::fs::TryLockError::WouldBlock) => bail!(
            "Another Kernel or a files command is using {}. Stop it before starting this Kernel.",
            data_root.display()
        ),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Cooperating commands hold a shared flock on the data directory while writing.
pub fn external_operation(root: &Path) -> Result<std::fs::File> {
    std::fs::create_dir_all(root)?;
    let volume = std::fs::File::open(root)?;
    volume.lock_shared()?;
    Ok(volume)
}

#[derive(Debug)]
pub struct StoppedVolume {
    _kernel: std::fs::File,
    _volume: std::fs::File,
}

/// Takes the Kernel's lock for an operator command, so the command refuses
/// while a Kernel serves and a Kernel cannot start while the command runs.
pub fn hold_while_stopped(data_root: &Path, command: &str) -> Result<StoppedVolume> {
    let file = lock_file(data_root)?;
    match file.try_lock() {
        Ok(()) => {
            let volume = std::fs::File::open(data_root)?;
            volume.try_lock().with_context(|| format!("An operator command is using the volume. Retry {command} after it exits."))?;
            Ok(StoppedVolume { _kernel: file, _volume: volume })
        }
        Err(std::fs::TryLockError::WouldBlock) => bail!(
            "A Kernel is running on {}. Stop it before {command}, so no upload lands while the command reads the files.",
            data_root.display()
        ),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

fn migrate_usage() -> String {
    format!("Usage: {} files-migrate --to s3|local", crate::program())
}

fn reconcile_usage() -> String {
    format!("Usage: {} files-reconcile [--dry-run]", crate::program())
}

/// `files-migrate` and `files-reconcile`. Both read `KONAE_DATA_DIR` and
/// the `KONAE_S3_*` settings.
async fn recover_files_command(root: &Path, installation: &crate::installation::Installation) -> Result<crate::AppState> {
    let startup = crate::Startup::from_env()?;
    let state = crate::state_from_env(&startup, installation.clone(), &crate::operator::mail_key(root)?, Vec::new(), None).await?.0;
    state.app_recovery.verify_available("installation").await?;
    for id in crate::app_recovery::storage::list_apps(root)? {
        state.app_recovery.verify_available(&id).await?;
    }
    Ok(state)
}

pub async fn operator_command(installation: &crate::installation::Installation) -> Result<bool> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let data_root = PathBuf::from(std::env::var("KONAE_DATA_DIR").unwrap_or_else(|_| "/data".into()));
    match args.first().map(String::as_str) {
        Some("files-migrate") => {
            let to = match args.get(1..).unwrap_or_default() {
                [flag, to] if flag == "--to" && (to == "s3" || to == "local") => to.as_str(),
                _ => bail!("{}", migrate_usage()),
            };
            let _stopped = hold_while_stopped(&data_root, "files-migrate")?;
            let storage = crate::app_recovery::StorageConfig::from_env()?;
            ensure!(storage.is_none() || to == "s3", "Installation S3 storage keeps its live files in its bucket. Export app folders to carry local files elsewhere.");
            let settings = configured_s3()?.context("files-migrate needs the S3 settings of the bucket, in both directions.")?;
            let recorded = read_marker(&data_root).await?.unwrap_or_else(|| describe(None));
            let bucket = describe(Some(&settings));
            let legacy_transition = to == "s3" && legacy_marker_matches(&recorded, &bucket);
            let recovery = if storage.as_ref().is_some_and(|config| !config.bootstrap) && !legacy_transition {
                Some(recover_files_command(&data_root, installation).await?)
            } else { None };
            let local = LocalFolder::new(&data_root);
            let s3 = S3Store::new(settings.clone());
            if legacy_transition {
                convert_files(&data_root, &s3, &settings).await?;
                println!("Verified indexed files in {}.", spoken(&bucket));
                return Ok(true);
            }
            let recorded = if recovery.is_some() {
                read_marker(&data_root).await?.unwrap_or(recorded)
            } else {
                recorded
            };
            let (source, target, marker): (&dyn FileStore, &dyn FileStore, serde_json::Value) = match to {
                "s3" if root_marker_matches(&recorded, &bucket) => {
                    if recorded != bucket { write_marker(&data_root, &bucket).await?; }
                    println!("The files are already in {}.", spoken(&bucket));
                    return Ok(true);
                }
                "s3" if recorded["store"] == "local" => (&local, &s3, bucket),
                "local" if recorded["store"] == "local" => {
                    println!("The files are already in the data directory.");
                    return Ok(true);
                }
                "local" if root_marker_matches(&recorded, &bucket) => (&s3, &local, describe(None)),
                _ => bail!("The files are in {}, which is not {}. files-migrate moves files between the data directory and the bucket the settings name.", spoken(&recorded), spoken(&bucket)),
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
            let _state = if storage.is_some() {
                Some(recover_files_command(&data_root, installation).await?)
            } else { None };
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
pub mod tests;
