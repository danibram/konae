use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use konae_backup::database_log::{AppCutPackage, AppCutReuse, PreparedAppCut, Repository};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::{
    Installed, ReleasedSettings, Settings, copies, file_store::FileStore, layout, modules,
    temporary::TemporaryDirectory,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredBlob {
    pub id: String,
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
}

fn app_cut_scratch(root: &Path) -> Result<TemporaryDirectory> {
    fs::create_dir_all(root)?;
    Ok(TemporaryDirectory::create(root, ".app-cut-")?)
}

#[derive(Default)]
pub(crate) struct BlobChange<'a> {
    pub new_blob: Option<modules::BlobReference>,
    pub files_index: Option<&'a [Value]>,
}

pub async fn prepare(
    repository: &Repository,
    root: &Path,
    app_id: &str,
    files: &dyn FileStore,
    previous: Option<AppCutReuse>,
) -> Result<PreparedAppCut> {
    prepare_with_blob_change(
        repository,
        root,
        app_id,
        files,
        previous,
        BlobChange::default(),
    )
    .await
}

pub(crate) async fn prepare_with_blob_change(
    repository: &Repository,
    root: &Path,
    app_id: &str,
    files: &dyn FileStore,
    previous: Option<AppCutReuse>,
    change: BlobChange<'_>,
) -> Result<PreparedAppCut> {
    ensure!(crate::runtime::valid_app_id(app_id), "App ID is invalid.");
    let app_folder = layout::folder(root, app_id);
    let settings = Settings::read(root, app_id).context("App settings are unavailable.")?;
    let installed: Installed = serde_json::from_slice(
        &fs::read(layout::record(root, app_id)).context("Installed app record is unavailable.")?,
    )
    .context("Installed app record is invalid.")?;
    let released = published_settings(&settings, &installed)?;
    let release_at = released_at(&installed, released);
    if app_folder.join("dist").is_dir() {
        artifact_digests(&app_folder, released)?;
    }
    let permissions_sha256 = permissions_digest(&settings, &installed, released)?;
    let schema_sha256 = crate::digest(released.schema_sql.as_bytes());
    let sources_digest = crate::sources::digest_folder(&layout::sources(root, app_id)).await?;
    let mut file_refs = modules::blob_references_in_data_dir(&layout::data(root, app_id))?;
    if let Some(blob) = change.new_blob {
        ensure!(
            file_refs.iter().all(|existing| existing.id != blob.id),
            "App cut already references the new blob {}.",
            blob.id
        );
        file_refs.push(blob);
    }

    let scratch = app_cut_scratch(root)?;
    let captured_app = layout::folder(&scratch.0, app_id);
    copy_app_tree(&app_folder, &captured_app)?;
    snapshot_app_databases(
        &layout::data(root, app_id),
        &layout::data(&scratch.0, app_id),
    )?;
    let (file_versions, reused_files) = capture_files(
        files,
        app_id,
        &file_refs,
        &layout::files(root, app_id),
        &layout::files(&scratch.0, app_id),
        previous.as_ref(),
        change.files_index,
    )
    .await?;

    let metadata = json!({
        "appId": app_id,
        "artifactVersion": installed.artifact_version,
        "buildsOmitted": true,
        "publishedRevision": release_at,
        "releasedAt": release_at,
        "sourcesDigest": sources_digest,
        "permissionsSha256": permissions_sha256,
        "permissionModules": settings.modules.keys().collect::<Vec<_>>(),
        "publishedSchemaSha256": schema_sha256,
        "fileStoreVersions": file_versions,
    });

    repository
        .prepare_app_cut_reusing(
            &scratch.0,
            metadata,
            release_at,
            &permissions_sha256,
            previous.as_ref().map(|cut| (cut, reused_files)),
        )
        .await
}

