use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::layout;
use crate::refusal::{Refusal, refuse};

mod encodings;
#[cfg(test)]
mod tests;

pub(crate) use encodings::{EncodingError, decode_files, document_encodings, encode_file};
pub use encodings::{Files, SourceEncoding, SourceEncodings, decode, decode_document};

type ManifestPin = (&'static str, fn(&mut Value, Option<&str>) -> Result<()>);
pub(crate) const SEARCH: ManifestPin =
    (crate::app_data::search::FILE, |manifest, source| pin_json(manifest, crate::app_data::search::MANIFEST, source));
pub(crate) const FILE_INTAKE: ManifestPin =
    (crate::file_intake::DECLARATION_FILE, |manifest, source| pin_json(manifest, "fileIntake", source));
pub(crate) const FTPS_DESTINATIONS: ManifestPin =
    (crate::ftps_declaration::DECLARATION_FILE, crate::ftps_declaration::pin_declaration);

fn pin_json(manifest: &mut Value, key: &str, source: Option<&str>) -> Result<()> {
    if let Some(source) = source {
        manifest[key] = serde_json::from_str(source)?;
    } else if let Some(object) = manifest.as_object_mut() {
        object.remove(key);
    }
    Ok(())
}

pub const MAX_FILES: usize = 1_000;
pub const MAX_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_PATH_BYTES: usize = 240;

pub fn holds(path: &str) -> bool {
    path.len() <= MAX_PATH_BYTES
        && !path.starts_with(char::is_whitespace)
        && !path.ends_with(char::is_whitespace)
        && !path.chars().any(char::is_control)
        && !path.contains('\\')
        && path.split('/').all(source_entry)
}

pub(crate) fn source_entry(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && name != "node_modules"
}

pub fn check<'a>(files: impl IntoIterator<Item = (&'a str, usize)>) -> Result<(), Refusal> {
    let mut files: Vec<(&str, usize)> = files.into_iter().collect();
    files.sort_by(|a, b| a.0.cmp(b.0));
    if files.len() > MAX_FILES {
        return Err(refuse(
            "sources.file-count",
            format!("app/ holds {} files. A project's sources hold at most {MAX_FILES} files.", files.len()),
        ));
    }
    if let Some((path, _)) = files.iter().find(|(path, _)| !holds(path)) {
        return Err(refuse(
            "sources.path-invalid",
            format!(
                "The sources cannot hold the path {}. A path inside app/ is at most {MAX_PATH_BYTES} bytes, with no control character, no space at either end, no backslash, no empty part, and no part that starts with a dot or is node_modules.",
                serde_json::to_string(path).unwrap_or_default()
            ),
        ));
    }
    let total: usize = files.iter().map(|(_, bytes)| bytes).sum();
    if total > MAX_BYTES {
        return Err(refuse(
            "sources.size",
            format!(
                "app/ holds {}. A project's sources hold at most 20 MiB. {}",
                crate::size::bytes_rounded_up(total as u64),
                crate::size::describe_three_largest_files(files)
            ),
        ));
    }
    Ok(())
}

pub fn check_files(files: &Files) -> Result<(), Refusal> {
    check(files.iter().map(|(path, bytes)| (path.as_str(), bytes.len())))
}

pub fn normalize_document(source: &Value) -> Result<Value> {
    let mut normalized = source.clone();
    let manifest = normalized["manifest"].as_object_mut().context("The sources' manifest must be an object.")?;
    manifest.remove("runtime");
    manifest.remove("fileAccess");
    let directories = normalized["directories"]
        .as_array()
        .context("Invalid project directories. Send each app/ directory path once.")?;
    let directory_names = directories
        .iter()
        .map(|value| value.as_str().context("Invalid project directories. Send each app/ directory path once."))
        .collect::<Result<Vec<_>>>()?;
    normalized["directories"] = json!(canonical_directories(directory_names)?);
    if normalized["encodings"].as_object().is_some_and(Map::is_empty) {
        normalized.as_object_mut().unwrap().remove("encodings");
    }
    Ok(normalized)
}

