use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::database;
use crate::{Installed, Settings, app_recovery::StorageConfig, layout, sources};

pub const REBUILD_PENDING: &str = "rebuild-pending.json";

#[derive(Serialize, Deserialize)]
struct Version {
    version: u32,
    settings: Settings,
    source: Option<Value>,
    installed: Option<Installed>,
}

pub fn install(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS source_versions(
        project TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('draft','released')),
        reference TEXT NOT NULL, PRIMARY KEY(project,kind));",
    )?;
    Ok(())
}

pub(super) fn delete_app(db: &Connection, app: &str) -> Result<()> {
    if crate::table_exists(db, "source_versions")? {
        db.execute("DELETE FROM source_versions WHERE project=?1", [app])?;
    }
    Ok(())
}

fn set_reference(db: &Transaction<'_>, id: &str, kind: &str, reference: &str) -> Result<()> {
    ensure!(
        crate::runtime::valid_app_id(id),
        "Invalid source version app ID."
    );
    ensure!(
        matches!(kind, "draft" | "released"),
        "Invalid source version kind."
    );
    ensure!(
        reference.len() == 64
            && reference
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "Invalid source object reference."
    );
    install(db)?;
    db.execute(
        "INSERT INTO source_versions(project,kind,reference) VALUES(?1,?2,?3)
        ON CONFLICT(project,kind) DO UPDATE SET reference=excluded.reference",
        params![id, kind, reference],
    )?;
    Ok(())
}

fn reference(db: &Connection, id: &str, kind: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT reference FROM source_versions WHERE project=?1 AND kind=?2",
            params![id, kind],
            |row| row.get(0),
        )
        .optional()?)
}

async fn capture_version(root: &Path, id: &str) -> Result<Version> {
    ensure!(
        crate::runtime::valid_app_id(id),
        "Invalid source version app ID."
    );
    let source = sources::read(root, id).await?;
    let (settings, installed) = capture_metadata(root, id).await?;
    let version = Version {
        version: 1,
        settings,
        source,
        installed,
    };
    validate(&version, id)?;
    Ok(version)
}