pub fn validate_restored(
    staging_root: &Path,
    app_id: &str,
    package: &AppCutPackage,
    replayed_database: &Path,
) -> Result<()> {
    ensure!(crate::runtime::valid_app_id(app_id), "App ID is invalid.");
    ensure!(
        package.version == 1,
        "App-cut package version is not supported."
    );
    ensure!(
        package.metadata["appId"].as_str() == Some(app_id),
        "App-cut manifest names a different app."
    );
    let app_folder = layout::folder(staging_root, app_id);
    let settings =
        Settings::read(staging_root, app_id).context("Restored app settings are invalid.")?;
    let installed: Installed = serde_json::from_slice(
        &fs::read(layout::record(staging_root, app_id))
            .context("Restored Installed record is missing.")?,
    )
    .context("Restored Installed record is invalid.")?;
    ensure!(
        settings.id == app_id,
        "Restored settings name a different app."
    );
    let released = published_settings(&settings, &installed)?;
    let release_at = released_at(&installed, released);
    ensure!(
        package.metadata["releasedAt"].as_u64() == Some(release_at)
            && package.metadata["publishedRevision"].as_u64() == Some(release_at),
        "App-cut release timestamp differs from the Installed record."
    );
    ensure!(
        package.metadata["artifactVersion"].as_str() == Some(installed.artifact_version.as_str()),
        "App-cut artifact version differs from the Installed record."
    );
    if package.metadata["buildsOmitted"].as_bool() == Some(true) {
        ensure!(
            !app_folder.join("dist").exists() && !app_folder.join("server").exists(),
            "A rebuild-only app cut must not include executable artifacts."
        );
    } else {
        let artifacts = artifact_digests(&app_folder, released)?;
        ensure!(
            package.metadata["artifactSha256"].as_str() == Some(artifacts.static_sha256.as_str())
                && package.metadata["serverArtifactSha256"].as_str()
                    == artifacts.server_sha256.as_deref()
                && package.metadata["serverArtifactDigests"] == json!(artifacts.server_hashes),
            "Restored Build Artifact digests differ from the published records."
        );
    }
    let sources_digest = source_digest_sync(&layout::sources(staging_root, app_id))?;
    ensure!(
        package.metadata["sourcesDigest"].as_str() == Some(sources_digest.as_str()),
        "Restored app sources differ from the app cut."
    );
    verify_permissions(&layout::settings(staging_root, app_id), &package.metadata, &settings, &installed, released)?;
    let schema_sha256 = crate::digest(released.schema_sql.as_bytes());
    ensure!(
        package.metadata["publishedSchemaSha256"].as_str() == Some(schema_sha256.as_str()),
        "Published schema digest differs from the app cut."
    );
    validate_package_files(staging_root, app_id, package)?;
    validate_identity(
        &layout::identity(staging_root, app_id),
        &layout::files(staging_root, app_id),
        modules::is_on(&settings.modules, "auth"),
    )?;
    validate_database(replayed_database, &released.schema_sql)?;
    validate_files(staging_root, app_id, replayed_database, package)?;
    if package.metadata["buildsOmitted"].as_bool() == Some(true) {
        fs::create_dir_all(app_folder.join(".konae"))?;
        fs::write(
            app_folder.join(".konae/rebuild-pending.json"),
            serde_json::to_vec(&json!({
                "version": 1, "appId": app_id, "artifactVersion": installed.artifact_version,
                "publishedRevision": release_at,
            }))?,
        )?;
    }
    Ok(())
}

pub fn install(stage_app_folder: &Path, app_folder: &Path) -> Result<()> {
    ensure!(
        stage_app_folder.is_dir(),
        "Validated app staging folder is missing."
    );
    if app_folder.exists() {
        ensure!(
            app_folder.is_dir() && fs::read_dir(app_folder)?.next().is_none(),
            "App install destination is not empty."
        );
        fs::remove_dir(app_folder)?;
    }
    let parent = app_folder
        .parent()
        .context("App install destination has no parent.")?;
    fs::create_dir_all(parent)?;
    fs::rename(stage_app_folder, app_folder).context("App folder could not be installed.")?;
    crate::files::invalidate_file_indexes(app_folder);
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn verified_file_blobs(
    root: &Path,
    app_id: &str,
    replayed_database: &Path,
    package: &AppCutPackage,
) -> Result<Vec<RestoredBlob>> {
    let files_dir = layout::files(root, app_id);
    let references = references_for_database(replayed_database, &files_dir)?;
    let versions = package.metadata["fileStoreVersions"]
        .as_object()
        .context("App-cut manifest has no Files version inventory.")?;
    ensure!(
        versions.len() == references.len(),
        "App-cut Files version inventory does not match its referenced blobs."
    );
    let package_files = package
        .files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect::<HashMap<_, _>>();
    let mut blobs = Vec::with_capacity(references.len());
    for reference in references {
        ensure!(
            versions.contains_key(&reference.id),
            "App-cut manifest omits a Files object version."
        );
        let path = files_dir.join(format!("{}.blob", reference.id));
        let (size, sha256) = copies::checksum_file(&path)
            .with_context(|| format!("Restored Files blob {} is missing.", reference.id))?;
        ensure!(
            size == reference.size,
            "Restored Files blob {} has the wrong size.",
            reference.id
        );
        let relative = format!("apps/{app_id}/data/files/{}.blob", reference.id);
        let manifest_file = package_files.get(relative.as_str()).with_context(|| {
            format!(
                "App-cut manifest does not include Files blob {}.",
                reference.id
            )
        })?;
        ensure!(
            manifest_file.size == size && manifest_file.sha256 == sha256,
            "Restored Files blob {} differs from its authenticated object.",
            reference.id
        );
        blobs.push(RestoredBlob {
            id: reference.id,
            path,
            size,
            sha256,
        });
    }
    blobs.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(blobs)
}

pub async fn publish_verified_file_blobs(
    root: &Path,
    app_id: &str,
    replayed_database: &Path,
    package: &AppCutPackage,
    files: &dyn FileStore,
) -> Result<()> {
    for blob in verified_file_blobs(root, app_id, replayed_database, package)? {
        files.put(app_id, &blob.id, &blob.path).await?;
        let stored = files
            .get_for_copy(app_id, &blob.id)
            .await?
            .with_context(|| {
                format!(
                    "Restored Files blob {} is absent from its FileStore.",
                    blob.id
                )
            })?;
        let (stored_blob, _) = stored;
        ensure!(
            stored_blob.length == blob.size,
            "Restored Files blob {} changed size in its FileStore.",
            blob.id
        );
        let digest = digest_async(stored_blob.reader).await?;
        ensure!(
            digest == blob.sha256,
            "Restored Files blob {} changed in its FileStore.",
            blob.id
        );
    }
    Ok(())
}

struct ArtifactDigests {
    static_sha256: String,
    server_sha256: Option<String>,
    server_hashes: BTreeMap<String, String>,
}

fn artifact_digests(app_folder: &Path, released: &ReleasedSettings) -> Result<ArtifactDigests> {
    let dist = crate::folder::read_dist(&app_folder.join("dist"))?;
    ensure!(!dist.is_empty(), "Published static artifact is missing.");
    let static_sha256 = crate::folder::version_of(&dist);
    ensure!(
        released.artifact_digest.as_deref() == Some(static_sha256.as_str()),
        "Published static artifact digest differs from its Deployment record."
    );
    let published = match (
        &released.server,
        crate::functions::read_artifact(&app_folder.join("server"))?,
    ) {
        (None, None) => None,
        (Some(expected), Some(artifact)) => {
            let actual =
                crate::functions::validate_artifact(Some(&expected.manifest), Some(&artifact))
                    .map_err(anyhow::Error::new)?
                    .context("Published Server Artifact is missing.")?;
            ensure!(
                &actual == expected,
                "Published Server Artifact differs from its Deployment record."
            );
            Some(actual)
        }
        _ => anyhow::bail!("Published Server Artifact differs from its Deployment record."),
    };
    let server_sha256 = match published.as_ref() {
        Some(artifact) => Some(crate::digest(&serde_json::to_vec(artifact)?)),
        None => None,
    };
    let server_hashes = published
        .map(|artifact| artifact.hashes)
        .unwrap_or_default();
    Ok(ArtifactDigests {
        static_sha256,
        server_sha256,
        server_hashes,
    })
}

fn published_settings<'a>(
    settings: &'a Settings,
    installed: &'a Installed,
) -> Result<&'a ReleasedSettings> {
    installed
        .released
        .as_ref()
        .or(settings.released.as_ref())
        .context("Published app settings are missing.")
}

