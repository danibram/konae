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

fn open_catalogue(root: &Path) -> Result<crate::app_recovery::ProtectedConnection> {
    let db = database::open(root)?;
    install(&db)?;
    Ok(db)
}

pub(super) fn delete_app(db: &Connection, app: &str) -> Result<()> {
    if crate::table_exists(db, "source_versions")? {
        db.execute("DELETE FROM source_versions WHERE project=?1", [app])?;
    }
    Ok(())
}

pub(crate) fn references(db: &Connection, app: &str) -> Result<[Option<String>; 2]> {
    if !crate::table_exists(db, "source_versions")? {
        return Ok([None, None]);
    }
    Ok([reference(db, app, "draft")?, reference(db, app, "released")?])
}

fn set_reference(db: &Transaction<'_>, id: &str, kind: &str, reference: &str) -> Result<()> {
    ensure!(crate::runtime::valid_app_id(id), "Invalid source version app ID.");
    ensure!(matches!(kind, "draft" | "released"), "Invalid source version kind.");
    ensure!(crate::is_lower_sha256(reference), "Invalid source object reference.");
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
        .query_row("SELECT reference FROM source_versions WHERE project=?1 AND kind=?2", params![id, kind], |row| {
            row.get(0)
        })
        .optional()?)
}

async fn capture_version(root: &Path, id: &str) -> Result<Version> {
    ensure!(crate::runtime::valid_app_id(id), "Invalid source version app ID.");
    let source = sources::read(root, id).await?;
    let (settings, installed) = capture_metadata(root, id).await?;
    let version = Version { version: 1, settings, source, installed };
    validate(&version, id)?;
    Ok(version)
}