pub fn manifest_without_runtime(manifest: &Value) -> Value {
    let mut normalized = manifest.clone();
    if let Some(object) = normalized.as_object_mut() {
        object.remove("runtime");
        object.remove("fileAccess");
    }
    normalized
}

struct PendingWrite {
    operation: crate::copies::Pending,
    installed: InstalledSources,
    settings_path: PathBuf,
    settings_before: Vec<u8>,
    record_path: PathBuf,
    record_before: Option<Vec<u8>>,
}

impl PendingWrite {
    async fn commit(self) -> Result<()> {
        self.installed.finish().await;
        self.operation.finish()
    }

    async fn rollback(self) -> Result<()> {
        let mut failures = Vec::new();
        if let Err(error) = crate::write_optional(&self.settings_path, Some(&self.settings_before)).await {
            failures.push(format!("konae.json: {error:#}"));
        }
        if let Err(error) = crate::write_optional(&self.record_path, self.record_before.as_deref()).await {
            failures.push(format!(".konae/deployment.json: {error:#}"));
        }
        if let Err(error) = self.installed.restore_previous().await {
            failures.push(format!("app/: {error:#}"));
        }
        if failures.is_empty() { self.operation.finish() } else { anyhow::bail!("{}", failures.join("; ")) }
    }

    async fn confirm(self, result: Result<()>) -> Result<()> {
        match result {
            Ok(()) => self.commit().await,
            Err(error) => {
                if let Err(restore) = self.rollback().await {
                    anyhow::bail!("Saving sources failed: {error}. Restoring the saved sources failed: {restore:#}");
                }
                Err(error)
            }
        }
    }
}

pub async fn write_with_confirmation(
    root: &Path,
    id: &str,
    source: &Value,
    confirm: impl Future<Output = Result<()>>,
) -> Result<()> {
    let source = normalize_document(source)?;
    let files = decode_document(&source)?;
    let name = source["name"].as_str().context("Source name is missing.")?.to_owned();
    let slug = source["slug"].as_str().context("Source slug is missing.")?.to_owned();
    let mut settings = crate::Settings::read(root, id)?;
    settings.source_encodings = document_encodings(&source)?;
    settings.saved_source_digest = Some(digest_files(&files));
    let settings_path = layout::settings(root, id);
    let settings_before = tokio::fs::read(&settings_path).await?;
    let record_path = layout::record(root, id);
    let record_before = crate::optional_file(tokio::fs::read(&record_path).await)?;
    let mut record = match record_before.as_deref() {
        Some(bytes) => Some(
            crate::Installed::deserialize(&mut serde_json::Deserializer::from_slice(bytes))
                .context("The installed Deployment record is malformed.")?,
        ),
        None => None,
    };
    if let Some(record) = record.as_mut() {
        let snapshot = capture_released_state(root, id, &settings, record)?;
        record.released = Some(snapshot.clone());
        settings.released = Some(snapshot);
    }
    let record = record.as_ref().map(serde_json::to_vec_pretty).transpose()?;
    if let Some(visibility) = source["manifest"]["visibility"].as_str() {
        settings.visibility = visibility.to_owned();
    }
    settings.check_draft_access()?;
    let directories: Vec<String> = serde_json::from_value(source["directories"].clone())?;
    let staged = stage_release(root, id, &files, directories.iter().map(String::as_str)).await?;
    let operation = match crate::copies::Pending::begin(root, id, "saving app sources, settings and their revision") {
        Ok(operation) => operation,
        Err(error) => {
            staged.discard().await;
            return Err(error);
        }
    };
    let installed = match staged.swap().await {
        Ok(installed) => installed,
        Err(error) => {
            if layout::sources(root, id).exists() {
                operation.finish()?;
            }
            return Err(error);
        }
    };
    let pending = PendingWrite { operation, installed, settings_path, settings_before, record_path, record_before };
    settings.name = name;
    settings.slug = slug;
    settings.updated_at = source["updatedAt"].as_u64().unwrap_or(settings.updated_at);
    settings.directories = directories;
    let mut manifest = source["manifest"].clone();
    if let Some(object) = manifest.as_object_mut() {
        object.remove("visibility");
        object.remove("runtime");
    }
    settings.manifest = manifest;
    let result = async {
        if let Some(record) = record {
            crate::write_atomic(&pending.record_path, &record).await?;
        }
        settings.write(root).await?;
        confirm.await
    }
    .await;
    pending.confirm(result).await
}