fn released_at(installed: &Installed, released: &ReleasedSettings) -> u64 {
    installed
        .released_at
        .or(released.released_at)
        .unwrap_or(installed.created_at)
}

fn permissions_digest(
    settings: &Settings,
    installed: &Installed,
    released: &ReleasedSettings,
) -> Result<String> {
    let permissions = json!({
        "actions": &installed.actions,
        "manifest": &released.manifest,
        "modules": &settings.modules,
        "server": &released.server,
        "signInMethods": &released.sign_in_methods,
        "signupPolicy": &released.signup_policy,
        "visibility": &released.visibility,
    });
    Ok(crate::digest(&serde_json::to_vec(&permissions)?))
}

const CUT_MODULES_015: &[&str] = &["actions", "auth", "calls", "documents", "file-intake", "files", "functions", "http", "mcp", "seo"];
const CUT_MODULES_016: &[&str] = &["actions", "auth", "calls", "documents", "file-intake", "files", "functions", "http", "mcp", "ocr", "search", "seo"];

fn verify_permissions(
    settings_path: &Path,
    metadata: &Value,
    settings: &Settings,
    installed: &Installed,
    released: &ReleasedSettings,
) -> Result<()> {
    let mismatch = "Restored permissions differ from the app cut.";
    let expected = metadata["permissionsSha256"].as_str().context(mismatch)?;
    if permissions_digest(settings, installed, released)? == expected { return Ok(()); }

    let stored: Value = serde_json::from_slice(&fs::read(settings_path)?)?;
    let recorded: Vec<String>;
    let schemas: Vec<Vec<&str>> = if let Some(value) = metadata.get("permissionModules") {
        recorded = serde_json::from_value(value.clone()).context(mismatch)?;
        vec![recorded.iter().map(String::as_str).collect()]
    } else {
        vec![CUT_MODULES_016.to_vec(), CUT_MODULES_015.to_vec()]
    };
    for schema in schemas {
        let mut historical = settings.clone();
        let omitted_is_disabled = settings.modules.iter().all(|(name, value)| {
            schema.contains(&name.as_str())
                || (stored["modules"].get(name).is_none() && value["on"].as_bool() == Some(false))
        });
        if !omitted_is_disabled || !schema.iter().all(|name| settings.modules.contains_key(*name)) {
            continue;
        }
        historical.modules.retain(|name, _| schema.contains(&name.as_str()));
        if permissions_digest(&historical, installed, released)? == expected { return Ok(()); }
    }
    anyhow::bail!("{mismatch}")
}

fn copy_app_tree(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)?;
    copy_directory(source, target, Path::new(""))
}