async fn capture_metadata(root: &Path, id: &str) -> Result<(Settings, Option<Installed>)> {
    let settings = sources::settings_for_export(root, id).await?;
    let installed = match tokio::fs::read(layout::record(root, id)).await {
        Ok(bytes) => {
            let mut installed: Installed = serde_json::from_slice(&bytes)?;
            installed.released = settings.released.clone();
            Some(installed)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    Ok((settings, installed))
}

fn validate(version: &Version, id: &str) -> Result<()> {
    ensure!(
        version.version == 1 && version.settings.id == id && crate::runtime::valid_app_id(id),
        "Invalid source version."
    );
    if let Some(source) = &version.source {
        ensure!(source["id"] == id, "Source version belongs to another app.");
        let normalized = sources::normalize_document(source)?;
        sources::check_files(&sources::decode_document(&normalized)?)?;
        let directories = normalized["directories"]
            .as_array()
            .context("Invalid source directories.")?;
        ensure!(
            directories.len() <= sources::MAX_FILES
                && directories
                    .iter()
                    .all(|v| v.as_str().is_some_and(sources::holds)),
            "Invalid source directories."
        );
    }
    ensure!(
        version.installed.is_none() || version.settings.released.is_some(),
        "Published source version has no released settings."
    );
    Ok(())
}

pub struct CapturedSource {
    app: String,
    reference: String,
}

impl CapturedSource {
    pub(crate) fn into_reference(self) -> String {
        self.reference
    }
}

pub async fn capture(root: &Path, id: &str) -> Result<Option<CapturedSource>> {
    let Some(config) = StorageConfig::from_env()? else {
        return Ok(None);
    };
    Ok(Some(CapturedSource {
        app: id.to_owned(),
        reference: capture_configured(root, id, &config).await?,
    }))
}

pub fn record_draft(tx: &Transaction<'_>, source: Option<&CapturedSource>) -> Result<()> {
    if let Some(source) = source {
        set_reference(tx, &source.app, "draft", &source.reference)?;
    }
    Ok(())
}

pub(crate) fn record_versions(
    tx: &Transaction<'_>,
    id: &str,
    draft: Option<&str>,
    released: Option<&str>,
) -> Result<()> {
    if let Some(draft) = draft {
        set_reference(tx, id, "draft", draft)?;
    }
    if let Some(released) = released {
        set_reference(tx, id, "released", released)?;
    }
    Ok(())
}

pub(crate) async fn capture_configured(root: &Path, id: &str, config: &StorageConfig) -> Result<String> {
    let version = capture_version(root, id).await?;
    config.repository("installation")?.put_source_object(&serde_json::to_vec(&version)?).await
}

pub async fn preserve(root: &Path, id: &str) -> Result<()> {
    let Some(reference) = capture(root, id).await? else {
        return Ok(());
    };
    let mut db = database::open(root)?;
    let tx = db.transaction()?;
    record_draft(&tx, Some(&reference))?;
    tx.commit()?;
    Ok(())
}

pub struct ConfigurationReferences {
    pub(crate) draft: String,
    pub(crate) released: Option<String>,
}

pub async fn capture_configuration(
    root: &Path,
    id: &str,
) -> Result<Option<ConfigurationReferences>> {
    let Some(config) = StorageConfig::from_env()? else {
        return Ok(None);
    };
    let draft = capture_version(root, id).await?;
    let released = if draft.installed.is_some() {
        let previous = load_released(root, id).await?;
        Some(configured_release(&draft, previous)?)
    } else {
        None
    };
    let repository = config.repository("installation")?;
    let released = match released {
        Some(released) => Some(
            repository
                .put_source_object(&serde_json::to_vec(&released)?)
                .await?,
        ),
        None => None,
    };
    let draft = repository
        .put_source_object(&serde_json::to_vec(&draft)?)
        .await?;
    Ok(Some(ConfigurationReferences { draft, released }))
}

fn configured_release(draft: &Version, previous: Option<Version>) -> Result<Version> {
    let released = Version {
        version: draft.version,
        settings: draft.settings.clone(),
        source: previous
            .map(|version| version.source)
            .unwrap_or_else(|| draft.source.clone()),
        installed: draft.installed.clone(),
    };
    released_document(&released)?;
    Ok(released)
}

pub fn confirm_configuration(
    root: &Path,
    id: &str,
    references: Option<&ConfigurationReferences>,
) -> Result<()> {
    let Some(references) = references else {
        return Ok(());
    };
    let mut db = database::open(root)?;
    let tx = db.transaction()?;
    record_versions(&tx, id, Some(&references.draft), references.released.as_deref())?;
    tx.commit()?;
    Ok(())
}

async fn load(config: &StorageConfig, id: &str, reference: &str) -> Result<Version> {
    let bytes = config
        .repository("installation")?
        .read_source_object(reference)
        .await?;
    let version: Version =
        serde_json::from_slice(&bytes).context("Saved source version is malformed.")?;
    validate(&version, id)?;
    Ok(version)
}

pub(crate) async fn verify_publication(
    config: &StorageConfig,
    candidate_root: &Path,
    id: &str,
    sources_digest: &str,
    draft: &str,
    released: &str,
) -> Result<()> {
    let (settings, installed) = capture_metadata(candidate_root, id).await?;
    let draft_version = load(config, id, draft).await?;
    check_candidate(&settings, installed.as_ref(), &draft_version)?;
    let source = draft_version.source.as_ref().context("Saved draft source files are unavailable.")?;
    let directories = source["directories"].as_array().context("Invalid source directories.")?;
    ensure!(
        source_digest(source)? == sources_digest
            && settings.directories.iter().all(|path|
                directories.iter().any(|entry| entry.as_str() == Some(path.as_str()))
            ),
        "Saved draft sources do not match the confirmed app cut."
    );
    if draft == released {
        released_document(&draft_version)?;
    } else {
        let released_version = load(config, id, released).await?;
        check_candidate(&settings, installed.as_ref(), &released_version)?;
        released_document(&released_version)?;
    }
    Ok(())
}

fn check_candidate(settings: &Settings, installed: Option<&Installed>, version: &Version) -> Result<()> {
    let mut observed_settings = version.settings.clone();
    let mut observed_installed = version.installed.clone();
    if settings.released.as_ref().is_some_and(|release| release.artifact_digest.is_none()) {
        if let Some(release) = observed_settings.released.as_mut() {
            release.artifact_digest = None;
        }
        if let Some(release) = observed_installed.as_mut().and_then(|record| record.released.as_mut()) {
            release.artifact_digest = None;
        }
    }
    ensure!(
        serde_json::to_value(settings)? == serde_json::to_value(observed_settings)?
            && serde_json::to_value(installed)? == serde_json::to_value(observed_installed)?,
        "Saved source version does not match the confirmed publication."
    );
    Ok(())
}

fn source_digest(document: &Value) -> Result<String> {
    let files = sources::decode_document(document)?;
    Ok(sources::digest(
        files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice())),
    ))
}

fn draft_settings_with_recovered_publication(
    root: &Path,
    id: &str,
    version: &Version,
    recovered: Option<&Installed>,
) -> Result<(Settings, bool)> {
    let mut settings = version.settings.clone();
    let mut mismatch = false;
    if let Some(existing) = recovered {
        let local = Settings::read(root, id)?;
        let released = sources::capture_released_state(root, id, &local, existing)?;
        let effective = |released: &crate::ReleasedSettings| -> Result<Value> {
            let mut value = serde_json::to_value(released)?;
            value.as_object_mut().unwrap().remove("artifactDigest");
            if let Some(server) = value.get_mut("server").and_then(Value::as_object_mut) {
                server.remove("hashes");
            }
            Ok(value)
        };
        mismatch = match &version.installed {
            Some(saved) => {
                saved.source_digest != existing.source_digest
                    || saved.actions != existing.actions
                    || !crate::modules::same_recovered_state(&local.modules, &settings.modules)
                    || settings.released.as_ref().map(effective).transpose()?
                        != Some(effective(&released)?)
            }
            None => true,
        };
        settings.released = Some(released);
        settings.modules = local.modules;
    }
    Ok((settings, mismatch))
}