pub async fn write(root: &Path, id: &str, source: &Value) -> Result<()> {
    write_with_confirmation(root, id, source, std::future::ready(Ok(()))).await
}

pub async fn materialize_version(
    root: &Path,
    id: &str,
    source: Option<&Value>,
    settings: &crate::Settings,
    installed: Option<&crate::Installed>,
) -> Result<()> {
    anyhow::ensure!(crate::runtime::valid_app_id(id) && settings.id == id, "Invalid source version app ID.");
    let staged = if let Some(source) = source {
        anyhow::ensure!(source["id"] == id, "Source version belongs to another app.");
        let source = normalize_document(source)?;
        let files = decode_document(&source)?;
        check_files(&files)?;
        let directories: Vec<String> = serde_json::from_value(source["directories"].clone())?;
        for directory in &directories {
            anyhow::ensure!(holds(directory), "Invalid source directory.");
        }
        Some(stage_release(root, id, &files, directories.iter().map(String::as_str)).await?)
    } else {
        None
    };
    tokio::fs::create_dir_all(layout::private(root, id)).await?;
    if let Some(staged) = staged {
        staged.swap().await?.finish().await;
    } else if tokio::fs::try_exists(layout::sources(root, id)).await? {
        tokio::fs::remove_dir_all(layout::sources(root, id)).await?;
    }
    settings.write(root).await?;
    let record = installed.map(serde_json::to_vec_pretty).transpose()?;
    crate::write_optional(&layout::record(root, id), record.as_deref()).await?;
    Ok(())
}

fn canonical_directories<'a>(directories: impl IntoIterator<Item = &'a str>) -> Result<Vec<String>> {
    let mut values = Vec::new();
    for directory in directories {
        anyhow::ensure!(crate::safe_relative_path(directory), "{directory} is not a path inside app/.");
        values.push(directory.to_owned());
    }
    values.sort();
    values.dedup();
    Ok(values)
}

pub(crate) fn database_schema(root: &Path, id: &str) -> Result<String> {
    let path = layout::database(root, id);
    if !path.is_file() {
        return Ok(String::new());
    }
    let connection = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut statement = connection.prepare(&format!("SELECT type, sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT GLOB 'sqlite_*' AND lower(name) NOT IN ({}) AND lower(name) NOT GLOB '__konae_fts_*' ORDER BY CASE type WHEN 'table' THEN 0 WHEN 'index' THEN 1 WHEN 'view' THEN 2 WHEN 'trigger' THEN 3 ELSE 4 END, name", crate::modules::reserved_sql_names()))?;
    let statements = statement
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|(kind, sql)| idempotent_schema_statement(&kind, &sql))
        .collect::<Result<Vec<_>>>()?;
    Ok(if statements.is_empty() { String::new() } else { format!("{};\n", statements.join(";\n")) })
}