fn copy_directory(source: &Path, target: &Path, relative: &Path) -> Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .context("App folder contains a non-UTF-8 path.")?;
        let child_relative = relative.join(name);
        if excluded_app_path(&child_relative) {
            continue;
        }
        ensure!(!kind.is_symlink(), "App folder contains a symbolic link.");
        let child_target = target.join(name);
        if kind.is_dir() {
            fs::create_dir_all(&child_target)?;
            copy_directory(&entry.path(), &child_target, &child_relative)?;
        } else if kind.is_file() {
            if !excluded_database_file(&child_relative) {
                fs::copy(entry.path(), &child_target)?;
            }
        } else {
            anyhow::bail!("App folder contains a non-regular file.");
        }
    }
    Ok(())
}

fn excluded_app_path(path: &Path) -> bool {
    let parts = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>();
    let source_generated = parts.first() == Some(&"app")
        && parts
            .iter()
            .skip(1)
            .any(|part| part.starts_with('.') || *part == "node_modules");
    let staged_artifact = parts.first() == Some(&".konae")
        && parts
            .get(1)
            .is_some_and(|part| part.starts_with("dist-") || part.starts_with("server-"));
    matches!(parts.first(), Some(&"dist" | &"server"))
        || parts.starts_with(&[".konae", "backups"])
        || parts == [".konae", "function-traces.jsonl"]
        || parts == [".konae", "rebuild-pending.json"]
        || staged_artifact
        || source_generated
        || parts.starts_with(&["data", "files"])
}

fn excluded_database_file(path: &Path) -> bool {
    let parts = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>();
    let in_data = parts.first() == Some(&"data");
    let old_release_image = parts.first() == Some(&".konae")
        && parts
            .get(1)
            .is_some_and(|name| name.starts_with("release-") && name.ends_with(".sqlite"));
    old_release_image
        || (in_data
            && parts.get(1).is_some_and(|name| {
                name.ends_with(".sqlite")
                    || name.ends_with(".sqlite-wal")
                    || name.ends_with(".sqlite-shm")
                    || name.ends_with(".sqlite-journal")
            }))
        || parts.last().is_some_and(|name| {
            name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with("-journal")
        })
}

fn snapshot_app_databases(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".sqlite") {
            ensure!(
                [
                    "database.sqlite",
                    "identity.sqlite",
                    crate::layout::SECRETS_DATABASE,
                    crate::usage::USAGE_DATABASE
                ]
                .contains(&name.as_ref()),
                "App data contains an unsupported SQLite database."
            );
        }
    }
    for name in [
        "identity.sqlite",
        crate::layout::SECRETS_DATABASE,
        crate::usage::USAGE_DATABASE,
    ] {
        let from = source.join(name);
        if !from.is_file() {
            continue;
        }
        let to = target.join(name);
        let fence = super::open_read_only(&from)?;
        copies::vacuum_into(&from, &to)
            .with_context(|| format!("Could not snapshot app data {name}."))?;
        fence.verify_read()?;
        drop(fence);
        if name == "identity.sqlite" {
            invalidate_sessions_and_links(&to)?;
        } else if name == crate::layout::SECRETS_DATABASE {
            invalidate_ftps_tickets(&to)?;
        }
    }
    Ok(())
}

pub(crate) fn invalidate_ftps_tickets(path: &Path) -> Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    let db = Connection::open(path)?;
    if table_exists(&db, "__konae_ftps_credentials")? {
        db.execute_batch(
            "PRAGMA journal_mode=DELETE; PRAGMA secure_delete=ON;
             BEGIN IMMEDIATE;
             DELETE FROM __konae_ftps_credentials WHERE kind='member';
             UPDATE __konae_ftps_credentials SET reserved_upload_id=NULL,reserved_at=NULL WHERE reserved_at IS NOT NULL;
             COMMIT;",
        )?;
    }
    Ok(())
}

fn invalidate_sessions_and_links(path: &Path) -> Result<()> {
    let db = Connection::open(path)?;
    db.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA secure_delete=ON;")?;
    for table in ["app_sessions", "account_challenges", "entry_links"] {
        if table_exists(&db, table)? {
            db.execute(&format!("DELETE FROM \"{table}\""), [])?;
        }
    }
    let integrity: String = db.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    ensure!(
        integrity == "ok",
        "App identity snapshot failed SQLite integrity_check."
    );
    Ok(())
}

fn table_exists(db: &Connection, table: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE lower(type)='table' AND lower(name)=lower(?1))",
        [table],
        |row| row.get(0),
    )?)
}

