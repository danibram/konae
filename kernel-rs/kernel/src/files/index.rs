use super::*;
use std::{collections::{HashMap, VecDeque}, sync::{Mutex, OnceLock}, time::SystemTime};

pub const MAX_FILES: usize = 10_000;
pub const TOO_MANY_FILES: &str = "This deployment has reached its limit of 10,000 files. Delete files before uploading more.";

const INDEX_CACHE_ENTRIES: usize = 32;
const INDEX_CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct IndexVersion {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed_seconds: i64,
    #[cfg(unix)]
    changed_nanoseconds: i64,
}

#[cfg(unix)]
fn index_version(metadata: &std::fs::Metadata) -> Option<IndexVersion> {
    use std::os::unix::fs::MetadataExt;
    Some(IndexVersion {
        len: metadata.len(),
        modified: metadata.modified().ok()?,
        device: metadata.dev(),
        inode: metadata.ino(),
        changed_seconds: metadata.ctime(),
        changed_nanoseconds: metadata.ctime_nsec(),
    })
}

#[cfg(not(unix))]
fn index_version(_: &std::fs::Metadata) -> Option<IndexVersion> {
    None
}

struct CachedIndex {
    version: IndexVersion,
    files: HashMap<String, Value>,
    bytes: usize,
    #[cfg(test)]
    hits: usize,
}

#[derive(Default)]
struct IndexCache {
    entries: HashMap<PathBuf, CachedIndex>,
    recent: VecDeque<PathBuf>,
    bytes: usize,
}

static INDEX_CACHE: OnceLock<Mutex<IndexCache>> = OnceLock::new();

fn cache() -> &'static Mutex<IndexCache> {
    INDEX_CACHE.get_or_init(Default::default)
}

fn touch(recent: &mut VecDeque<PathBuf>, path: &Path) {
    recent.retain(|entry| entry != path);
    recent.push_back(path.to_owned());
}

fn cached_file(path: &Path, version: IndexVersion, id: &str) -> Option<Option<Value>> {
    let mut cache = cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = cache.entries.get_mut(path)?;
    if entry.version != version { return None; }
    let result = entry.files.get(id).cloned();
    #[cfg(test)]
    { entry.hits += 1; }
    touch(&mut cache.recent, path);
    Some(result)
}