fn idempotent_schema_statement(kind: &str, sql: &str) -> Result<String> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        if !bytes[start].is_ascii_alphanumeric() && bytes[start] != b'_' {
            start += 1;
            continue;
        }
        let mut end = start + 1;
        while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
            end += 1;
        }
        tokens.push((start, end, sql[start..end].to_ascii_uppercase()));
        start = end;
    }
    anyhow::ensure!(
        tokens.first().is_some_and(|(_, _, word)| word == "CREATE"),
        "The installed database contains an unsupported {kind} declaration."
    );
    let mut index = 1;
    if tokens.get(index).is_some_and(|(_, _, word)| word == "TEMP" || word == "TEMPORARY") {
        index += 1;
    }
    if kind == "table" && tokens.get(index).is_some_and(|(_, _, word)| word == "VIRTUAL") {
        index += 1;
    }
    if kind == "index" && tokens.get(index).is_some_and(|(_, _, word)| word == "UNIQUE") {
        index += 1;
    }
    let expected = match kind {
        "table" => "TABLE",
        "index" => "INDEX",
        "view" => "VIEW",
        "trigger" => "TRIGGER",
        _ => anyhow::bail!("The installed database contains an unsupported {kind} declaration."),
    };
    let (_, end, actual) =
        tokens.get(index).context("The installed database contains an incomplete schema declaration.")?;
    anyhow::ensure!(actual == expected, "The installed database contains an unsupported {kind} declaration.");
    let suffix = sql.get(*end..).context("The installed database schema is not UTF-8.")?;
    anyhow::ensure!(
        !suffix.trim_start().to_ascii_uppercase().starts_with("IF NOT EXISTS"),
        "The installed database schema unexpectedly retains IF NOT EXISTS."
    );
    Ok(format!("{} IF NOT EXISTS{}", &sql[..*end], suffix))
}

pub(crate) fn capture_released_state(
    root: &Path,
    id: &str,
    settings: &crate::Settings,
    installed: &crate::Installed,
) -> Result<crate::ReleasedSettings> {
    let mut snapshot = installed.released.clone().or_else(|| settings.released.clone()).unwrap_or_else(|| {
        let mut manifest = settings.manifest.clone();
        if let Some(object) = manifest.as_object_mut() {
            object.remove("runtime");
        }
        crate::ReleasedSettings {
            name: settings.name.clone(),
            slug: settings.slug.clone(),
            visibility: settings.visibility.clone(),
            signup_policy: settings.signup_policy.clone(),
            sign_in_methods: settings.sign_in_methods.clone(),
            contact_email: settings.contact_email.clone(),
            manifest,
            actions: installed.actions.clone(),
            schema_sql: String::new(),
            schema_transforms: None,
            server: None,
            source_digest: installed.source_digest.clone(),
            artifact_digest: None,
            released_at: installed.released_at,
        }
    });
    if snapshot.actions.is_empty() {
        snapshot.actions = installed.actions.clone();
    }
    if snapshot.schema_sql.trim().is_empty() {
        let actual = database_schema(root, id)?;
        if !actual.trim().is_empty() {
            snapshot.schema_sql = actual;
        }
    }
    if snapshot.source_digest.is_none() {
        snapshot.source_digest = installed.source_digest.clone();
    }
    if snapshot.released_at.is_none() {
        snapshot.released_at = installed.released_at;
    }
    if snapshot.artifact_digest.is_none() {
        let dist = layout::dist(root, id);
        if dist.is_dir() {
            snapshot.artifact_digest = Some(crate::folder::version_of(&crate::folder::read_dist(&dist)?));
        }
    }
    snapshot.manifest = manifest_without_runtime(&snapshot.manifest);
    Ok(snapshot)
}

pub(crate) struct StagedRelease {
    app: PathBuf,
    staged: PathBuf,
    retired: PathBuf,
    legacy_metadata: PathBuf,
}

pub(crate) struct InstalledSources {
    paths: StagedRelease,
    had_sources: bool,
    legacy_backup: Option<PathBuf>,
}