async fn capture_files(
    files: &dyn FileStore,
    app_id: &str,
    references: &[modules::BlobReference],
    source_directory: &Path,
    directory: &Path,
    previous: Option<&AppCutReuse>,
    next_index: Option<&[Value]>,
) -> Result<(BTreeMap<String, Option<String>>, Vec<String>)> {
    fs::create_dir_all(directory)?;
    let index: Vec<Value> = if let Some(index) = next_index {
        fs::write(
            directory.join("index.json"),
            serde_json::to_vec_pretty(index)?,
        )?;
        index.to_vec()
    } else {
        match fs::read(source_directory.join("index.json")) {
            Ok(index) => {
                let entries =
                    serde_json::from_slice(&index).context("App Files index is invalid.")?;
                fs::write(directory.join("index.json"), index)?;
                entries
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::write(directory.join("index.json"), b"[]")?;
                Vec::new()
            }
            Err(error) => return Err(error.into()),
        }
    };
    let indexed_hashes: HashMap<_, _> = index
        .iter()
        .filter_map(|file| Some((file["id"].as_str()?, file["sha256"].as_str()?)))
        .collect();
    let mut reused = Vec::new();
    let mut versions = BTreeMap::new();
    let previous_versions: BTreeMap<String, Option<String>> = previous
        .and_then(|cut| cut.metadata().get("fileStoreVersions"))
        .filter(|versions| !versions.is_null())
        .map(|versions| serde_json::from_value(versions.clone()))
        .transpose()?
        .unwrap_or_default();
    for reference in references {
        ensure!(
            crate::files::valid_file_id(&reference.id),
            "Files inventory contains an invalid ID."
        );
        let relative = format!("apps/{app_id}/data/files/{}.blob", reference.id);
        if let Some(previous) = previous
            && let Some(file) = previous.file(&relative)
            && file.size == reference.size
            && match indexed_hashes.get(reference.id.as_str()) {
                Some(expected) => file.sha256 == *expected,
                None => matches!(reference.module.as_str(), "documents" | "file-intake"),
            }
            && let Some(version) = previous_versions.get(&reference.id)
        {
            versions.insert(
                reference.id.clone(),
                version.clone(),
            );
            reused.push(relative);
            continue;
        }
        let (mut blob, version) = files
            .get_for_copy(app_id, &reference.id)
            .await?
            .with_context(|| format!("App Files blob {} is missing.", reference.id))?;
        ensure!(
            blob.length == reference.size,
            "App Files blob {} changed size during capture.",
            reference.id
        );
        let path = directory.join(format!("{}.blob", reference.id));
        let mut output = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await?;
        let copied = tokio::io::copy(&mut blob.reader, &mut output).await?;
        output.flush().await?;
        ensure!(
            copied == reference.size,
            "App Files blob {} ended early.",
            reference.id
        );
        versions.insert(reference.id.clone(), version);
    }
    Ok((versions, reused))
}

fn source_digest_sync(source: &Path) -> Result<String> {
    ensure!(source.is_dir(), "Restored app sources are missing.");
    let mut entries = Vec::new();
    visit_restored_files(
        source,
        |name| crate::sources::source_entry(&name.to_string_lossy()),
        "Restored app sources contain a symbolic link.",
        |relative, path| {
            entries.push((relative, fs::read(path)?));
            Ok(())
        },
    )?;
    Ok(crate::sources::digest(
        entries.iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice())),
    ))
}

fn validate_package_files(root: &Path, app_id: &str, package: &AppCutPackage) -> Result<()> {
    let app_prefix = format!("apps/{app_id}/");
    let mut expected = HashSet::new();
    for file in &package.files {
        ensure!(
            file.path.starts_with(&app_prefix),
            "App-cut manifest contains another app's files."
        );
        ensure!(
            expected.insert(file.path.as_str()),
            "App-cut manifest repeats a file path."
        );
        let path = root.join(&file.path);
        ensure!(
            crate::safe_relative_path(&file.path),
            "App-cut manifest contains an unsafe path."
        );
        let (size, digest) = copies::checksum_file(&path)
            .with_context(|| format!("App-cut file {} is missing.", file.path))?;
        ensure!(
            size == file.size && digest == file.sha256,
            "App-cut file {} failed its digest check.",
            file.path
        );
    }
    let actual = app_files(&layout::folder(root, app_id))?;
    ensure!(
        actual
            .iter()
            .all(|relative| expected.contains(format!("apps/{app_id}/{relative}").as_str()))
            && expected.len() == actual.len(),
        "Restored app folder does not match the authenticated file inventory."
    );
    Ok(())
}

fn app_files(root: &Path) -> Result<Vec<String>> {
    let mut output = Vec::new();
    visit_restored_files(root, |_| true, "Restored app folder contains a symbolic link.", |relative, _| {
        output.push(relative);
        Ok(())
    })?;
    output.sort();
    Ok(output)
}

fn visit_restored_files(
    root: &Path,
    include: impl Fn(&std::ffi::OsStr) -> bool,
    symlink_message: &str,
    mut visit: impl FnMut(String, PathBuf) -> Result<()>,
) -> Result<()> {
    crate::app_folders::tree::visit_entries(root, include, |entry, kind| {
        ensure!(!kind.is_symlink(), "{symlink_message}");
        if kind.is_file() {
            let path = entry.path();
            let relative = path.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
            visit(relative, path)?;
        }
        Ok(())
    })
}

pub(crate) fn verify_file_owners_against_identity(root: &Path, app_id: &str) -> Result<()> {
    let settings = Settings::read(root, app_id)?;
    let identity = layout::identity(root, app_id);
    let fence = super::open_read_only(&identity)?;
    validate_identity(
        &identity,
        &layout::files(root, app_id),
        modules::is_on(&settings.modules, "auth"),
    )?;
    fence.verify_read()
}

