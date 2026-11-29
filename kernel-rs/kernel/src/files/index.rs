use super::*;
use std::{collections::{HashMap, VecDeque}, sync::{Mutex, OnceLock}, time::SystemTime};

pub const MAX_FILES: usize = 10_000;
pub const TOO_MANY_FILES: &str = "This deployment has reached its limit of 10,000 files. Delete files before uploading more.";

const INDEX_CACHE_ENTRIES: usize = 32;
const INDEX_CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct IndexVersion { len: u64, modified: Option<SystemTime> }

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

fn cache_index(path: &Path, version: IndexVersion, files: Vec<Value>, bytes: usize) {
    if bytes > INDEX_CACHE_BYTES {
        invalidate_file_index_path(path);
        return;
    }
    let mut cache = cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(old) = cache.entries.remove(path) { cache.bytes = cache.bytes.saturating_sub(old.bytes); }
    cache.recent.retain(|entry| entry != path);
    cache.bytes = cache.bytes.saturating_add(bytes);
    let mut by_id = HashMap::new();
    for file in files {
        if let Some(id) = file["id"].as_str() {
            by_id.entry(id.to_owned()).or_insert(file);
        }
    }
    let files = by_id;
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

/// Drops the cached metadata for a Deployment after its index changes.
pub(crate) fn invalidate_file_index(directory: &Path) {
    invalidate_file_index_path(&directory.join("index.json"));
}

/// Drops cached indexes below a data root after a full restore replaces it.
pub(crate) fn invalidate_file_indexes(data_root: &Path) {
    let mut cache = cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let removed = cache.entries.keys().filter(|path| path.starts_with(data_root)).cloned().collect::<Vec<_>>();
    for path in removed {
        if let Some(old) = cache.entries.remove(&path) { cache.bytes = cache.bytes.saturating_sub(old.bytes); }
        cache.recent.retain(|entry| entry != &path);
    }
}

pub async fn list_files(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(deployment) = deployment_for(&state, &headers).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    if let Err(refused) = modules::require_on(&deployment.modules, "files") { return refusal_error(&refused); }
    let actor = match authenticate_deployment(&state, &deployment, &headers).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    if is_private(&deployment) && actor.is_none() {
        return error(StatusCode::UNAUTHORIZED, "authentication-required");
    }
    let _index = match lock_published_index(&state, &deployment.id).await {
        Ok(guard) => guard,
        Err(response) => return response,
    };
    let actor_id = actor.as_ref().map(|user| user.user_id.as_str());
    let directory = crate::layout::files(&state.data_root, &deployment.id);
    let files = match read_file_index(&directory).await {
        Ok(files) => files,
        Err(response) => return response,
    };
    let visible = files
        .iter()
        .filter(|file| file_readable(&deployment, file, actor_id))
        .map(|file| file_view(&deployment, file, actor_id))
        .collect::<Vec<_>>();
    Json(json!({"result": visible})).into_response()
}

pub(crate) async fn lock_published_index(
    state: &AppState, app_id: &str,
) -> Result<Option<NamedLockGuard>, Response> {
    if !state.app_recovery.protects(app_id) {
        return Ok(None);
    }
    let guard = crate::named_lock(state, app_id, false).await;
    state.app_recovery.ensure_available(app_id)
        .map_err(|failure| error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string()))?;
    Ok(Some(guard))
}

/// Finds indexed metadata for one ID. Read routes treat a missing or invalid
/// index like a missing file.
pub async fn find_file_metadata(state: &AppState, deployment: &str, id: &str) -> Option<Value> {
    if !valid_file_id(id) {
        return None;
    }
    let path = crate::layout::files(&state.data_root, deployment).join("index.json");
    let metadata = tokio::fs::metadata(&path).await.ok()?;
    let version = IndexVersion { len: metadata.len(), modified: metadata.modified().ok() };
    if let Some(file) = cached_file(&path, version, id) { return file; }
    let bytes = tokio::fs::read(&path).await.ok()?;
    let files = serde_json::from_slice::<Vec<Value>>(&bytes).ok()?;
    let found = files.iter().find(|file| file["id"].as_str() == Some(id)).cloned();
    cache_index(&path, version, files, bytes.len());
    found
}

#[cfg(test)]
fn cached_hits(path: &Path) -> usize {
    cache().lock().unwrap_or_else(|poisoned| poisoned.into_inner()).entries.get(path).map_or(0, |entry| entry.hits)
}

/// Reads the index under the Deployment's lock. A missing index is an empty one.
pub(super) async fn read_file_index(directory: &Path) -> Result<Vec<Value>, Response> {
    match tokio::fs::read(directory.join("index.json")).await {
        Ok(bytes) => serde_json::from_slice::<Vec<Value>>(&bytes)
            .map_err(|_| error(StatusCode::INTERNAL_SERVER_ERROR, "File index is invalid.")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())),
    }
}

/// The refusal when one more file of `size` bytes would not fit.
pub(super) async fn file_room(state: &AppState, app: &str, files: &[Value], size: u64) -> Option<Response> {
    let root = state.data_root.clone();
    let app = app.to_owned();
    let inventory = tokio::task::spawn_blocking(move || crate::modules::blob_references(&root, &app)).await;
    let used = match inventory {
        Ok(Ok(references)) => references.iter().fold(0u64, |total, reference| total.saturating_add(reference.size)),
        Ok(Err(failure)) => return Some(error(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string())),
        Err(failure) => return Some(error(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string())),
    };
    if used.saturating_add(size) > state.files.limits.quota_bytes {
        return Some(error(StatusCode::PAYLOAD_TOO_LARGE, &state.files.limits.quota_reached()));
    }
    if files.len() >= MAX_FILES {
        return Some(error(StatusCode::PAYLOAD_TOO_LARGE, TOO_MANY_FILES));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hot_metadata_reads_use_the_cached_index() {
        let root = std::env::temp_dir().join(format!("konae-file-index-hot-{}", Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let id = Uuid::new_v4().to_string();
        let directory = crate::layout::files(&root, "app");
        tokio::fs::create_dir_all(&directory).await.unwrap();
        tokio::fs::write(directory.join("index.json"), json!([{"id":id,"name":"warm","size":4}]).to_string()).await.unwrap();
        assert_eq!(find_file_metadata(&state, "app", &id).await.unwrap()["name"], "warm");
        let path = directory.join("index.json");
        assert_eq!(cached_hits(&path), 0);
        assert_eq!(find_file_metadata(&state, "app", &id).await.unwrap()["name"], "warm");
        assert_eq!(cached_hits(&path), 1);
        let absent = Uuid::new_v4().to_string();
        assert!(find_file_metadata(&state, "app", &absent).await.is_none());
        assert_eq!(cached_hits(&path), 2);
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
        assert_eq!(find_file_metadata(&state, "app", &id).await.unwrap()["visibility"], "private");
        tokio::fs::write(&path, json!([{"id":id,"name":"new","visibility":"public"}]).to_string()).await.unwrap();
        invalidate_file_index(&directory);
        let changed = find_file_metadata(&state, "app", &id).await.unwrap();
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
        assert_eq!(find_file_metadata(&state, "app", &id).await.unwrap()["name"], "before restore");

        tokio::fs::write(&path, json!([{"id":id,"name":"restored"}]).to_string()).await.unwrap();
        invalidate_file_indexes(&root);
        assert_eq!(find_file_metadata(&state, "app", &id).await.unwrap()["name"], "restored");

        invalidate_file_index(&directory);
        let _ = tokio::fs::remove_dir_all(root).await;
    }
}