pub(crate) async fn stage_release<'a>(
    root: &Path,
    id: &str,
    files: &Files,
    directories: impl IntoIterator<Item = &'a str>,
) -> Result<StagedRelease> {
    let private = layout::private(root, id);
    let staged = private.join(format!("app-{}", Uuid::new_v4().simple()));
    if let Err(error_value) = stage(&staged, files, directories).await {
        let _ = tokio::fs::remove_dir_all(&staged).await;
        return Err(error_value);
    }
    let nonce = Uuid::new_v4().simple().to_string();
    let retired = private.join(format!("app-retired-{nonce}"));
    Ok(StagedRelease { app: layout::sources(root, id), staged, retired, legacy_metadata: private.join("sources.json") })
}

impl StagedRelease {
    pub(crate) async fn swap(self) -> Result<InstalledSources> {
        let had_sources = match crate::rename_existing(&self.app, &self.retired).await {
            Ok(had_sources) => had_sources,
            Err(error) => {
                self.discard().await;
                return Err(error.into());
            }
        };
        if let Err(error) = tokio::fs::rename(&self.staged, &self.app).await {
            if had_sources {
                tokio::fs::rename(&self.retired, &self.app).await.with_context(|| {
                    format!("Installing sources failed: {error}. Could not put back {}", self.app.display())
                })?;
            }
            self.discard().await;
            return Err(error.into());
        }
        let mut installed = InstalledSources { paths: self, had_sources, legacy_backup: None };
        let backup = installed.paths.retired.with_extension("sources.json");
        match tokio::fs::rename(&installed.paths.legacy_metadata, &backup).await {
            Ok(()) => installed.legacy_backup = Some(backup),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                installed
                    .restore_previous()
                    .await
                    .with_context(|| format!("Retiring legacy source metadata failed: {error}"))?;
                return Err(error.into());
            }
        }
        Ok(installed)
    }

    pub(crate) async fn discard(self) {
        let _ = tokio::fs::remove_dir_all(&self.staged).await;
    }
}

impl InstalledSources {
    pub(crate) async fn put_back(self) -> bool {
        self.restore_previous()
            .await
            .inspect_err(|error| eprintln!("Could not restore the sources after a failed release: {error:#}"))
            .is_ok()
    }

    async fn restore_previous(self) -> Result<()> {
        let paths = self.paths;
        tokio::fs::rename(&paths.app, &paths.staged)
            .await
            .with_context(|| format!("Could not move the failed sources out of {}", paths.app.display()))?;
        if self.had_sources {
            tokio::fs::rename(&paths.retired, &paths.app)
                .await
                .with_context(|| format!("Could not put back {}", paths.app.display()))?;
        }
        if let Some(backup) = self.legacy_backup {
            tokio::fs::rename(backup, &paths.legacy_metadata)
                .await
                .context("Could not put back legacy source metadata.")?;
        }
        paths.discard().await;
        Ok(())
    }

    pub(crate) async fn finish(self) {
        let _ = tokio::fs::remove_dir_all(&self.paths.retired).await;
        if let Some(backup) = self.legacy_backup {
            let _ = tokio::fs::remove_file(backup).await;
        }
    }
}

async fn stage<'a>(staged: &Path, files: &Files, directories: impl IntoIterator<Item = &'a str>) -> Result<()> {
    tokio::fs::create_dir_all(staged).await?;
    for directory in directories {
        tokio::fs::create_dir_all(staged.join(directory)).await?;
    }
    for (path, bytes) in files {
        anyhow::ensure!(crate::safe_relative_path(path), "{path} is not a path inside app/.");
        let target = staged.join(path);
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&target, bytes).await?;
    }
    Ok(())
}

pub(crate) fn digest_files(files: &Files) -> String {
    digest(files.iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice())))
}

pub fn digest<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> String {
    use sha2::Digest;
    let sorted: std::collections::BTreeMap<&str, &[u8]> = files.into_iter().collect();
    let mut hasher = sha2::Sha256::new();
    for (path, bytes) in sorted {
        hasher.update(path.as_bytes());
        hasher.update([0]);
        hasher.update(bytes.len().to_string().as_bytes());
        hasher.update([0]);
        hasher.update(bytes);
    }
    hex::encode(hasher.finalize())
}