fn validate_identity(identity: &Path, files_dir: &Path, required: bool) -> Result<()> {
    let index: Vec<Value> = serde_json::from_slice(&fs::read(files_dir.join("index.json"))?)?;
    if !identity.is_file() {
        ensure!(
            !required,
            "Auth is enabled but the app identity database is missing."
        );
        ensure!(
            index.iter().all(|file| file.get("ownerId").is_none()),
            "Restored Files entry requires app identity."
        );
        return Ok(());
    }
    let db = Connection::open_with_flags(identity, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let integrity: String = db.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    ensure!(
        integrity == "ok",
        "Restored app identity failed SQLite integrity_check."
    );
    let users = table_exists(&db, "app_users")?;
    ensure!(
        !required || users,
        "Auth is enabled but app identity has no accounts table."
    );
    if users {
        for file in index {
            ensure!(
                file.get("ownerId").is_none_or(Value::is_string),
                "Restored Files entry has an invalid owner ID."
            );
            if let Some(owner) = file.get("ownerId").and_then(Value::as_str) {
                ensure!(
                    db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM app_users WHERE id=?1)",
                        [owner],
                        |row| row.get::<_, bool>(0)
                    )?,
                    "Restored Files entry names an account that is absent from app identity."
                );
            }
        }
    } else {
        ensure!(
            index.iter().all(|file| file.get("ownerId").is_none()),
            "Restored Files entry requires app identity."
        );
    }
    Ok(())
}

fn validate_database(database: &Path, schema_sql: &str) -> Result<()> {
    ensure!(database.is_file(), "Replayed business database is missing.");
    let db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let integrity: String = db.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    ensure!(
        integrity == "ok",
        "Replayed business database failed SQLite integrity_check."
    );
    ensure!(
        crate::schema_transform::fingerprint(&db).map_err(anyhow::Error::new)?
            == crate::schema_transform::fingerprint_schema(schema_sql)
                .map_err(anyhow::Error::new)?,
        "Replayed business database schema differs from the published schema."
    );
    Ok(())
}

fn validate_files(
    root: &Path,
    app_id: &str,
    replayed_database: &Path,
    package: &AppCutPackage,
) -> Result<()> {
    let blobs = verified_file_blobs(root, app_id, replayed_database, package)?;
    let expected = references_for_database(replayed_database, &layout::files(root, app_id))?;
    ensure!(
        blobs.len() == expected.len(),
        "Restored Files inventory is incomplete."
    );
    let expected_ids = expected
        .iter()
        .map(|reference| reference.id.clone())
        .collect::<HashSet<_>>();
    let mut actual_ids = HashSet::new();
    for entry in fs::read_dir(layout::files(root, app_id))? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".blob")) {
            ensure!(
                actual_ids.insert(id.to_owned()),
                "Restored Files directory repeats a blob ID."
            );
        }
    }
    ensure!(
        actual_ids == expected_ids,
        "Restored Files directory contains missing or unreferenced blobs."
    );
    let index_path = layout::files(root, app_id).join("index.json");
    let index: Vec<Value> = serde_json::from_slice(&fs::read(index_path)?)?;
    let limits = crate::file_store::FileLimits::from_env()?;
    let mut listed = HashSet::new();
    let mut total = 0u64;
    for file in index {
        let id = file["id"]
            .as_str()
            .context("Restored Files index has an invalid ID.")?
            .to_owned();
        ensure!(
            crate::files::valid_file_id(&id),
            "Restored Files index has an invalid ID."
        );
        ensure!(
            listed.insert(id.clone()),
            "Restored Files index repeats a file ID."
        );
        let blob = blobs
            .iter()
            .find(|blob| blob.id == id)
            .context("Restored Files index points to a missing blob.")?;
        ensure!(
            file["size"].as_u64() == Some(blob.size),
            "Restored Files index has a wrong blob size."
        );
        ensure!(
            blob.size <= limits.max_file_bytes,
            "Restored Files blob exceeds the configured per-file limit."
        );
        total = total.saturating_add(blob.size);
        ensure!(
            total <= limits.quota_bytes,
            "Restored Files exceed the configured quota."
        );
        ensure!(
            file.get("name").is_none_or(Value::is_string),
            "Restored Files entry has an invalid name."
        );
        ensure!(
            file.get("type").is_none_or(Value::is_string),
            "Restored Files entry has an invalid content type."
        );
        ensure!(
            file.get("visibility").is_none_or(Value::is_string),
            "Restored Files entry has an invalid visibility."
        );
        ensure!(
            file.get("ownerOnly").is_none_or(Value::is_boolean),
            "Restored Files entry has an invalid owner-only flag."
        );
        if let Some(expected_hash) = file["sha256"].as_str() {
            ensure!(
                expected_hash == blob.sha256,
                "Restored Files index has a wrong blob digest."
            );
        }
    }
    Ok(())
}