fn cache_index(path: &Path, version: IndexVersion, files: HashMap<String, Value>, bytes: usize) {
    let mut cache = cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(old) = cache.entries.remove(path) { cache.bytes = cache.bytes.saturating_sub(old.bytes); }
    cache.recent.retain(|entry| entry != path);
    cache.bytes = cache.bytes.saturating_add(bytes);
    cache.entries.insert(path.to_owned(), CachedIndex { version, files, bytes, #[cfg(test)] hits: 0 });
    cache.recent.push_back(path.to_owned());
    while cache.entries.len() > INDEX_CACHE_ENTRIES || cache.bytes > INDEX_CACHE_BYTES {
        let Some(oldest) = cache.recent.pop_front() else { break };
        if let Some(old) = cache.entries.remove(&oldest) { cache.bytes = cache.bytes.saturating_sub(old.bytes); }
    }
}

fn invalidate_file_index_path(path: &Path) {
    let mut cache = cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(old) = cache.entries.remove(path) { cache.bytes = cache.bytes.saturating_sub(old.bytes); }
    cache.recent.retain(|entry| entry != path);
}

pub(crate) fn invalidate_file_index(directory: &Path) {
    invalidate_file_index_path(&directory.join("index.json"));
}

pub(crate) fn invalidate_file_indexes(data_root: &Path) {
    let mut cache = cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let removed = cache.entries.keys().filter(|path| path.starts_with(data_root)).cloned().collect::<Vec<_>>();
    for path in removed {
        if let Some(old) = cache.entries.remove(&path) { cache.bytes = cache.bytes.saturating_sub(old.bytes); }
        cache.recent.retain(|entry| entry != &path);
    }
}

pub async fn list_files(State(state): State<AppState>, headers: HeaderMap) -> Response {
    list_files_in(&state, &headers, None).await
}

pub(crate) async fn list_files_in(state: &AppState, headers: &HeaderMap, folder: Option<&str>) -> Response {
    let Some(deployment) = deployment_for(state, headers).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    if let Err(refused) = modules::require_on(&deployment.modules, "files") { return refusal_error(&refused); }
    let actor = match authenticate_deployment(state, &deployment, headers).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let reader = FileReader::session(actor.as_ref());
    if let Err(response) = reader.admit(&deployment) {
        return response.into_response();
    }
    if folder.is_some_and(|value| !valid_folder(value)) {
        return error(StatusCode::BAD_REQUEST, INVALID_FOLDER);
    }
    let _index = match lock_published_index(state, &deployment.id).await {
        Ok(guard) => guard,
        Err(failure) => return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string()),
    };
    let actor_id = actor.as_ref().map(|user| user.user_id.as_str());
    let directory = crate::layout::files(&state.data_root, &deployment.id);
    let files = match read_file_index(&directory).await {
        Ok(files) => files,
        Err(response) => return response,
    };
    let candidates = files
        .into_iter()
        .filter(|file| folder.is_none_or(|value| file["folder"].as_str().unwrap_or("") == value))
        .filter(|file| file.get(super::FILE_DESTINATION).is_some() || reader.can_read(&deployment, file))
        .collect();
    let files = super::destinations::filter_readable(&state, &deployment, actor_id, candidates).await;
    let visible = files.iter()
        .map(|file| file_view(&deployment, file, actor_id))
        .collect::<Vec<_>>();
    Json(json!({"result": visible})).into_response()
}

pub(super) async fn lock_published_index(
    state: &AppState, app_id: &str,
) -> anyhow::Result<Option<NamedLockGuard>> {
    if !state.app_recovery.protects(app_id) {
        return Ok(None);
    }
    let guard = crate::named_lock(state, app_id, false).await;
    state.app_recovery.ensure_available(app_id)?;
    Ok(Some(guard))
}

pub(super) async fn find_file_metadata(state: &AppState, deployment: &str, id: &str) -> anyhow::Result<Option<Value>> {
    if !valid_file_id(id) {
        return Ok(None);
    }
    let path = crate::layout::files(&state.data_root, deployment).join("index.json");
    let mut file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(failure) => return Err(failure.into()),
    };
    let version = file.metadata().await.ok().and_then(|metadata| index_version(&metadata));
    if let Some(version) = version {
        if let Some(file) = cached_file(&path, version, id) { return Ok(file); }
    }
    let mut bytes = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut file, &mut bytes).await?;
    let rows = serde_json::from_slice::<Vec<Value>>(&bytes)?;
    let Some(version) = version.filter(|_| bytes.len() <= INDEX_CACHE_BYTES) else {
        return Ok(rows.into_iter().find(|row| row["id"].as_str() == Some(id)));
    };
    let mut files = HashMap::with_capacity(rows.len());
    for row in rows {
        if let Some(row_id) = row["id"].as_str() {
            files.entry(row_id.to_owned()).or_insert(row);
        }
    }
    let found = files.get(id).cloned();
    cache_index(&path, version, files, bytes.len());
    Ok(found)
}

#[cfg(test)]
fn cached_hits(path: &Path) -> usize {
    cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).entries.get(path).map_or(0, |entry| entry.hits)
}

pub(super) async fn read_file_index(directory: &Path) -> Result<Vec<Value>, Response> {
    match tokio::fs::read(directory.join("index.json")).await {
        Ok(bytes) => serde_json::from_slice::<Vec<Value>>(&bytes)
            .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "File index is invalid.")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())),
    }
}

pub(super) struct WritableFileIndex<'a> {
    state: &'a AppState,
    app: &'a str,
    directory: PathBuf,
    pub(super) files: Vec<Value>,
    _guard: NamedLockGuard,
}

impl<'a> WritableFileIndex<'a> {
    pub(super) async fn open(state: &'a AppState, deployment: &'a Deployment) -> Result<Self, Response> {
        let guard = database_lock(state, &deployment.id).await;
        Self::open_locked(state, deployment, guard).await
    }

    pub(super) async fn open_locked(state: &'a AppState, deployment: &'a Deployment, guard: NamedLockGuard) -> Result<Self, Response> {
        let app = &deployment.id;
        reconcile_ftps_uploads(state, deployment).await
            .map_err(|failure| error(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string()))?;
        let directory = crate::layout::files(&state.data_root, app);
        let files = read_file_index(&directory).await?;
        Ok(Self { state, app, directory, files, _guard: guard })
    }

    pub(super) async fn check_room(&self, size: u64) -> Result<(), Response> {
        check_file_room(self.state, self.app, &self.files, size).await.map_err(FileRoomError::into_response)
    }

    pub(super) async fn sync(&self) -> Result<(), Response> {
        async {
            tokio::fs::File::open(self.directory.join("index.json")).await?.sync_all().await?;
            tokio::fs::File::open(&self.directory).await?.sync_all().await
        }.await.map_err(|failure| error(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string()))
    }