#[derive(Default)]
struct SourceInventory {
    files: Vec<(String, PathBuf)>,
    empty_directories: Vec<String>,
}

async fn walk(app: &Path) -> Result<SourceInventory> {
    let mut inventory = SourceInventory::default();
    let mut pending = vec![app.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let mut entries = tokio::fs::read_dir(&directory)
            .await
            .with_context(|| format!("{} is not readable.", directory.display()))?;
        let mut empty = true;
        while let Some(entry) = entries.next_entry().await? {
            empty = false;
            if !source_entry(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let kind = entry.file_type().await?;
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                let relative = path
                    .strip_prefix(app)?
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                inventory.files.push((relative, path));
            }
        }
        if empty && directory != app {
            inventory.empty_directories.push(directory.strip_prefix(app)?.to_string_lossy().into_owned());
        }
    }
    Ok(inventory)
}

pub async fn digest_folder(app: &Path) -> Result<String> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for (relative, path) in walk(app).await?.files {
        files.push((relative, tokio::fs::read(path).await?));
    }
    Ok(digest(files.iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice()))))
}

pub async fn read(root: &Path, id: &str) -> Result<Option<Value>> {
    let app = layout::sources(root, id);
    if !tokio::fs::try_exists(&app).await? {
        return Ok(None);
    }
    let settings = crate::Settings::read(root, id)?;
    let legacy = read_legacy_metadata(root, id).await?;
    let mut files = Map::new();
    let mut encodings = Map::new();
    let inventory = walk(&app).await?;
    for (relative, path) in inventory.files {
        let bytes = tokio::fs::read(path).await.with_context(|| format!("app/{relative} is not readable."))?;
        let (contents, binary) = encode_file(bytes, settings.source_encodings.contains_key(&relative));
        if binary {
            encodings.insert(relative.clone(), Value::String("base64".into()));
        }
        files.insert(relative, Value::String(contents));
    }
    let mut metadata = source_metadata(id, &settings, legacy.as_ref())?;
    metadata.directories.extend(inventory.empty_directories);
    metadata.directories.sort();
    metadata.directories.dedup();
    let mut source = serde_json::to_value(metadata)?;
    source["files"] = Value::Object(files);
    if !encodings.is_empty() {
        source["encodings"] = Value::Object(encodings);
    }
    Ok(Some(normalize_document(&source)?))
}

const PURPOSE_READ_BYTES: u64 = 64 * 1024;

async fn read_encoded_purpose(root: &Path, id: &str) -> String {
    use tokio::io::AsyncReadExt;
    let Ok(file) = tokio::fs::File::open(layout::sources(root, id).join("index.html")).await else {
        return String::new();
    };
    let mut head = Vec::new();
    if file.take(PURPOSE_READ_BYTES).read_to_end(&mut head).await.is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&head);
    const MARK: &str = "data-purpose=\"";
    text.find(MARK)
        .map(|at| &text[at + MARK.len()..])
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_default()
        .to_owned()
}

pub async fn read_metadata(root: &Path, id: &str) -> Result<Option<Value>> {
    if !tokio::fs::try_exists(layout::sources(root, id)).await? {
        return Ok(None);
    }
    let settings = crate::Settings::read(root, id)?;
    let legacy = read_legacy_metadata(root, id).await?;
    let mut metadata = serde_json::to_value(source_metadata(id, &settings, legacy.as_ref())?)?;
    if let Some(digest) = settings.saved_source_digest {
        metadata["sourceDigest"] = Value::String(digest);
    }
    metadata["purpose"] = Value::String(read_encoded_purpose(root, id).await);
    Ok(Some(metadata))
}