fn references_for_database(
    database: &Path,
    files_dir: &Path,
) -> Result<Vec<modules::BlobReference>> {
    let parent = database
        .parent()
        .context("Replayed database has no parent directory.")?;
    let scratch = app_cut_scratch(parent)?;
    let data = scratch.0.join("data");
    fs::create_dir_all(&data)?;
    fs::hard_link(database, data.join("database.sqlite"))
        .context("Replayed database and app staging must share a volume.")?;
    if files_dir.is_dir() {
        fs::create_dir_all(data.join("files"))?;
        if files_dir.join("index.json").is_file() {
            fs::copy(files_dir.join("index.json"), data.join("files/index.json"))?;
        }
    }
    modules::blob_references_in_data_dir(&data)
}

async fn digest_async(
    mut reader: std::pin::Pin<Box<dyn tokio::io::AsyncRead + Send>>,
) -> Result<String> {
    use tokio::io::AsyncReadExt;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex::encode(digest.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use konae_backup::database_log::AppCutFile;
    use std::collections::HashMap;

    #[cfg(unix)]
    #[test]
    fn restored_sources_filter_excluded_entries_before_checking_links() -> Result<()> {
        use std::os::unix::fs::symlink;

        let scratch = TemporaryDirectory::create(&std::env::temp_dir(), "konae-restored-sources-")?;
        let root = &scratch.0;
        fs::write(root.join("index.html"), b"home")?;
        symlink("index.html", root.join(".ignored"))?;

        assert_eq!(
            source_digest_sync(root)?,
            crate::sources::digest([("index.html", b"home".as_slice())])
        );
        assert_eq!(
            app_files(root).unwrap_err().to_string(),
            "Restored app folder contains a symbolic link."
        );

        symlink("index.html", root.join("visible-link"))?;
        assert_eq!(
            source_digest_sync(root).unwrap_err().to_string(),
            "Restored app sources contain a symbolic link."
        );
        Ok(())
    }

    #[test]
    fn validates_and_installs_a_synthetic_restored_cut() -> Result<()> {
        let scratch = app_cut_scratch(&std::env::temp_dir())?;
        let root = &scratch.0;
        let app_id = "synthetic_recovery";
        let app_folder = layout::folder(root, app_id);
        let source_dir = layout::sources(root, app_id);
        let dist_dir = layout::dist(root, app_id);
        let data_files = layout::files(root, app_id);
        fs::create_dir_all(&source_dir)?;
        fs::create_dir_all(&dist_dir)?;
        fs::create_dir_all(&data_files)?;
        fs::create_dir_all(layout::private(root, app_id))?;
        fs::write(source_dir.join("index.html"), "synthetic source")?;
        fs::write(dist_dir.join("index.html"), "synthetic release")?;
        fs::write(data_files.join("index.json"), b"[]")?;

        let schema = "CREATE TABLE IF NOT EXISTS entries (id INTEGER PRIMARY KEY);";
        let sources_digest = source_digest_sync(&source_dir)?;
        let dist_files = crate::folder::read_dist(&dist_dir)?;
        let artifact_digest = crate::folder::version_of(&dist_files);
        let artifact_version = format!("v{}", uuid::Uuid::new_v4().simple());
        let mut settings = Settings::new(
            app_id,
            "Synthetic recovery",
            "synthetic-recovery",
            &json!({"visibility":"private"}),
        );
        settings
            .modules
            .get_mut("auth")
            .context("Auth module is missing.")?["on"] = Value::Bool(false);
        let released = ReleasedSettings {
            name: settings.name.clone(),
            slug: settings.slug.clone(),
            visibility: settings.visibility.clone(),
            signup_policy: settings.signup_policy.clone(),
            sign_in_methods: settings.sign_in_methods.clone(),
            contact_email: None,
            manifest: settings.manifest.clone(),
            actions: "{}".to_owned(),
            schema_sql: schema.to_owned(),
            schema_transforms: None,
            server: None,
            source_digest: Some(sources_digest.clone()),
            artifact_digest: Some(artifact_digest),
            released_at: Some(17),
        };
        settings.released = Some(released.clone());
        fs::write(
            layout::settings(root, app_id),
            serde_json::to_vec_pretty(&settings)?,
        )?;
        let installed = Installed {
            hostname: "synthetic-recovery.localhost".to_owned(),
            created_at: 10,
            released_at: Some(17),
            source_digest: Some(sources_digest.clone()),
            actions: "{}".to_owned(),
            artifact_version,
            released: Some(released.clone()),
        };
        fs::write(
            layout::record(root, app_id),
            serde_json::to_vec(&installed)?,
        )?;
        let persisted_settings = Settings::read(root, app_id)?;

        let replayed_database = root.join("replayed.sqlite");
        Connection::open(&replayed_database)?.execute_batch(schema)?;
        let artifacts = artifact_digests(&app_folder, &released)?;
        let package_files = app_files(&app_folder)?
            .into_iter()
            .map(|relative| {
                let (size, sha256) = copies::checksum_file(&app_folder.join(&relative))?;
                Ok(AppCutFile {
                    path: format!("apps/{app_id}/{relative}"),
                    size,
                    sha256,
                    blocks: Vec::new(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let package = AppCutPackage {
            version: 1,
            metadata: json!({
                "appId": app_id,
                "artifactVersion": installed.artifact_version,
                "artifactSha256": artifacts.static_sha256,
                "serverArtifactSha256": artifacts.server_sha256,
                "serverArtifactDigests": artifacts.server_hashes,
                "publishedRevision": 17,
                "releasedAt": 17,
                "sourcesDigest": sources_digest,
                "permissionsSha256": permissions_digest(&persisted_settings, &installed, &released)?,
                "publishedSchemaSha256": crate::digest(schema.as_bytes()),
                "fileStoreVersions": HashMap::<String, Option<String>>::new(),
            }),
            files: package_files,
        };

        validate_restored(root, app_id, &package, &replayed_database)?;
        let settings_path = layout::settings(root, app_id);
        let current = fs::read(&settings_path)?;
        let mut legacy_settings = persisted_settings.clone();
        legacy_settings.modules.retain(|name, _| CUT_MODULES_015.contains(&name.as_str()));
        let mut legacy = package.clone();
        legacy.metadata["permissionsSha256"] = json!(permissions_digest(&legacy_settings, &installed, &released)?);
        let persist_legacy = |settings: &Settings, cut: &mut AppCutPackage| -> Result<()> {
            fs::write(&settings_path, serde_json::to_vec(settings)?)?;
            let entry = cut.files.iter_mut().find(|f| f.path == format!("apps/{app_id}/konae.json")).unwrap();
            (entry.size, entry.sha256) = copies::checksum_file(&settings_path)?;
            Ok(())
        };
        persist_legacy(&legacy_settings, &mut legacy)?;
        validate_restored(root, app_id, &legacy, &replayed_database)?;
        legacy_settings.modules.insert("search".into(), json!({"on":false}));
        persist_legacy(&legacy_settings, &mut legacy)?;
        assert!(validate_restored(root, app_id, &legacy, &replayed_database).unwrap_err().to_string().contains("permissions differ"));
        fs::write(&settings_path, &current)?;
        let mut incompatible = package.clone();
        incompatible.metadata["artifactVersion"] = json!("v-wrong-release");
        assert!(validate_restored(root, app_id, &incompatible, &replayed_database).is_err());

        let installed_folder = root.join("installed/apps").join(app_id);
        fs::create_dir_all(&installed_folder)?;
        install(&app_folder, &installed_folder)?;
        ensure!(installed_folder.join("dist/index.html").is_file());
        ensure!(!app_folder.exists());
        let mut without_build = package.clone();
        without_build.metadata["buildsOmitted"] = json!(true);
        without_build.files.retain(|file| {
            !file.path.starts_with(&format!("apps/{app_id}/dist/"))
                && !file.path.starts_with(&format!("apps/{app_id}/server/"))
        });
        fs::remove_dir_all(installed_folder.join("dist"))?;
        validate_restored(
            &root.join("installed"),
            app_id,
            &without_build,
            &replayed_database,
        )?;
        ensure!(
            installed_folder
                .join(".konae/rebuild-pending.json")
                .is_file()
        );
        Ok(())
    }

    #[test]
    fn identity_snapshot_clears_login_state_and_preserves_app_authority() -> Result<()> {
        let scratch = app_cut_scratch(&std::env::temp_dir())?;
        let identity = scratch.0.join("identity.sqlite");
        let db = Connection::open(&identity)?;
        db.execute_batch(
            "CREATE TABLE app_users(id TEXT PRIMARY KEY);
             CREATE TABLE app_memberships(id TEXT PRIMARY KEY);
             CREATE TABLE access_rules(id TEXT PRIMARY KEY);
             CREATE TABLE api_keys(id TEXT PRIMARY KEY);
             CREATE TABLE app_sessions(id TEXT PRIMARY KEY);
             CREATE TABLE account_challenges(id TEXT PRIMARY KEY);
             CREATE TABLE entry_links(id TEXT PRIMARY KEY);
             INSERT INTO app_users VALUES ('synthetic-user');
             INSERT INTO app_memberships VALUES ('synthetic-membership');
             INSERT INTO access_rules VALUES ('synthetic-rule');
             INSERT INTO api_keys VALUES ('synthetic-key');
             INSERT INTO app_sessions VALUES ('synthetic-session');
             INSERT INTO account_challenges VALUES ('synthetic-challenge');
             INSERT INTO entry_links VALUES ('synthetic-entry-link');",
        )?;
        drop(db);

        invalidate_sessions_and_links(&identity)?;

        let db = Connection::open(&identity)?;
        for table in ["app_users", "app_memberships", "access_rules", "api_keys"] {
            let count: u64 = db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })?;
            assert_eq!(count, 1, "App authority table {table} was changed.");
        }
        for table in ["app_sessions", "account_challenges", "entry_links"] {
            let count: u64 = db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })?;
            assert_eq!(count, 0, "Login state table {table} was retained.");
        }
        Ok(())
    }
}