    pub(super) async fn publish(self) -> Result<(), Response> {
        let index = serde_json::to_vec_pretty(&self.files)
            .map_err(|failure| error(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string()))?;
        write_atomic(&self.directory.join("index.json"), &index).await
            .map_err(|failure| error(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string()))?;
        invalidate_file_index(&self.directory);
        if let Err(failure) = self.sync().await {
            self.state.app_recovery.mark_unavailable(self.app);
            return Err(failure);
        }
        self.state.app_recovery.publish_app_cut(&self.state.data_root, self.app, self.state.files.store.as_ref()).await
            .map_err(|failure| error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string()))
    }
}

pub(crate) async fn apply_placement_folders(
    state: &AppState, app: &str, paths: &std::collections::BTreeMap<String, String>,
) -> anyhow::Result<usize> {
    let deployment = state.deployments.read().await.values().find(|value| value.id == app)
        .cloned().ok_or_else(|| anyhow::anyhow!("Deployment does not exist."))?;
    let mut index = WritableFileIndex::open(state, &deployment).await
        .map_err(|response| anyhow::anyhow!("Opening the Files index returned HTTP {}.", response.status()))?;
    let mut changed = 0;
    for file in &mut index.files {
        let Some(path) = file["id"].as_str().and_then(|id| paths.get(id)) else { continue; };
        let (folder, _) = path.rsplit_once('/').ok_or_else(|| anyhow::anyhow!("File path lacks a folder."))?;
        if file["folder"].as_str() != Some(folder) {
            file["folder"] = json!(folder);
            changed += 1;
        }
    }
    if changed > 0 {
        index.publish().await.map_err(|response| anyhow::anyhow!("Publishing the file index returned HTTP {}.", response.status()))?;
    }
    Ok(changed)
}

#[derive(Debug)]
pub(super) enum FileRoomError {
    Inventory(String),
    Quota(String),
    Count,
}

impl std::fmt::Display for FileRoomError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Inventory(message) | Self::Quota(message) => message,
            Self::Count => TOO_MANY_FILES,
        })
    }
}

impl std::error::Error for FileRoomError {}

impl FileRoomError {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Inventory(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Quota(_) | Self::Count => StatusCode::PAYLOAD_TOO_LARGE,
        };
        error(status, &self.to_string())
    }
}