async fn capture_metadata(root: &Path, id: &str) -> Result<(Settings, Option<Installed>)> {
    let (settings, mut installed) = sources::settings_and_record_for_export(root, id).await?;
    if let Some(record) = &mut installed {
        record.released = settings.released.clone();
    }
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
        let directories = normalized["directories"].as_array().context("Invalid source directories.")?;
        ensure!(
            directories.len() <= sources::MAX_FILES
                && directories.iter().all(|v| v.as_str().is_some_and(sources::holds)),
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
    Ok(Some(CapturedSource { app: id.to_owned(), reference: capture_configured(root, id, &config).await? }))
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

fn confirm_versions(root: &Path, id: &str, draft: Option<&str>, released: Option<&str>) -> Result<()> {
    let mut db = database::open(root)?;
    let tx = db.transaction()?;
    record_versions(&tx, id, draft, released)?;
    tx.commit()?;
    Ok(())
}

pub(crate) async fn capture_configured(root: &Path, id: &str, config: &StorageConfig) -> Result<String> {
    let version = capture_version(root, id).await?;
    config.sources(id)?.put_source_object(&serde_json::to_vec(&version)?).await
}

pub async fn preserve(root: &Path, id: &str) -> Result<()> {
    let Some(reference) = capture(root, id).await? else {
        return Ok(());
    };
    confirm_versions(root, &reference.app, Some(&reference.reference), None)
}

pub struct ConfigurationReferences {
    pub(crate) draft: String,
    pub(crate) released: Option<String>,
}

pub async fn capture_configuration(root: &Path, id: &str) -> Result<Option<ConfigurationReferences>> {
    let Some(config) = StorageConfig::from_env()? else {
        return Ok(None);
    };
    capture_configuration_configured(root, id, &config).await.map(Some)
}

pub(crate) async fn capture_configuration_configured(
    root: &Path,
    id: &str,
    config: &StorageConfig,
) -> Result<ConfigurationReferences> {
    let draft = capture_version(root, id).await?;
    let released = if draft.installed.is_some() {
        let previous = load_released(root, id).await?;
        Some(configured_release(&draft, previous)?)
    } else {
        None
    };
    let repository = config.sources(id)?;
    let released = match released {
        Some(released) => Some(repository.put_source_object(&serde_json::to_vec(&released)?).await?),
        None => None,
    };
    let draft = repository.put_source_object(&serde_json::to_vec(&draft)?).await?;
    Ok(ConfigurationReferences { draft, released })
}

fn configured_release(draft: &Version, previous: Option<Version>) -> Result<Version> {
    let released = Version {
        version: draft.version,
        settings: draft.settings.clone(),
        source: previous.map(|version| version.source).unwrap_or_else(|| draft.source.clone()),
        installed: draft.installed.clone(),
    };
    released_document(&released)?;
    Ok(released)
}

pub fn confirm_configuration(root: &Path, id: &str, references: Option<&ConfigurationReferences>) -> Result<()> {
    let Some(references) = references else {
        return Ok(());
    };
    confirm_versions(root, id, Some(&references.draft), references.released.as_deref())
}

async fn load(config: &StorageConfig, id: &str, reference: &str) -> Result<Version> {
    let bytes = config.sources(id)?.read_source_object(reference).await?;
    let version: Version = serde_json::from_slice(&bytes).context("Saved source version is malformed.")?;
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
            && settings
                .directories
                .iter()
                .all(|path| directories.iter().any(|entry| entry.as_str() == Some(path.as_str()))),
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

/// Gives a staged app the draft saved at its point. People save drafts between two app
/// cuts, so only what both versions say about the published app must match the cut.
pub(crate) async fn stage_draft(
    config: &StorageConfig,
    root: &Path,
    id: &str,
    draft: &str,
    released: &str,
) -> Result<()> {
    let installed: Installed = serde_json::from_slice(&tokio::fs::read(layout::record(root, id)).await?)?;
    let draft_version = load(config, id, draft).await?;
    let released_version = load(config, id, released).await?;
    released_document(&released_version)?;
    for version in [&draft_version, &released_version] {
        let (_, mismatch) = draft_settings_with_recovered_publication(root, id, version, Some(&installed), true)?
            .context("The app cut has no release settings.")?;
        ensure!(!mismatch, "Saved source version does not match the confirmed publication.");
    }
    restore(root, id, &draft_version).await
}

fn check_candidate(settings: &Settings, installed: Option<&Installed>, version: &Version) -> Result<()> {
    let mut observed_settings = version.settings.clone();
    if crate::modules::same_recovered_state(&settings.modules, &observed_settings.modules) {
        observed_settings.modules.clone_from(&settings.modules);
    }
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
    Ok(sources::digest(files.iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice()))))
}

fn draft_settings_with_recovered_publication(
    root: &Path,
    id: &str,
    version: &Version,
    recovered: Option<&Installed>,
    inspect_database: bool,
) -> Result<Option<(Settings, bool)>> {
    let mut settings = version.settings.clone();
    let mut mismatch = false;
    if let Some(existing) = recovered {
        let local = Settings::read(root, id)?;
        let released = if inspect_database {
            sources::capture_released_state(root, id, &local, existing)?
        } else {
            // Startup may still have the previous process's files. Its release
            // metadata is a cache, so leave a legacy folder with no snapshot for
            // an explicit editor or recovery operation to resolve.
            let Some(released) = existing.released.as_ref().or(local.released.as_ref()) else {
                return Ok(None);
            };
            let mut released = released.clone();
            // The original Installed record still authenticates the S3 cut.
            // Compare its legacy option in the same form as the saved draft.
            if local.modules.get("files").is_some_and(|files| files["on"] == true && files["fileAccess"] == "app-users")
                && let Some(manifest) = released.manifest.as_object_mut()
                && manifest.get("fileAccess").is_some_and(|access| access == "app-users")
            {
                manifest.remove("fileAccess");
            }
            released
        };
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
                    || settings.released.as_ref().map(effective).transpose()? != Some(effective(&released)?)
            }
            None => true,
        };
        settings.released = Some(released);
        settings.modules = local.modules;
    }
    Ok(Some((settings, mismatch)))
}

pub(crate) fn validate_unpublished(id: &str, bytes: &[u8]) -> Result<()> {
    let version: Version = serde_json::from_slice(bytes)?;
    validate(&version, id)?;
    ensure!(
        version.installed.is_none() && version.settings.released.is_none(),
        "Source object for unpublished project {id} contains a deployment."
    );
    Ok(())
}

pub(crate) async fn restore_unpublished(root: &Path, id: &str, bytes: &[u8]) -> Result<()> {
    ensure!(!layout::folder(root, id).try_exists()?, "Duplicate app folder for draft {id}.");
    restore(root, id, &serde_json::from_slice(bytes)?).await
}

async fn restore(root: &Path, id: &str, version: &Version) -> Result<()> {
    restore_version(root, id, version, true, false).await
}