async fn read_legacy_metadata(root: &Path, id: &str) -> Result<Option<Value>> {
    let path = layout::private(root, id).join("sources.json");
    crate::optional_file(tokio::fs::read(path).await)?
        .map(|bytes| serde_json::from_slice(&bytes).context("Saved source metadata is malformed."))
        .transpose()
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SourceMetadata<'a> {
    id: &'a str,
    name: &'a str,
    slug: &'a str,
    manifest: Value,
    directories: Vec<String>,
    updated_at: u64,
}

fn source_metadata<'a>(
    id: &'a str,
    settings: &'a crate::Settings,
    legacy: Option<&'a Value>,
) -> Result<SourceMetadata<'a>> {
    let mut manifest = settings.manifest.clone();
    if let Some(object) = manifest.as_object_mut() {
        object.insert("visibility".into(), Value::String(settings.visibility.clone()));
    }
    let mut directory_names = settings.directories.iter().map(String::as_str).collect::<Vec<_>>();
    directory_names
        .extend(legacy.and_then(|m| m["directories"].as_array()).into_iter().flatten().filter_map(Value::as_str));
    let directories = canonical_directories(directory_names)?;
    Ok(SourceMetadata {
        id,
        name: legacy.and_then(|m| m["name"].as_str()).unwrap_or(&settings.name),
        slug: legacy.and_then(|m| m["slug"].as_str()).unwrap_or(&settings.slug),
        manifest: legacy.and_then(|m| m.get("manifest")).cloned().unwrap_or(manifest),
        directories,
        updated_at: legacy.and_then(|m| m["updatedAt"].as_u64()).unwrap_or(settings.updated_at),
    })
}

pub async fn settings_for_export(root: &Path, id: &str) -> Result<crate::Settings> {
    let (mut settings, _) = settings_and_record_for_export(root, id).await?;
    settings.saved_source_digest = None;
    Ok(settings)
}

pub(crate) async fn settings_and_record_for_export(
    root: &Path,
    id: &str,
) -> Result<(crate::Settings, Option<crate::Installed>)> {
    let mut settings = crate::Settings::read(root, id)?;
    if !settings.source_encodings.is_empty() {
        let app = layout::sources(root, id);
        let mut present = SourceEncodings::new();
        if tokio::fs::try_exists(&app).await? {
            for (relative, _) in walk(&app).await?.files {
                if let Some(encoding) = settings.source_encodings.remove(&relative) {
                    present.insert(relative, encoding);
                }
            }
        }
        settings.source_encodings = present;
    }
    let installed = crate::optional_file(tokio::fs::read(layout::record(root, id)).await)?
        .map(|bytes| serde_json::from_slice(&bytes).context("The installed Deployment record is malformed."))
        .transpose()?;
    if let Some(record) = &installed {
        settings.released = Some(capture_released_state(root, id, &settings, record)?);
    }
    if let Some(legacy) = read_legacy_metadata(root, id).await? {
        if let Some(name) = legacy["name"].as_str() {
            settings.name = name.to_owned();
        }
        if let Some(slug) = legacy["slug"].as_str() {
            settings.slug = slug.to_owned();
        }
        if let Some(updated_at) = legacy["updatedAt"].as_u64() {
            settings.updated_at = updated_at;
        }
        let manifest = legacy.get("manifest").cloned().unwrap_or_else(|| settings.manifest.clone());
        if let Some(visibility) = manifest["visibility"].as_str() {
            settings.visibility = visibility.to_owned();
        }
        settings.manifest = manifest_without_runtime(&manifest);
        if let Some(object) = settings.manifest.as_object_mut() {
            object.remove("visibility");
        }
        if let Some(directories) = legacy["directories"].as_array() {
            settings.directories = canonical_directories(
                directories
                    .iter()
                    .map(|value| {
                        value.as_str().context("Invalid project directories. Send each app/ directory path once.")
                    })
                    .collect::<Result<Vec<_>>>()?,
            )?;
        }
    }
    settings.manifest = manifest_without_runtime(&settings.manifest);
    Ok((settings, installed))
}