pub(super) async fn check_file_room(
    state: &AppState,
    app: &str,
    files: &[Value],
    size: u64,
) -> Result<(), FileRoomError> {
    let root = state.data_root.clone();
    let app = app.to_owned();
    let references = tokio::task::spawn_blocking(move || crate::modules::blob_references(&root, &app))
        .await
        .map_err(|failure| FileRoomError::Inventory(failure.to_string()))?
        .map_err(|failure| FileRoomError::Inventory(failure.to_string()))?;
    let used = references.iter().fold(0u64, |total, reference| total.saturating_add(reference.size));
    if used.saturating_add(size) > state.files.limits.quota_bytes {
        return Err(FileRoomError::Quota(state.files.limits.quota_reached()));
    }
    if files.len() >= MAX_FILES {
        return Err(FileRoomError::Count);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[tokio::test]
    async fn hot_metadata_reads_use_the_cached_index() {
        let root = std::env::temp_dir().join(format!("konae-file-index-hot-{}", Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let id = Uuid::new_v4().to_string();
        let directory = crate::layout::files(&root, "app");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(directory.join("index.json"), json!([{"id":id,"name":"warm","size":4}]).to_string()).await.unwrap();
        assert_eq!(find_file_metadata(&state, "app", &id).await.unwrap().unwrap()["name"], "warm");
        let path = directory.join("index.json");
        assert_eq!(cached_hits(&path), 0);
        assert_eq!(find_file_metadata(&state, "app", &id).await.unwrap().unwrap()["name"], "warm");
        assert_eq!(cached_hits(&path), usize::from(cfg!(unix)));
        let absent = Uuid::new_v4().to_string();
        assert!(find_file_metadata(&state, "app", &absent).await.unwrap().is_none());
        assert_eq!(cached_hits(&path), 2 * usize::from(cfg!(unix)));
        invalidate_file_index(&directory);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn index_invalidation_reloads_changed_metadata_for_the_same_id() {
        let root = std::env::temp_dir().join(format!("konae-file-index-invalidate-{}", Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let id = Uuid::new_v4().to_string();
        let directory = crate::layout::files(&root, "app");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        let path = directory.join("index.json");
        tokio::fs::write(&path, json!([{"id":id,"name":"old","visibility":"private"}]).to_string()).await.unwrap();
        assert_eq!(find_file_metadata(&state, "app", &id).await.unwrap().unwrap()["visibility"], "private");
        tokio::fs::write(&path, json!([{"id":id,"name":"new","visibility":"public"}]).to_string()).await.unwrap();
        invalidate_file_index(&directory);
        let changed = find_file_metadata(&state, "app", &id).await.unwrap().unwrap();
        assert_eq!(changed["name"], "new");
        assert_eq!(changed["visibility"], "public");
        invalidate_file_index(&directory);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn restore_invalidation_reloads_an_index_under_the_same_data_root() {
        let root = std::env::temp_dir().join(format!("konae-file-index-restore-{}", Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let id = Uuid::new_v4().to_string();
        let directory = crate::layout::files(&root, "app");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        let path = directory.join("index.json");
        tokio::fs::write(&path, json!([{"id":id,"name":"before restore"}]).to_string()).await.unwrap();
        assert_eq!(find_file_metadata(&state, "app", &id).await.unwrap().unwrap()["name"], "before restore");

        tokio::fs::write(&path, json!([{"id":id,"name":"restored"}]).to_string()).await.unwrap();
        invalidate_file_indexes(&root);
        assert_eq!(find_file_metadata(&state, "app", &id).await.unwrap().unwrap()["name"], "restored");

        invalidate_file_index(&directory);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn atomic_replacement_with_the_same_length_and_mtime_reloads_acl_metadata() {
        let root = std::env::temp_dir().join(format!("konae-file-index-atomic-{}", Uuid::new_v4()));
        let (state, _) = crate::tests::login_test_state(&root, "private").await;
        let deployment = state.deployments.read().await.values().next().cloned().unwrap();
        let id = Uuid::new_v4().to_string();
        let directory = crate::layout::files(&root, &deployment.id);
        tokio::fs::create_dir_all(&directory).await.unwrap();
        let path = directory.join("index.json");
        let old = json!([{"id":id,"name":"same","ownerId":"alice","visibility":"public"}]);
        let new = json!([{"id":id,"name":"sam","ownerId":"bobby","visibility":"private"}]);
        let old_bytes = serde_json::to_vec(&old).unwrap();
        let new_bytes = serde_json::to_vec(&new).unwrap();
        assert_eq!(old_bytes.len(), new_bytes.len());
        tokio::fs::write(&path, old_bytes).await.unwrap();
        let before = tokio::fs::metadata(&path).await.unwrap();
        let cached = find_file_metadata(&state, &deployment.id, &id).await.unwrap().unwrap();
        assert_eq!(cached["ownerId"], "alice");
        assert!(file_readable(&deployment, &cached, Some("alice")));

        let staged = directory.join("index.replacement");
        tokio::fs::write(&staged, new_bytes).await.unwrap();
        let modified = before.modified().unwrap();
        std::fs::File::open(&staged).unwrap().set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
        tokio::fs::rename(&staged, &path).await.unwrap();
        let after = tokio::fs::metadata(&path).await.unwrap();
        assert_eq!(before.len(), after.len());
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
        use std::os::unix::fs::MetadataExt;
        assert_ne!((before.dev(), before.ino()), (after.dev(), after.ino()));

        let replaced = find_file_metadata(&state, &deployment.id, &id).await.unwrap().unwrap();
        assert_eq!(replaced["ownerId"], "bobby");
        assert_eq!(replaced["visibility"], "private");
        assert!(!file_readable(&deployment, &replaced, Some("alice")));
        assert!(file_readable(&deployment, &replaced, Some("bobby")));
        invalidate_file_index(&directory);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "manual benchmark, run with --release and --nocapture"]
    async fn bench_file_index_lookup_at_capacity() {
        let root = std::env::temp_dir().join(format!("konae-file-index-10k-{}", Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let directory = crate::layout::files(&root, "app");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        let rows = (0..MAX_FILES).map(|number| json!({
            "id": format!("00000000-0000-4000-8000-{number:012x}"),
            "name": format!("file-{number}"),
            "size": number + 1,
            "ownerId": "owner",
            "visibility": "private",
        })).collect::<Vec<_>>();
        let id = rows.last().unwrap()["id"].as_str().unwrap().to_owned();
        tokio::fs::write(directory.join("index.json"), serde_json::to_vec(&rows).unwrap()).await.unwrap();

        let mut cold = Vec::with_capacity(15);
        for _ in 0..15 {
            invalidate_file_index(&directory);
            let started = Instant::now();
            assert!(find_file_metadata(&state, "app", &id).await.unwrap().is_some());
            cold.push(started.elapsed());
        }
        let mut hot = Vec::with_capacity(200);
        for _ in 0..200 {
            let started = Instant::now();
            assert!(find_file_metadata(&state, "app", &id).await.unwrap().is_some());
            hot.push(started.elapsed());
        }
        cold.sort_unstable();
        hot.sort_unstable();
        eprintln!("file index with {MAX_FILES} rows, median lookup without index cache {} us, with cache {} us", cold[cold.len() / 2].as_micros(), hot[hot.len() / 2].as_micros());
        invalidate_file_index(&directory);
        let _ = tokio::fs::remove_dir_all(root).await;
    }
}