async fn restore_version(
    root: &Path,
    id: &str,
    version: &Version,
    inspect_database: bool,
    stored_build: bool,
) -> Result<()> {
    validate(version, id)?;
    let existing = crate::optional_file(tokio::fs::read(layout::record(root, id)).await)?
        .map(|bytes| serde_json::from_slice::<Installed>(&bytes))
        .transpose()?;
    let Some((settings, mismatch)) =
        draft_settings_with_recovered_publication(root, id, version, existing.as_ref(), inspect_database)?
    else {
        return Ok(());
    };
    let installed = existing.as_ref().or(version.installed.as_ref());
    let missing_build = installed.is_some() && !stored_build && !layout::dist(root, id).is_dir();
    if mismatch || missing_build {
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
        let db = open_catalogue(root)?;
        let saved = reference(&db, id, "draft")?;
        if saved.is_none() && crate::table_exists(&db, "projects")? {
            let project: bool =
                db.query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1)", [id], |row| row.get(0))?;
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

pub(crate) async fn restore_all(root: &Path, deleted: &std::collections::HashSet<String>, resumed: bool) -> Result<()> {
    let Some(config) = StorageConfig::from_env()? else {
        return Ok(());
    };
    let (entries, builds) = {
        let db = open_catalogue(root)?;
        let entries = crate::query_rows(
            &db,
            "SELECT project,kind,reference FROM source_versions ORDER BY project,kind",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
        )?;
        (entries, super::app_catalog::recoverable_builds(&db)?)
    };
    let pending = crate::app_recovery::storage::pending_app_enrollments(root)?
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    let mut entries =
        entries.into_iter().filter(|(id, _, _)| !pending.contains(id) && !deleted.contains(id)).peekable();
    while let Some((id, kind, reference)) = entries.next() {
        ensure!(
            crate::runtime::valid_app_id(&id) && crate::is_lower_sha256(&reference),
            "Invalid source version in the installation catalog."
        );
        if resumed
            && layout::settings(root, &id).is_file()
            && layout::record(root, &id).is_file()
            && (layout::dist(root, &id).is_dir() || builds.contains(&id))
        {
            continue;
        }
        let version = load(&config, &id, &reference).await?;
        if kind == "draft" {
            if entries.peek().is_some_and(|(next_id, next_kind, next_reference)| {
                *next_id == id && next_kind == "released" && *next_reference == reference
            }) {
                released_document(&version)?;
                entries.next();
            }
            restore_version(root, &id, &version, false, builds.contains(&id)).await?;
        } else {
            released_document(&version)?;
        }
    }
    Ok(())
}

pub(crate) const DISK_RELEASE: &str = "disk-release.json";

pub(crate) async fn stage_release(root: &Path, stage: &Path, id: &str) -> Result<()> {
    let released = load_released(root, id).await?.context("Missing confirmed published sources.")?;
    let draft = capture_version(stage, id).await?;
    let checked = configured_release(&draft, Some(released))?;
    crate::write_atomic(&layout::private(stage, id).join(DISK_RELEASE), &serde_json::to_vec(&checked)?).await?;
    Ok(())
}

pub async fn preserve_before_edit(root: &Path, id: &str) -> Result<()> {
    if !crate::copies::disk::selected() || !layout::record(root, id).is_file() {
        return Ok(());
    }
    let version = capture_version(root, id).await?;
    let path = layout::private(root, id).join(DISK_RELEASE);
    if released_document(&version).is_ok() {
        crate::write_atomic(&path, &serde_json::to_vec(&version)?).await?;
    } else {
        disk_release(&version, &path, id)?;
    }
    Ok(())
}

fn disk_release(draft: &Version, path: &Path, id: &str) -> Result<Version> {
    let previous: Version = serde_json::from_slice(&std::fs::read(path).with_context(|| format!(
        "App {id} has a saved draft that differs from its published source version. Recover its published sources before enabling S3 storage."
    ))?)?;
    validate(&previous, id)?;
    configured_release(draft, Some(previous))
}

pub async fn read_released(root: &Path, id: &str) -> Result<Option<Value>> {
    load_released(root, id).await?.as_ref().map(released_document).transpose()
}

async fn load_released(root: &Path, id: &str) -> Result<Option<Version>> {
    let Some(config) = StorageConfig::from_env()? else {
        return Ok(None);
    };
    let saved = {
        let db = open_catalogue(root)?;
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
    let version = load_released(root, id).await?.context("Published source reference is unavailable.")?;
    write_released_version(&version, &destination).await
}

fn export_destination(destination: &Path) -> Result<PathBuf> {
    let destination =
        if destination.is_absolute() { destination.to_path_buf() } else { std::env::current_dir()?.join(destination) };
    let parent = destination.parent().context("The build folder needs a parent directory.")?.canonicalize()?;
    Ok(parent.join(destination.file_name().context("Choose a new build folder name.")?))
}

async fn write_released_version(version: &Version, destination: &Path) -> Result<PathBuf> {
    let source = released_document(version)?;
    let released = version.settings.released.as_ref().context("Published settings are unavailable.")?;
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
    tokio::fs::create_dir(&destination)
        .await
        .context("Choose a new directory for the published sources. Existing directories are never replaced.")?;
    let staging = destination.join(format!(".sources-{}", uuid::Uuid::new_v4()));
    let result = async {
        sources::materialize_version(&staging, &settings.id, Some(&source), &settings, None).await?;
        tokio::fs::rename(layout::sources(&staging, &settings.id), destination.join("app")).await?;
        tokio::fs::rename(layout::settings(&staging, &settings.id), destination.join(layout::SETTINGS_FILE)).await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    let _ = tokio::fs::remove_dir_all(staging).await;
    result?;
    Ok(destination)
}

fn released_document(version: &Version) -> Result<Value> {
    let installed = version.installed.as_ref().context("Source version has no publication.")?;
    let released = version.settings.released.as_ref().context("Source version has no published settings.")?;
    let source = version.source.as_ref().context("Published source files are unavailable.")?;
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
    if !layout::settings(root, id).is_file() {
        return Ok(());
    }
    {
        let db = open_catalogue(root)?;
        if reference(&db, id, "draft")?.is_some() {
            return Ok(());
        }
    }
    let reference = capture_configured(root, id, config).await?;
    confirm_versions(root, id, Some(&reference), None)
}

fn configured_app(entry: std::fs::DirEntry) -> Result<Option<String>> {
    if !entry.file_type()?.is_dir() || !entry.path().join(layout::SETTINGS_FILE).is_file() {
        return Ok(None);
    }
    entry.file_name().into_string().map(Some).map_err(|_| anyhow::anyhow!("Invalid app folder name."))
}

pub(crate) async fn bootstrap_configured(
    root: &Path,
    config: &StorageConfig,
    recovered_app: Option<&str>,
) -> Result<()> {
    let apps = layout::apps(root);
    if !apps.is_dir() {
        return Ok(());
    }
    let mut prepared = Vec::new();
    for entry in std::fs::read_dir(apps)? {
        let Some(id) = configured_app(entry?)? else { continue };
        if super::saved_sources::holds(root, &id) {
            continue;
        }
        let version = capture_version(root, &id).await?;
        let published = version.installed.is_some();
        let draft = serde_json::to_vec(&version)?;
        let released = if published && released_document(&version).is_err() {
            let saved = disk_release(&version, &layout::private(root, &id).join(DISK_RELEASE), &id)?;
            Some(serde_json::to_vec(&saved)?)
        } else {
            None
        };
        prepared.push((id, published, draft, released));
    }
    for (id, published, bytes, separate) in prepared {
        let repository = config.sources(&id)?;
        let saved_draft = repository.put_source_object(&bytes).await?;
        let released = match separate {
            Some(data) => repository.put_source_object(&data).await?,
            None => saved_draft.clone(),
        };
        let previous_draft = if recovered_app == Some(id.as_str()) {
            let db = open_catalogue(root)?;
            reference(&db, &id, "draft")?
        } else {
            None
        };
        let draft = match previous_draft {
            Some(previous) => {
                let mut version = load(config, &id, &previous).await?;
                let current: Version = serde_json::from_slice(&bytes)?;
                version.settings.released = current.settings.released;
                version.settings.modules = current.settings.modules;
                version.installed = current.installed;
                repository.put_source_object(&serde_json::to_vec(&version)?).await?
            }
            None => saved_draft,
        };
        confirm_versions(root, &id, Some(&draft), published.then_some(released.as_str()))?;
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
    for entry in std::fs::read_dir(apps)? {
        let Some(id) = configured_app(entry?)? else { continue };
        let repository = config.sources(&id)?;
        let (draft, released) = {
            let db = open_catalogue(root)?;
            (reference(&db, &id, "draft")?, reference(&db, &id, "released")?)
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
        let reference = repository.put_source_object(&serde_json::to_vec(&version)?).await?;
        confirm_versions(
            root,
            &id,
            draft.is_none().then_some(reference.as_str()),
            (published && released.is_none()).then_some(reference.as_str()),
        )?;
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
        Settings::new(id, "Saved app", "saved-app", &source["manifest"]).write(root).await.unwrap();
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
                source_digest: Some(sources::digest_folder(&layout::sources(root, id)).await.unwrap()),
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
    async fn installation_draft_restores_sources_without_publishing_a_deployment() -> Result<()> {
        let original = root();
        let recovered = root();
        let id = "unpublished";
        let expected = seed(&original, id).await;
        let bytes = serde_json::to_vec(&capture_version(&original, id).await?)?;
        validate_unpublished(id, &bytes)?;
        assert!(validate_unpublished("other", &bytes).is_err());
        published(&original, id).await;
        assert!(validate_unpublished(id, &serde_json::to_vec(&capture_version(&original, id).await?)?).is_err());
        tokio::fs::remove_dir_all(&original).await?;
        restore_unpublished(&recovered, id, &bytes).await?;
        assert_eq!(sources::read(&recovered, id).await?.unwrap(), expected);
        assert!(!layout::record(&recovered, id).exists());
        assert!(!layout::database(&recovered, id).exists());
        assert!(restore_unpublished(&recovered, id, &bytes).await.is_err());
        tokio::fs::remove_dir_all(recovered).await?;
        Ok(())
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
        assert_eq!(std::fs::read(layout::sources(&recovered, id).join("public/image.bin")).unwrap(), [0, 255, 128]);
        assert_eq!(std::fs::read(layout::sources(&recovered, id).join("empty.txt")).unwrap(), b"");
        assert!(layout::sources(&recovered, id).join("empty/nested").is_dir());
        let settings = Settings::read(&recovered, id).unwrap();
        assert_eq!(settings.name, "Draft app");
        assert_eq!(settings.released.as_ref().unwrap().actions, "published actions");
        assert_eq!(settings.released.as_ref().unwrap().schema_sql, "CREATE TABLE published(id INTEGER);");
        assert_eq!(settings.released.as_ref().unwrap().visibility, "private");
        assert!(!layout::database(&recovered, id).exists());
        assert!(!layout::dist(&recovered, id).exists());
        assert!(layout::private(&recovered, id).join(REBUILD_PENDING).is_file());
        assert_eq!(published_version.source.unwrap()["files"]["index.html"], "released page");
        restore(&recovered, id, &version).await.unwrap();
        assert_eq!(sources::read(&recovered, id).await.unwrap().unwrap(), draft);
        tokio::fs::remove_dir_all(recovered).await.unwrap();
    }

    #[tokio::test]
    async fn startup_source_materialization_uses_release_metadata_without_opening_sqlite() -> Result<()> {
        let root = root();
        let id = "app_dormant_sources";
        seed(&root, id).await;
        published(&root, id).await;
        let mut settings = Settings::read(&root, id)?;
        settings.released.as_mut().unwrap().schema_sql.clear();
        settings.write(&root).await?;
        let mut installed: Installed = serde_json::from_slice(&std::fs::read(layout::record(&root, id))?)?;
        installed.released = settings.released.clone();
        let published_record = serde_json::to_vec_pretty(&installed)?;
        std::fs::write(layout::record(&root, id), &published_record)?;
        let version = capture_version(&root, id).await?;

        let database = layout::database(&root, id);
        std::fs::create_dir_all(database.parent().unwrap())?;
        std::fs::write(&database, b"not SQLite")?;
        assert!(restore(&root, id, &version).await.is_err());
        restore_version(&root, id, &version, false, false).await?;
        assert_eq!(std::fs::read(&database)?, b"not SQLite");
        assert_eq!(std::fs::read(layout::record(&root, id))?, published_record);
        assert_eq!(sources::read(&root, id).await?, version.source);
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn incomplete_materialization_can_repeat_without_changing_rows() {
        let original = root();
        let recovered = root();
        let id = "app_retry";
        let source = seed(&original, id).await;
        let version = capture_version(&original, id).await.unwrap();
        tokio::fs::create_dir_all(layout::settings(&recovered, id)).await.unwrap();
        tokio::fs::create_dir_all(layout::data(&recovered, id)).await.unwrap();
        let db = Connection::open(layout::database(&recovered, id)).unwrap();
        db.execute_batch("CREATE TABLE retained(value TEXT); INSERT INTO retained VALUES('same row');").unwrap();
        assert!(restore(&recovered, id, &version).await.is_err());
        tokio::fs::remove_dir(layout::settings(&recovered, id)).await.unwrap();
        restore(&recovered, id, &version).await.unwrap();
        assert_eq!(sources::read(&recovered, id).await.unwrap().unwrap(), source);
        assert_eq!(db.query_row("SELECT value FROM retained", [], |row| row.get::<_, String>(0)).unwrap(), "same row");
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM sqlite_schema WHERE name='published'", [], |row| row.get::<_, u64>(0))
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
        Settings::new(id, "Empty", "empty", &json!({"version":1,"visibility":"private"}))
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
        assert!(layout::sources(&recovered, id).join("empty/nested").is_dir());
        tokio::fs::remove_dir_all(original).await.unwrap();
        tokio::fs::remove_dir_all(recovered).await.unwrap();
    }

    #[tokio::test]
    async fn a_source_save_captures_the_new_metadata_before_confirming_the_revision() {
        let root = root();
        let id = "app_legacy_source";
        let mut next = seed(&root, id).await;
        let legacy = layout::private(&root, id).join("sources.json");
        tokio::fs::write(&legacy, br#"{"name":"Legacy draft","directories":["legacy-empty"]}"#).await.unwrap();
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
        db.execute_batch(
            "CREATE TABLE projects(id TEXT PRIMARY KEY, sources INTEGER); INSERT INTO projects VALUES('app_refs',3);",
        )
        .unwrap();
        let old = "a".repeat(64);
        let new = CapturedSource { app: "app_refs".into(), reference: "b".repeat(64) };
        let tx = db.transaction().unwrap();
        record_versions(&tx, "app_refs", Some(&old), Some(&old)).unwrap();
        tx.commit().unwrap();
        {
            let tx = db.transaction().unwrap();
            record_draft(&tx, Some(&new)).unwrap();
            assert_eq!(tx.execute("UPDATE projects SET sources=4 WHERE id='app_refs' AND sources=2", []).unwrap(), 0);
        }
        assert_eq!(reference(&db, "app_refs", "draft").unwrap().as_deref(), Some(old.as_str()));
        db.execute_batch("CREATE TRIGGER refuse_revision BEFORE UPDATE ON projects BEGIN SELECT RAISE(ABORT,'injected revision failure'); END;").unwrap();
        {
            let tx = db.transaction().unwrap();
            record_versions(&tx, &new.app, Some(&new.reference), Some(&new.reference)).unwrap();
            assert!(tx.execute("UPDATE projects SET sources=4 WHERE id='app_refs'", []).is_err());
        }
        assert_eq!(reference(&db, "app_refs", "draft").unwrap().as_deref(), Some(old.as_str()));
        assert_eq!(reference(&db, "app_refs", "released").unwrap().as_deref(), Some(old.as_str()));
        assert_eq!(db.query_row("SELECT sources FROM projects", [], |row| row.get::<_, u64>(0)).unwrap(), 3);
    }

    #[tokio::test]
    async fn opening_a_draft_after_rebuild_keeps_new_bundle_hashes_without_a_hold() -> Result<()> {
        let root = root();
        std::fs::create_dir_all(&root)?;
        let id = "app_rebuild_then_read";
        let state = crate::AppState::for_test(&root);
        let bundle = "export function handle() { return new Response('published'); }";
        let mut payload = crate::functions::tests::release(id, bundle);
        payload["project"]["files"]["schema.sql"] = json!("CREATE TABLE IF NOT EXISTS retained(body TEXT);");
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
        let old_server = saved.settings.released.as_ref().unwrap().server.clone().unwrap();
        std::fs::create_dir_all(layout::data(&root, id))?;
        let db = Connection::open(layout::database(&root, id))?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS retained(body TEXT); INSERT INTO retained VALUES('kept');")?;
        drop(db);
        std::fs::remove_dir_all(layout::dist(&root, id))?;
        std::fs::remove_dir_all(layout::server(&root, id))?;
        let marker = layout::private(&root, id).join(REBUILD_PENDING);
        std::fs::write(&marker, "{}")?;
        state.deployments.write().await.clear();
        input.initial_modules = None;
        input.artifact.files.insert("index.html".into(), "<p>rebuilt page</p>".into());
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
        sources::materialize_version(&recovered, id, saved.source.as_ref(), &saved.settings, saved.installed.as_ref())
            .await?;
        std::fs::create_dir_all(layout::data(&recovered, id))?;
        std::fs::copy(layout::database(&root, id), layout::database(&recovered, id))?;
        let recovered_marker = layout::private(&recovered, id).join(REBUILD_PENDING);
        std::fs::write(&recovered_marker, "{}")?;
        assert!(
            crate::deployments::retain_recovered_build(&layout::folder(&root, id), &layout::folder(&recovered, id), id)
                .await?
        );
        restore(&recovered, id, &saved).await?;
        assert!(!recovered_marker.exists());
        assert_eq!(Settings::read(&recovered, id)?.released.unwrap().server.unwrap(), rebuilt);
        assert!(
            crate::functions::read_artifact_with_metadata(&layout::server(&recovered, id), Some(&rebuilt))?.is_some()
        );
        assert_eq!(sources::read(&recovered, id).await?.unwrap(), draft);
        let recovered_db = Connection::open(layout::database(&recovered, id))?;
        assert_eq!(recovered_db.query_row("SELECT body FROM retained", [], |row| row.get::<_, String>(0))?, "kept");
        drop(recovered_db);
        tokio::fs::remove_dir_all(recovered).await?;
        restore(&root, id, &saved).await?;
        assert!(!marker.exists());
        let reopened = Settings::read(&root, id)?.released.unwrap().server.unwrap();
        assert_eq!(reopened, rebuilt);
        let installed: Installed = serde_json::from_slice(&std::fs::read(layout::record(&root, id))?)?;
        assert_eq!(installed.released.unwrap().server.unwrap(), rebuilt);
        assert_eq!(sources::read(&root, id).await?.unwrap(), draft);
        let db = Connection::open(layout::database(&root, id))?;
        assert_eq!(db.query_row("SELECT body FROM retained", [], |row| row.get::<_, String>(0))?, "kept");
        drop(db);
        assert_eq!(crate::load_deployments(&root, "http://localhost").await?.len(), 1);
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
        assert_eq!(write_released_version(&version, &output).await.unwrap(), output.canonicalize().unwrap());
        assert_eq!(std::fs::read(output.join("app/public/image.bin")).unwrap(), [0, 255, 128]);
        assert_eq!(std::fs::read(output.join("app/empty.txt")).unwrap(), b"");
        assert!(output.join("app/empty/nested").is_dir());
        let exported: Value = serde_json::from_slice(&std::fs::read(output.join("konae.json")).unwrap()).unwrap();
        assert_eq!(exported["name"], "Saved app");
        assert_eq!(exported["visibility"], "private");
        assert!(!output.join(".konae").exists());
        assert!(!output.join("data").exists());
        assert_eq!(sources::read(&root, id).await.unwrap().unwrap(), draft);
        tokio::fs::write(output.join("keep.txt"), "owner file").await.unwrap();
        assert!(write_released_version(&version, &output).await.is_err());
        assert_eq!(std::fs::read_to_string(output.join("keep.txt")).unwrap(), "owner file");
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
        let installed = serde_json::from_slice(&std::fs::read(layout::record(&root, id)).unwrap()).unwrap();
        let mut deployment = settings.deployment(installed, "http://localhost");
        deployment.modules.get_mut("files").unwrap()["on"] = json!(true);
        deployment.contact_email = Some("owner@example.test".into());
        crate::persist_deployment(&crate::AppState::for_test(&root), &deployment).await.unwrap();
        let draft = capture_version(&root, id).await.unwrap();
        assert!(configured_release(&draft, None).is_err());
        let released = configured_release(&draft, Some(old)).unwrap();
        let document = released_document(&released).unwrap();
        let output = root.join("rebuild");
        write_released_version(&released, &output).await.unwrap();
        let exported: Value =
            serde_json::from_slice(&std::fs::read(output.join(layout::SETTINGS_FILE)).unwrap()).unwrap();
        assert_eq!(exported["directories"], document["directories"]);
        assert_eq!(exported["sourceEncodings"], document["encodings"]);
        assert!(exported["sourceEncodings"].get("draft.bin").is_none());
        assert!(output.join("app/empty/nested").is_dir());
        assert!(!output.join("app/draft-only").exists());
        assert_eq!(draft.settings.directories, ["draft-only"]);
        assert_eq!(document["files"]["index.html"], "released page");
        assert_eq!(document["files"]["schema.sql"], "CREATE TABLE published(id INTEGER);");
        assert_eq!(released.settings.modules["files"]["on"], true);
        assert_eq!(released.settings.released.as_ref().unwrap().contact_email.as_deref(), Some("owner@example.test"));
        restore(&restored, id, &draft).await.unwrap();
        let restored_draft = sources::read(&restored, id).await.unwrap().unwrap();
        assert_eq!(restored_draft["files"]["index.html"], "draft page");
        assert_eq!(restored_draft["files"]["draft.bin"], "QQ==");
        assert_eq!(restored_draft["encodings"]["draft.bin"], "base64");
        assert_eq!(Settings::read(&restored, id).unwrap().modules["files"]["on"], true);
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
    async fn publication_check_accepts_only_missing_disabled_module_defaults() -> Result<()> {
        let root = root();
        let id = "app_before_search";
        seed(&root, id).await;
        published(&root, id).await;
        let mut saved = capture_version(&root, id).await?;
        let mut restored = saved.settings.clone();
        for name in ["ocr", "search"] {
            assert_eq!(saved.settings.modules.remove(name), Some(json!({"on": false})));
        }
        let check = |settings: &Settings| check_candidate(settings, saved.installed.as_ref(), &saved);
        check(&restored)?;
        for changed in [json!({"on": true}), json!({"on": false, "extra": true})] {
            restored.modules.insert("search".into(), changed);
            assert!(check(&restored).is_err());
        }
        restored.modules.insert("search".into(), json!({"on": false}));
        restored.modules.insert("unknown".into(), json!({"on": false}));
        assert!(check(&restored).is_err());
        restored.modules.remove("unknown");
        restored.name.push('!');
        assert!(check(&restored).is_err());
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_version_saved_with_closed_signup_matches_its_publication() -> Result<()> {
        let root = root();
        let id = "app_before_029";
        seed(&root, id).await;
        published(&root, id).await;
        let current = capture_version(&root, id).await?;
        assert_eq!(current.settings.signup_policy.mode, crate::SignupMode::Invitation);
        let mut saved = serde_json::to_value(&current)?;
        for policy in [
            "/settings/signupPolicy",
            "/settings/modules/auth/signupPolicy",
            "/settings/released/signupPolicy",
            "/installed/released/signupPolicy",
        ] {
            saved.pointer_mut(policy).context(policy)?["mode"] = json!("closed");
        }
        check_candidate(&current.settings, current.installed.as_ref(), &serde_json::from_value(saved.clone())?)?;
        saved["settings"]["modules"]["auth"]["signupPolicy"]["mode"] = json!("open");
        assert!(
            check_candidate(&current.settings, current.installed.as_ref(), &serde_json::from_value(saved)?).is_err()
        );
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn startup_accepts_only_redundant_legacy_file_access() -> Result<()> {
        let root = root();
        let id = "app_legacy_files";
        seed(&root, id).await;
        published(&root, id).await;
        let mut settings = Settings::read(&root, id)?;
        settings.modules.insert("files".into(), json!({"on": true, "fileAccess": "app-users"}));
        settings.write(&root).await?;
        let version = capture_version(&root, id).await?;
        let mut installed = version.installed.clone().unwrap();
        installed.released.as_mut().unwrap().manifest["fileAccess"] = json!("app-users");
        let compare = |version: &Version, installed: &Installed| {
            draft_settings_with_recovered_publication(&root, id, version, Some(installed), false).unwrap().unwrap()
        };
        let (draft, mismatch) = compare(&version, &installed);
        assert!(!mismatch);
        assert!(draft.released.unwrap().manifest.get("fileAccess").is_none());
        assert_eq!(installed.released.as_ref().unwrap().manifest["fileAccess"], "app-users");

        settings.modules.insert("files".into(), json!({"on": true, "fileAccess": null}));
        settings.write(&root).await?;
        let restricted = capture_version(&root, id).await?;
        assert!(compare(&restricted, &installed).1);
        assert!(compare(&version, &installed).1);

        settings.modules.insert("files".into(), json!({"on": false, "fileAccess": "app-users"}));
        settings.write(&root).await?;
        let disabled = capture_version(&root, id).await?;
        assert!(compare(&disabled, &installed).1);
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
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
        std::fs::write(layout::record(&root, id), serde_json::to_vec(&installed).unwrap()).unwrap();
        tokio::fs::create_dir_all(layout::dist(&root, id)).await.unwrap();
        tokio::fs::write(layout::dist(&root, id).join("index.html"), "new published build").await.unwrap();
        restore(&root, id, &old).await.unwrap();
        let settings = Settings::read(&root, id).unwrap();
        assert_eq!(settings.released.unwrap().actions, "new published actions");
        assert_eq!(settings.modules["files"]["on"], true);
        let installed: Installed = serde_json::from_slice(&std::fs::read(layout::record(&root, id)).unwrap()).unwrap();
        assert_eq!(installed.source_digest.as_deref(), Some("new-published-source"));
        assert_eq!(installed.actions, "new published actions");
        let marker: Value =
            serde_json::from_slice(&std::fs::read(layout::private(&root, id).join(REBUILD_PENDING)).unwrap()).unwrap();
        assert_eq!(marker["sourceVersionMismatch"], true);
        assert_eq!(sources::read(&root, id).await.unwrap().unwrap()["files"]["actions.json"], "published actions");
        assert!(crate::load_deployments(&root, "http://localhost").await.unwrap().is_empty());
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