async fn restore(root: &Path, id: &str, version: &Version) -> Result<()> {
    validate(version, id)?;
    let existing = match tokio::fs::read(layout::record(root, id)).await {
        Ok(bytes) => Some(serde_json::from_slice::<Installed>(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let (settings, mismatch) =
        draft_settings_with_recovered_publication(root, id, version, existing.as_ref())?;
    let installed = existing.as_ref().or(version.installed.as_ref());
    if mismatch || installed.is_some() && !layout::dist(root, id).is_dir() {
        tokio::fs::create_dir_all(layout::private(root, id)).await?;
        let reason = if mismatch {
            "The recovered app data and the saved published source version differ. Reconcile their published versions before serving this app."
        } else {
            "The published build must be regenerated from its released source version."
        };
        let marker = layout::private(root, id).join(REBUILD_PENDING);
        let mut pending = match tokio::fs::read(&marker).await {
            Ok(bytes) => serde_json::from_slice::<Value>(&bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
            Err(error) => return Err(error.into()),
        };
        if mismatch || pending.get("reason").is_none() {
            pending["reason"] = reason.into();
        }
        if mismatch {
            pending["sourceVersionMismatch"] = true.into();
        }
        crate::write_atomic(&marker, &serde_json::to_vec(&pending)?).await?;
    }
    sources::materialize_version(root, id, version.source.as_ref(), &settings, installed).await
}

pub async fn materialize(root: &Path, id: &str) -> Result<()> {
    let Some(config) = StorageConfig::from_env()? else {
        return Ok(());
    };
    let saved = {
        let db = database::open(root)?;
        install(&db)?;
        let saved = reference(&db, id, "draft")?;
        if saved.is_none() && crate::table_exists(&db, "projects")? {
            let project: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1)",
                [id],
                |row| row.get(0),
            )?;
            ensure!(
                !project,
                "Project {id} has no confirmed source reference. Recover its saved sources before editing."
            );
        }
        saved
    };
    if let Some(saved) = saved {
        restore(root, id, &load(&config, id, &saved).await?).await?;
    }
    Ok(())
}

pub async fn restore_all(root: &Path) -> Result<()> {
    let Some(config) = StorageConfig::from_env()? else {
        return Ok(());
    };
    let entries = {
        let db = database::open(root)?;
        install(&db)?;
        db.prepare("SELECT project,kind,reference FROM source_versions ORDER BY project,kind")?
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (id, kind, reference) in entries {
        let version = load(&config, &id, &reference).await?;
        if kind == "draft" {
            restore(root, &id, &version).await?;
        } else {
            released_document(&version)?;
        }
    }
    Ok(())
}

pub async fn read_released(root: &Path, id: &str) -> Result<Option<Value>> {
    load_released(root, id)
        .await?
        .as_ref()
        .map(released_document)
        .transpose()
}

async fn load_released(root: &Path, id: &str) -> Result<Option<Version>> {
    let Some(config) = StorageConfig::from_env()? else {
        return Ok(None);
    };
    let saved = {
        let db = database::open(root)?;
        install(&db)?;
        reference(&db, id, "released")?
    };
    match saved {
        Some(saved) => Ok(Some(load(&config, id, &saved).await?)),
        None => Ok(None),
    }
}

pub async fn write_released(root: &Path, id: &str, destination: &Path) -> Result<PathBuf> {
    let destination = export_destination(destination)?;
    let apps = root.canonicalize()?.join("apps");
    ensure!(
        !destination.starts_with(apps.canonicalize().unwrap_or(apps)),
        "Write published build sources outside the installation's app folders."
    );
    let version = load_released(root, id)
        .await?
        .context("Published source reference is unavailable.")?;
    write_released_version(&version, &destination).await
}

fn export_destination(destination: &Path) -> Result<PathBuf> {
    let destination = if destination.is_absolute() {
        destination.to_path_buf()
    } else {
        std::env::current_dir()?.join(destination)
    };
    let parent = destination
        .parent()
        .context("The build folder needs a parent directory.")?
        .canonicalize()?;
    Ok(parent.join(
        destination
            .file_name()
            .context("Choose a new build folder name.")?,
    ))
}

async fn write_released_version(version: &Version, destination: &Path) -> Result<PathBuf> {
    let source = released_document(version)?;
    let released = version
        .settings
        .released
        .as_ref()
        .context("Published settings are unavailable.")?;
    let mut settings = version.settings.clone();
    settings.name = released.name.clone();
    settings.slug = released.slug.clone();
    settings.manifest = released.manifest.clone();
    settings.visibility = released.visibility.clone();
    settings.signup_policy = released.signup_policy.clone();
    settings.sign_in_methods = released.sign_in_methods.clone();
    settings.contact_email = released.contact_email.clone();
    settings.directories = serde_json::from_value(source["directories"].clone())?;
    settings.source_encodings = sources::document_encodings(&source)?;
    let destination = export_destination(destination)?;
    tokio::fs::create_dir(&destination).await.context("Choose a new directory for the published sources. Existing directories are never replaced.")?;
    let staging = destination.join(format!(".sources-{}", uuid::Uuid::new_v4()));
    let result = async {
        sources::materialize_version(&staging, &settings.id, Some(&source), &settings, None)
            .await?;
        tokio::fs::rename(
            layout::sources(&staging, &settings.id),
            destination.join("app"),
        )
        .await?;
        tokio::fs::rename(
            layout::settings(&staging, &settings.id),
            destination.join(layout::SETTINGS_FILE),
        )
        .await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let _ = tokio::fs::remove_dir_all(staging).await;
    result?;
    Ok(destination)
}

fn released_document(version: &Version) -> Result<Value> {
    let installed = version
        .installed
        .as_ref()
        .context("Source version has no publication.")?;
    let released = version
        .settings
        .released
        .as_ref()
        .context("Source version has no published settings.")?;
    let source = version
        .source
        .as_ref()
        .context("Published source files are unavailable.")?;
    let mut source = sources::normalize_document(source)?;
    let digest = source_digest(&source)?;
    ensure!(
        installed.source_digest.as_deref() == Some(digest.as_str()),
        "The saved source files do not match their published version."
    );
    source["name"] = released.name.clone().into();
    source["slug"] = released.slug.clone().into();
    source["manifest"] = released.manifest.clone();
    source["manifest"]["visibility"] = released.visibility.clone().into();
    Ok(source)
}

pub async fn bootstrap_all(root: &Path) -> Result<()> {
    let Some(config) = StorageConfig::from_env()? else {
        return Ok(());
    };
    if !config.bootstrap {
        return Ok(());
    }
    bootstrap_configured(root, &config, None).await
}

pub(crate) async fn capture_conversion_draft(root: &Path, id: &str, config: &StorageConfig) -> Result<()> {
    if !layout::settings(root, id).is_file() { return Ok(()); }
    {
        let db = database::open(root)?;
        install(&db)?;
        if reference(&db, id, "draft")?.is_some() { return Ok(()); }
    }
    let reference = capture_configured(root, id, config).await?;
    let mut db = database::open(root)?;
    let tx = db.transaction()?;
    set_reference(&tx, id, "draft", &reference)?;
    tx.commit()?;
    Ok(())
}

pub(crate) async fn bootstrap_configured(root: &Path, config: &StorageConfig, recovered_app: Option<&str>) -> Result<()> {
    let apps = layout::apps(root);
    if !apps.is_dir() {
        return Ok(());
    }
    let mut prepared = Vec::new();
    for entry in std::fs::read_dir(apps)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || !entry.path().join(layout::SETTINGS_FILE).is_file() {
            continue;
        }
        let id = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Invalid app folder name."))?;
        let version = capture_version(root, &id).await?;
        let published = version.installed.is_some();
        if let Some(installed) = &version.installed {
            let source = version
                .source
                .as_ref()
                .context("Published app has no source files to enroll.")?;
            let digest = source_digest(source)?;
            ensure!(
                installed.source_digest.as_deref() == Some(digest.as_str()),
                "App {id} has a saved draft that differs from its published source version. Recover its published sources before enabling S3 storage."
            );
        }
        prepared.push((id, published, serde_json::to_vec(&version)?));
    }
    let repository = config.repository("installation")?;
    for (id, published, bytes) in prepared {
        let released = repository.put_source_object(&bytes).await?;
        let previous_draft = if recovered_app == Some(id.as_str()) {
            let db = database::open(root)?;
            install(&db)?;
            reference(&db, &id, "draft")?
        } else { None };
        let draft = match previous_draft {
            Some(previous) => {
                let mut version = load(config, &id, &previous).await?;
                let current: Version = serde_json::from_slice(&bytes)?;
                version.settings.released = current.settings.released;
                version.settings.modules = current.settings.modules;
                version.installed = current.installed;
                repository.put_source_object(&serde_json::to_vec(&version)?).await?
            }
            None => released.clone(),
        };
        let mut db = database::open(root)?;
        let tx = db.transaction()?;
        set_reference(&tx, &id, "draft", &draft)?;
        if published {
            set_reference(&tx, &id, "released", &released)?;
        }
        tx.commit()?;
    }
    Ok(())
}

pub async fn preserve_historical(root: &Path) -> Result<()> {
    let Some(config) = StorageConfig::from_env()? else {
        return Ok(());
    };
    let apps = layout::apps(root);
    if !apps.is_dir() {
        return Ok(());
    }
    let repository = config.repository("installation")?;
    for entry in std::fs::read_dir(apps)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || !entry.path().join(layout::SETTINGS_FILE).is_file() {
            continue;
        }
        let id = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("Invalid app folder name."))?;
        let (draft, released) = {
            let db = database::open(root)?;
            install(&db)?;
            (
                reference(&db, &id, "draft")?,
                reference(&db, &id, "released")?,
            )
        };
        if let Some(reference) = &draft {
            load(&config, &id, reference).await?;
        }
        if let Some(reference) = &released {
            released_document(&load(&config, &id, reference).await?)?;
        }
        let published = layout::record(root, &id).is_file();
        if draft.is_some() && (released.is_some() || !published) {
            continue;
        }
        let version = capture_version(root, &id).await?;
        if published && released.is_none() {
            released_document(&version).with_context(|| format!("Historical app {id} has no recoverable published source version. Restore its published sources before activating this copy."))?;
        }
        let reference = repository
            .put_source_object(&serde_json::to_vec(&version)?)
            .await?;
        let mut db = database::open(root)?;
        let tx = db.transaction()?;
        if draft.is_none() {
            set_reference(&tx, &id, "draft", &reference)?;
        }
        if published && released.is_none() {
            set_reference(&tx, &id, "released", &reference)?;
        }
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    fn root() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("konae-source-objects-{}", Uuid::new_v4()))
    }

    fn source(id: &str) -> Value {
        json!({"id":id,"name":"Saved app","slug":"saved-app",
            "files":{"index.html":"released page","schema.sql":"CREATE TABLE published(id INTEGER);",
                "actions.json":"published actions","empty.txt":"","public/image.bin":"AP+A"},
            "encodings":{"public/image.bin":"base64"},"directories":["empty/nested"],
            "manifest":{"version":1,"visibility":"private","routing":"spa"},"updatedAt":5})
    }

    async fn seed(root: &Path, id: &str) -> Value {
        let source = source(id);
        Settings::new(id, "Saved app", "saved-app", &source["manifest"])
            .write(root)
            .await
            .unwrap();
        sources::write(root, id, &source).await.unwrap();
        source
    }

    async fn published(root: &Path, id: &str) {
        let settings = Settings::read(root, id).unwrap();
        let mut deployment = settings.deployment(
            Installed {
                hostname: "saved-app.localhost".into(),
                created_at: 1,
                released_at: Some(2),
                source_digest: Some(
                    sources::digest_folder(&layout::sources(root, id))
                        .await
                        .unwrap(),
                ),
                actions: "published actions".into(),
                artifact_version: "v1".into(),
                released: None,
            },
            "http://localhost",
        );
        deployment.released_schema = "CREATE TABLE published(id INTEGER);".into();
        crate::write_record_for_test(root, &deployment);
    }

    #[tokio::test]
    async fn recovered_draft_keeps_binary_empty_files_directories_and_published_rules() {
        let original = root();
        let recovered = root();
        let id = "app_versions";
        let released = seed(&original, id).await;
        published(&original, id).await;
        let published_version = capture_version(&original, id).await.unwrap();
        let mut draft = released.clone();
        draft["files"]["index.html"] = json!("draft page");
        draft["files"]["schema.sql"] = json!("CREATE TABLE draft_only(id INTEGER);");
        draft["files"]["actions.json"] = json!("draft actions");
        draft["manifest"]["visibility"] = json!("public");
        draft["name"] = json!("Draft app");
        sources::write(&original, id, &draft).await.unwrap();
        let version = capture_version(&original, id).await.unwrap();
        let encoded = serde_json::to_vec(&version).unwrap();
        let version: Version = serde_json::from_slice(&encoded).unwrap();
        tokio::fs::remove_dir_all(&original).await.unwrap();

        restore(&recovered, id, &version).await.unwrap();
        assert_eq!(sources::read(&recovered, id).await.unwrap().unwrap(), draft);
        assert_eq!(
            std::fs::read(layout::sources(&recovered, id).join("public/image.bin")).unwrap(),
            [0, 255, 128]
        );
        assert_eq!(
            std::fs::read(layout::sources(&recovered, id).join("empty.txt")).unwrap(),
            b""
        );
        assert!(
            layout::sources(&recovered, id)
                .join("empty/nested")
                .is_dir()
        );
        let settings = Settings::read(&recovered, id).unwrap();
        assert_eq!(settings.name, "Draft app");
        assert_eq!(
            settings.released.as_ref().unwrap().actions,
            "published actions"
        );
        assert_eq!(
            settings.released.as_ref().unwrap().schema_sql,
            "CREATE TABLE published(id INTEGER);"
        );
        assert_eq!(settings.released.as_ref().unwrap().visibility, "private");
        assert!(!layout::database(&recovered, id).exists());
        assert!(!layout::dist(&recovered, id).exists());
        assert!(
            layout::private(&recovered, id)
                .join(REBUILD_PENDING)
                .is_file()
        );
        assert_eq!(
            published_version.source.unwrap()["files"]["index.html"],
            "released page"
        );
        restore(&recovered, id, &version).await.unwrap();
        assert_eq!(sources::read(&recovered, id).await.unwrap().unwrap(), draft);
        tokio::fs::remove_dir_all(recovered).await.unwrap();
    }

    #[tokio::test]
    async fn incomplete_materialization_can_repeat_without_changing_rows() {
        let original = root();
        let recovered = root();
        let id = "app_retry";
        let source = seed(&original, id).await;
        let version = capture_version(&original, id).await.unwrap();
        tokio::fs::create_dir_all(layout::settings(&recovered, id))
            .await
            .unwrap();
        tokio::fs::create_dir_all(layout::data(&recovered, id))
            .await
            .unwrap();
        let db = Connection::open(layout::database(&recovered, id)).unwrap();
        db.execute_batch(
            "CREATE TABLE retained(value TEXT); INSERT INTO retained VALUES('same row');",
        )
        .unwrap();
        assert!(restore(&recovered, id, &version).await.is_err());
        tokio::fs::remove_dir(layout::settings(&recovered, id))
            .await
            .unwrap();
        restore(&recovered, id, &version).await.unwrap();
        assert_eq!(
            sources::read(&recovered, id).await.unwrap().unwrap(),
            source
        );
        assert_eq!(
            db.query_row("SELECT value FROM retained", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "same row"
        );
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM sqlite_schema WHERE name='published'",
                [],
                |row| row.get::<_, u64>(0)
            )
            .unwrap(),
            0
        );
        drop(db);
        tokio::fs::remove_dir_all(original).await.unwrap();
        tokio::fs::remove_dir_all(recovered).await.unwrap();
    }

    #[tokio::test]
    async fn a_project_without_sources_and_an_empty_source_tree_can_both_recover() {
        let original = root();
        let recovered = root();
        let id = "app_empty";
        Settings::new(
            id,
            "Empty",
            "empty",
            &json!({"version":1,"visibility":"private"}),
        )
        .write(&original)
        .await
        .unwrap();
        let version = capture_version(&original, id).await.unwrap();
        assert!(version.source.is_none());
        restore(&recovered, id, &version).await.unwrap();
        assert_eq!(Settings::read(&recovered, id).unwrap().name, "Empty");
        assert!(sources::read(&recovered, id).await.unwrap().is_none());
        let mut empty = source(id);
        empty["files"] = json!({});
        empty.as_object_mut().unwrap().remove("encodings");
        sources::write(&original, id, &empty).await.unwrap();
        let version = capture_version(&original, id).await.unwrap();
        restore(&recovered, id, &version).await.unwrap();
        assert_eq!(sources::read(&recovered, id).await.unwrap().unwrap(), empty);
        assert!(
            layout::sources(&recovered, id)
                .join("empty/nested")
                .is_dir()
        );
        tokio::fs::remove_dir_all(original).await.unwrap();
        tokio::fs::remove_dir_all(recovered).await.unwrap();
    }

    #[tokio::test]
    async fn a_source_save_captures_the_new_metadata_before_confirming_the_revision() {
        let root = root();
        let id = "app_legacy_source";
        let mut next = seed(&root, id).await;
        let legacy = layout::private(&root, id).join("sources.json");
        tokio::fs::write(&legacy, br#"{"name":"Legacy draft","directories":["legacy-empty"]}"#)
            .await
            .unwrap();
        next["name"] = json!("New draft");
        next["files"]["index.html"] = json!("New bytes");

        sources::write_with_confirmation(&root, id, &next, async {
            let captured = capture_version(&root, id).await?;
            assert_eq!(captured.settings.name, "New draft");
            let source = captured.source.unwrap();
            assert_eq!(source["name"], "New draft");
            assert_eq!(source["files"]["index.html"], "New bytes");
            assert_eq!(source["directories"], next["directories"]);
            Ok(())
        })
        .await
        .unwrap();
        assert!(!legacy.exists());
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[test]
    fn failed_revision_commit_keeps_both_references_and_rejects_stale_revision() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE projects(id TEXT PRIMARY KEY, sources INTEGER); INSERT INTO projects VALUES('app_refs',3);").unwrap();
        let old = "a".repeat(64);
        let new = CapturedSource { app: "app_refs".into(), reference: "b".repeat(64) };
        let tx = db.transaction().unwrap();
        record_versions(&tx, "app_refs", Some(&old), Some(&old)).unwrap();
        tx.commit().unwrap();
        {
            let tx = db.transaction().unwrap();
            record_draft(&tx, Some(&new)).unwrap();
            assert_eq!(
                tx.execute(
                    "UPDATE projects SET sources=4 WHERE id='app_refs' AND sources=2",
                    []
                )
                .unwrap(),
                0
            );
        }
        assert_eq!(
            reference(&db, "app_refs", "draft").unwrap().as_deref(),
            Some(old.as_str())
        );
        db.execute_batch("CREATE TRIGGER refuse_revision BEFORE UPDATE ON projects BEGIN SELECT RAISE(ABORT,'injected revision failure'); END;").unwrap();
        {
            let tx = db.transaction().unwrap();
            record_versions(&tx, &new.app, Some(&new.reference), Some(&new.reference)).unwrap();
            assert!(
                tx.execute("UPDATE projects SET sources=4 WHERE id='app_refs'", [])
                    .is_err()
            );
        }
        assert_eq!(
            reference(&db, "app_refs", "draft").unwrap().as_deref(),
            Some(old.as_str())
        );
        assert_eq!(
            reference(&db, "app_refs", "released").unwrap().as_deref(),
            Some(old.as_str())
        );
        assert_eq!(
            db.query_row("SELECT sources FROM projects", [], |row| row
                .get::<_, u64>(0))
                .unwrap(),
            3
        );
    }

    #[tokio::test]
    async fn opening_a_draft_after_rebuild_keeps_new_bundle_hashes_without_a_hold() -> Result<()> {
        let root = root();
        std::fs::create_dir_all(&root)?;
        let id = "app_rebuild_then_read";
        let state = crate::AppState::for_test(&root);
        let bundle = "export function handle() { return new Response('published'); }";
        let mut payload = crate::functions::tests::release(id, bundle);
        payload["project"]["files"]["schema.sql"] =
            json!("CREATE TABLE IF NOT EXISTS retained(body TEXT);");
        let mut input = crate::functions::parse_deploy_input(payload)?;
        let response = crate::deploy_input(&state, input.clone()).await;
        crate::runtime::response_value(response).await?;
        let mut draft = sources::read(&root, id).await?.unwrap();
        draft["files"]["index.html"] = json!("draft page");
        draft["files"]["schema.sql"] = json!("DROP TABLE retained;");
        sources::write(&root, id, &draft).await?;
        let mut saved = capture_version(&root, id).await?;
        saved.settings.modules.remove("search");
        saved.settings.modules.remove("ocr");
        let old_server = saved
            .settings
            .released
            .as_ref()
            .unwrap()
            .server
            .clone()
            .unwrap();
        std::fs::create_dir_all(layout::data(&root, id))?;
        let db = Connection::open(layout::database(&root, id))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS retained(body TEXT); INSERT INTO retained VALUES('kept');",
        )?;
        drop(db);
        std::fs::remove_dir_all(layout::dist(&root, id))?;
        std::fs::remove_dir_all(layout::server(&root, id))?;
        let marker = layout::private(&root, id).join(REBUILD_PENDING);
        std::fs::write(&marker, "{}")?;
        state.deployments.write().await.clear();
        input.initial_modules = None;
        input
            .artifact
            .files
            .insert("index.html".into(), "<p>rebuilt page</p>".into());
        input
            .server_artifact
            .as_mut()
            .unwrap()
            .bundles
            .insert("orders".into(), format!("{bundle}\n// rebuilt output\n"));
        crate::deployments::rebuild_deployment(&state, id, input).await?;
        let rebuilt = Settings::read(&root, id)?.released.unwrap().server.unwrap();
        assert_ne!(rebuilt.hashes, old_server.hashes);
        assert_eq!(rebuilt.manifest, old_server.manifest);
        let recovered = root.with_extension("restarted");
        sources::materialize_version(
            &recovered,
            id,
            saved.source.as_ref(),
            &saved.settings,
            saved.installed.as_ref(),
        )
        .await?;
        std::fs::create_dir_all(layout::data(&recovered, id))?;
        std::fs::copy(
            layout::database(&root, id),
            layout::database(&recovered, id),
        )?;
        let recovered_marker = layout::private(&recovered, id).join(REBUILD_PENDING);
        std::fs::write(&recovered_marker, "{}")?;
        assert!(
            crate::deployments::retain_recovered_build(
                &layout::folder(&root, id),
                &layout::folder(&recovered, id),
                id
            )
            .await?
        );
        restore(&recovered, id, &saved).await?;
        assert!(!recovered_marker.exists());
        assert_eq!(
            Settings::read(&recovered, id)?
                .released
                .unwrap()
                .server
                .unwrap(),
            rebuilt
        );
        assert!(
            crate::functions::read_artifact_with_metadata(
                &layout::server(&recovered, id),
                Some(&rebuilt)
            )?
            .is_some()
        );
        assert_eq!(sources::read(&recovered, id).await?.unwrap(), draft);
        let recovered_db = Connection::open(layout::database(&recovered, id))?;
        assert_eq!(
            recovered_db.query_row("SELECT body FROM retained", [], |row| row
                .get::<_, String>(0))?,
            "kept"
        );
        drop(recovered_db);
        tokio::fs::remove_dir_all(recovered).await?;
        restore(&root, id, &saved).await?;
        assert!(!marker.exists());
        let reopened = Settings::read(&root, id)?.released.unwrap().server.unwrap();
        assert_eq!(reopened, rebuilt);
        let installed: Installed =
            serde_json::from_slice(&std::fs::read(layout::record(&root, id))?)?;
        assert_eq!(installed.released.unwrap().server.unwrap(), rebuilt);
        assert_eq!(sources::read(&root, id).await?.unwrap(), draft);
        let db = Connection::open(layout::database(&root, id))?;
        assert_eq!(
            db.query_row("SELECT body FROM retained", [], |row| row
                .get::<_, String>(0))?,
            "kept"
        );
        drop(db);
        assert_eq!(
            crate::load_deployments(&root, "http://localhost")
                .await?
                .len(),
            1
        );
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn published_sources_export_to_a_new_folder_without_touching_the_draft() {
        let root = root();
        let output = root.join("published-build");
        let id = "app_export_sources";
        let released = seed(&root, id).await;
        published(&root, id).await;
        let version = capture_version(&root, id).await.unwrap();
        let mut draft = released.clone();
        draft["files"]["index.html"] = json!("unpublished draft");
        sources::write(&root, id, &draft).await.unwrap();
        let inside_app = layout::sources(&root, id).join("exported");
        assert!(write_released(&root, id, &inside_app).await.is_err());
        assert!(!inside_app.exists());
        assert_eq!(
            write_released_version(&version, &output).await.unwrap(),
            output.canonicalize().unwrap()
        );
        assert_eq!(
            std::fs::read(output.join("app/public/image.bin")).unwrap(),
            [0, 255, 128]
        );
        assert_eq!(std::fs::read(output.join("app/empty.txt")).unwrap(), b"");
        assert!(output.join("app/empty/nested").is_dir());
        let exported: Value =
            serde_json::from_slice(&std::fs::read(output.join("konae.json")).unwrap()).unwrap();
        assert_eq!(exported["name"], "Saved app");
        assert_eq!(exported["visibility"], "private");
        assert!(!output.join(".konae").exists());
        assert!(!output.join("data").exists());
        assert_eq!(sources::read(&root, id).await.unwrap().unwrap(), draft);
        tokio::fs::write(output.join("keep.txt"), "owner file")
            .await
            .unwrap();
        assert!(write_released_version(&version, &output).await.is_err());
        assert_eq!(
            std::fs::read_to_string(output.join("keep.txt")).unwrap(),
            "owner file"
        );
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn configuration_keeps_each_versions_sources_and_rejects_missing_published_bytes() {
        let root = root();
        let restored = root.with_extension("restored");
        let id = "app_configuration";
        let mut source = seed(&root, id).await;
        published(&root, id).await;
        let old = capture_version(&root, id).await.unwrap();
        source["files"]["index.html"] = json!("draft page");
        source["files"]["schema.sql"] = json!("DROP TABLE published;");
        source["files"]["draft.bin"] = json!("QQ==");
        source["encodings"]["draft.bin"] = json!("base64");
        source["directories"] = json!(["draft-only"]);
        sources::write(&root, id, &source).await.unwrap();
        let settings = Settings::read(&root, id).unwrap();
        let installed =
            serde_json::from_slice(&std::fs::read(layout::record(&root, id)).unwrap()).unwrap();
        let mut deployment = settings.deployment(installed, "http://localhost");
        deployment.modules.get_mut("files").unwrap()["on"] = json!(true);
        deployment.contact_email = Some("owner@example.test".into());
        crate::persist_deployment(&crate::AppState::for_test(&root), &deployment)
            .await
            .unwrap();
        let draft = capture_version(&root, id).await.unwrap();
        assert!(configured_release(&draft, None).is_err());
        let released = configured_release(&draft, Some(old)).unwrap();
        let document = released_document(&released).unwrap();
        let output = root.join("rebuild");
        write_released_version(&released, &output).await.unwrap();
        let exported: Value = serde_json::from_slice(
            &std::fs::read(output.join(layout::SETTINGS_FILE)).unwrap(),
        ).unwrap();
        assert_eq!(exported["directories"], document["directories"]);
        assert_eq!(exported["sourceEncodings"], document["encodings"]);
        assert!(exported["sourceEncodings"].get("draft.bin").is_none());
        assert!(output.join("app/empty/nested").is_dir());
        assert!(!output.join("app/draft-only").exists());
        assert_eq!(draft.settings.directories, ["draft-only"]);
        assert_eq!(document["files"]["index.html"], "released page");
        assert_eq!(
            document["files"]["schema.sql"],
            "CREATE TABLE published(id INTEGER);"
        );
        assert_eq!(released.settings.modules["files"]["on"], true);
        assert_eq!(
            released
                .settings
                .released
                .as_ref()
                .unwrap()
                .contact_email
                .as_deref(),
            Some("owner@example.test")
        );
        restore(&restored, id, &draft).await.unwrap();
        let restored_draft = sources::read(&restored, id).await.unwrap().unwrap();
        assert_eq!(restored_draft["files"]["index.html"], "draft page");
        assert_eq!(restored_draft["files"]["draft.bin"], "QQ==");
        assert_eq!(restored_draft["encodings"]["draft.bin"], "base64");
        assert_eq!(
            Settings::read(&restored, id).unwrap().modules["files"]["on"],
            true
        );
        assert!(!layout::database(&restored, id).exists());
        tokio::fs::remove_dir_all(root).await.unwrap();
        tokio::fs::remove_dir_all(restored).await.unwrap();
    }

    #[tokio::test]
    async fn released_document_checks_file_digest_and_uses_published_metadata() {
        let root = root();
        let id = "app_release_metadata";
        let mut draft = seed(&root, id).await;
        published(&root, id).await;
        draft["name"] = json!("Draft name");
        draft["manifest"]["visibility"] = json!("public");
        sources::write(&root, id, &draft).await.unwrap();
        let version = capture_version(&root, id).await.unwrap();
        let released = released_document(&version).unwrap();
        assert_eq!(released["name"], "Saved app");
        assert_eq!(released["manifest"]["visibility"], "private");
        draft["files"]["index.html"] = json!("unpublished page");
        sources::write(&root, id, &draft).await.unwrap();
        let version = capture_version(&root, id).await.unwrap();
        assert!(released_document(&version).is_err());
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn an_older_source_reference_keeps_newer_app_rules_and_holds_service() {
        let root = root();
        let id = "app_cut_mismatch";
        seed(&root, id).await;
        published(&root, id).await;
        let old = capture_version(&root, id).await.unwrap();
        let mut settings = Settings::read(&root, id).unwrap();
        settings.released.as_mut().unwrap().actions = "new published actions".into();
        settings.modules.get_mut("files").unwrap()["on"] = json!(true);
        settings.write(&root).await.unwrap();
        let mut installed: Installed =
            serde_json::from_slice(&std::fs::read(layout::record(&root, id)).unwrap()).unwrap();
        installed.actions = "new published actions".into();
        installed.source_digest = Some("new-published-source".into());
        installed.released = settings.released.clone();
        std::fs::write(
            layout::record(&root, id),
            serde_json::to_vec(&installed).unwrap(),
        )
        .unwrap();
        tokio::fs::create_dir_all(layout::dist(&root, id))
            .await
            .unwrap();
        tokio::fs::write(
            layout::dist(&root, id).join("index.html"),
            "new published build",
        )
        .await
        .unwrap();
        restore(&root, id, &old).await.unwrap();
        let settings = Settings::read(&root, id).unwrap();
        assert_eq!(settings.released.unwrap().actions, "new published actions");
        assert_eq!(settings.modules["files"]["on"], true);
        let installed: Installed =
            serde_json::from_slice(&std::fs::read(layout::record(&root, id)).unwrap()).unwrap();
        assert_eq!(
            installed.source_digest.as_deref(),
            Some("new-published-source")
        );
        assert_eq!(installed.actions, "new published actions");
        let marker: Value = serde_json::from_slice(
            &std::fs::read(layout::private(&root, id).join(REBUILD_PENDING)).unwrap(),
        )
        .unwrap();
        assert_eq!(marker["sourceVersionMismatch"], true);
        assert_eq!(
            sources::read(&root, id).await.unwrap().unwrap()["files"]["actions.json"],
            "published actions"
        );
        assert!(
            crate::load_deployments(&root, "http://localhost")
                .await
                .unwrap()
                .is_empty()
        );
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn invalid_version_does_not_replace_the_existing_sources() {
        let root = root();
        let id = "app_invalid";
        let before = seed(&root, id).await;
        let mut version = capture_version(&root, id).await.unwrap();
        version.source.as_mut().unwrap()["directories"] = json!(["../../outside"]);
        assert!(restore(&root, id, &version).await.is_err());
        assert_eq!(sources::read(&root, id).await.unwrap().unwrap(), before);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }
}
