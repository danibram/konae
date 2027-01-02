use super::*;
use crate::app_recovery::{
    StorageConfig, Store,
    auxiliary::{self, Kind},
};
use crate::temporary::TemporaryDirectory;
use konae_backup::{
    SqliteSnapshot,
    database_log::{PreparedAppCut, Repository},
};
use rusqlite::{OpenFlags, params};
use serde::{Deserialize, Serialize};
use std::{fs, sync::Arc};

#[path = "import_durable/backups.rs"]
mod backups;
pub(crate) use backups::{
    DurableBackup, catalogue as backup_catalogue, materialize as materialize_backups,
    prepare_for_copy as prepare_backups_for_copy, reference as backup_reference,
    references_match as backup_references_match,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    version: u8,
    operation: String,
    app: String,
    package: PreparedAppCut,
    cut: PreparedAppCut,
    maintenance: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release: Option<ReleaseReference>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseReference {
    owner: String,
    revision: u64,
    metadata: Value,
    reference: String,
}

fn install(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS installation_app_imports (
        app_id TEXT PRIMARY KEY NOT NULL, pending TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS installation_app_import_backups (
        app_id TEXT NOT NULL, backup_id TEXT NOT NULL, package TEXT NOT NULL, record TEXT NOT NULL,
        PRIMARY KEY(app_id,backup_id));",
    )?;
    Ok(())
}

fn import_control_db(root: &Path) -> Result<crate::installation::database::ProtectedConnection> {
    let connection = crate::installation::database::open(root)?;
    install(&connection)?;
    Ok(connection)
}

/// The rows of the backups stay, because they name data that a deletion keeps.
pub(crate) fn delete_app(db: &Connection, app: &str) -> Result<()> {
    super::local::delete_confirmation(db, app)?;
    crate::app_data::clear_existing_app_rows(db, &["installation_app_imports"], app)
}

pub fn has_pending(root: &Path, id: &str) -> Result<bool> {
    let connection = crate::installation::database::open(root)?;
    let exists = if crate::table_exists(&connection, "installation_app_imports")? {
        connection.query_row("SELECT EXISTS(SELECT 1 FROM installation_app_imports WHERE app_id=?1)", [id], |row| {
            row.get(0)
        })?
    } else {
        false
    };
    connection.verified_read(exists)
}

struct ConfirmedImport(Pending);

impl ConfirmedImport {
    fn register(state: &AppState, stage: &Path, pending: Pending) -> Result<Self> {
        let result = (|| {
            let mut connection = import_control_db(&state.data_root)?;
            let tx = connection.transaction()?;
            crate::installation::app_catalog::stage_import(&tx, stage, &pending.app, &pending.cut)?;
            tx.execute(
                "INSERT INTO installation_app_imports(app_id,pending) VALUES(?1,?2)",
                params![pending.app, serde_json::to_string(&pending)?],
            )?;
            tx.commit()?;
            connection.verify_read()
        })();
        if result.is_err() {
            state.app_recovery.mark_unavailable(&pending.app);
        }
        result?;
        Ok(Self(pending))
    }

    fn recover(root: &Path) -> Result<impl Iterator<Item = Result<Self>>> {
        let connection = crate::installation::database::open(root)?;
        let entries = if crate::table_exists(&connection, "installation_app_imports")? {
            crate::query_rows(&connection, "SELECT pending FROM installation_app_imports ORDER BY app_id", [], |row| {
                row.get::<_, String>(0)
            })?
        } else {
            Vec::new()
        };
        Ok(connection.verified_read(entries)?.into_iter().map(|entry| Ok(Self(serde_json::from_str(&entry)?))))
    }
}

fn maintenance_path(root: &Path, id: &str) -> PathBuf {
    layout::private(root, id).join(crate::maintenance::MARKER_FILE)
}

fn restore_maintenance(root: &Path, id: &str, previous: Option<&[u8]>) -> Result<()> {
    let path = maintenance_path(root, id);
    if let Some(bytes) = previous {
        fs::write(&path, bytes)?;
        fs::File::open(&path)?.sync_all()?;
    } else if let Err(error) = fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    fs::File::open(path.parent().context("Maintenance path has no parent.")?)?.sync_all()?;
    Ok(())
}

fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    konae_backup::copy_tree_with(source, target, &mut |entry, to| {
        if !crate::sources::source_entry(&entry.file_name().to_string_lossy()) {
            return Ok(false);
        }
        let kind = entry.file_type()?;
        ensure!(!kind.is_symlink(), "Import staging refuses symbolic links.");
        if kind.is_dir() {
            return Ok(true);
        }
        ensure!(kind.is_file(), "Import staging requires regular files.");
        fs::copy(entry.path(), to)?;
        Ok(false)
    })
}

fn snapshot(source: &Path, target: &Path) -> Result<()> {
    let fence = crate::app_recovery::open_read_only(source)?;
    SqliteSnapshot::pin(source)?.materialize(target, || Ok(()))?;
    fence.verify_read()
}

fn close_staged_sqlite(root: &Path, id: &str) -> Result<()> {
    for name in layout::DEPLOYMENT_DATABASES {
        let path = layout::data(root, id).join(name);
        let image = path.with_extension("confirmed-image");
        crate::app_db::forget(&path);
        konae_backup::sqlite_files::close_image(&path, &image)?;
    }
    Ok(())
}

async fn stage_current(state: &AppState, id: &str, root: &Path) -> Result<()> {
    let folder = layout::folder(root, id);
    fs::create_dir_all(layout::private(root, id))?;
    fs::create_dir_all(layout::files(root, id))?;
    for path in [layout::settings, layout::record] {
        fs::copy(path(&state.data_root, id), path(root, id))?;
    }
    copy_tree(&layout::sources(&state.data_root, id), &layout::sources(root, id))?;
    let live_data = layout::data(&state.data_root, id);
    let staged_data = layout::data(root, id);
    for name in layout::DEPLOYMENT_DATABASES {
        snapshot(&live_data.join(name), &staged_data.join(name))?;
    }
    for name in ["domain.json", "hostname.json", "path.json", crate::maintenance::MARKER_FILE] {
        let source = layout::private(&state.data_root, id).join(name);
        if source.is_file() {
            fs::copy(source, layout::private(root, id).join(name))?;
        }
    }
    let live_index = layout::files(&state.data_root, id).join("index.json");
    fs::write(
        folder.join("data/files/index.json"),
        if live_index.exists() { fs::read(live_index)? } else { b"[]".to_vec() },
    )?;
    Ok(())
}

async fn fill_missing_blobs(state: &AppState, id: &str, root: &Path) -> Result<()> {
    for reference in crate::modules::blob_references_in_data_dir(&layout::data(root, id))? {
        let path = layout::files(root, id).join(format!("{}.blob", reference.id));
        if path.is_file() {
            continue;
        }
        let (mut blob, _) =
            state.files.store.get_for_copy(id, &reference.id).await?.context("Import references a missing file.")?;
        ensure!(blob.length == reference.size, "Import file size differs from its reference.");
        let mut output = tokio::fs::File::create(path).await?;
        ensure!(tokio::io::copy(&mut blob.reader, &mut output).await? == reference.size, "Import file ended early.");
        output.sync_all().await?;
    }
    Ok(())
}

pub(super) enum Replacement<'a> {
    Data(Option<(&'a Target, Option<&'a str>)>),
    Publication(Box<super::ImportRelease>),
}

pub(super) async fn replace(
    state: &AppState,
    deployment: &Deployment,
    incoming: Incoming,
    replacement: Replacement<'_>,
    hold: Option<&crate::notify::TransferHold>,
) -> Result<Change> {
    let config = StorageConfig::from_env()?.context("Durable import requires installation storage.")?;
    Box::pin(replace_configured(state, deployment, incoming, replacement, hold, &config)).await
}

async fn replace_configured(
    state: &AppState,
    deployment: &Deployment,
    incoming: Incoming,
    replacement: Replacement<'_>,
    hold: Option<&crate::notify::TransferHold>,
    config: &StorageConfig,
) -> Result<Change> {
    let id = &deployment.id;
    state.app_recovery.allow_store_change(id, "import app data")?;
    ensure!(!has_pending(&state.data_root, id)?, "This app has a pending import. Resume it before importing again.");
    let _generation = state.copies.generations.read().await;
    ensure!(tokio::task::spawn_blocking(usage::flush_status).await?, "Could not drain Usage before import.");
    let _identity = crate::AppLock::Identity.acquire(state, id, true).await;
    let marker = maintenance_path(&state.data_root, id);
    let previous = if hold.is_some_and(crate::notify::TransferHold::created_marker) {
        None
    } else {
        crate::optional_file(fs::read(&marker))?
    };
    crate::maintenance::set(&state.data_root, id, true)?;
    let workspace = TemporaryDirectory::create_with_parents(&state.data_root.join("transfers"), ".durable-import-")?;
    let stage = workspace.0.join("package");
    let build = workspace.0.join("build");
    let prepared = Box::pin(async {
        stage_current(state, id, &stage).await?;
        let live_assets = layout::assets(&state.data_root, id);
        let assets = layout::assets(&stage, id);
        if let Replacement::Publication(release) = &replacement
            && let Some(upload) = &release.input.assets
        {
            upload.stage(live_assets, assets).await?;
        } else {
            crate::app_folders::assets::copy_tree(live_assets, assets).await?;
        }
        let main = layout::database(&stage, id);
        let (schema, publication) = match &replacement {
            Replacement::Data(schema) => (*schema, Some(deployment)),
            Replacement::Publication(_) => (None, None),
        };
        let (_, change) =
            stage_database(&incoming, Some(layout::files(&stage, id)), main.clone(), schema, publication)?;
        if incoming.database.is_some() {
            crate::modules::resume_imported_work(&main, id)?;
        }
        if let Some(identity) = copy_component(incoming.identity.as_deref(), layout::identity(&stage, id))? {
            AuthService::open(&identity)?;
            crate::passkeys::validate_store(&identity, &deployment.sign_in_methods)?;
            carry_access(&identity, &layout::identity(&state.data_root, id))?;
        }
        let usage = layout::usage(&stage, id);
        if publication.is_some() || incoming.components().next().is_some() {
            remove_database(&usage);
            if copy_component(incoming.usage.as_deref(), usage.clone())?.is_none() {
                Connection::open(&usage)?.execute_batch("VACUUM;")?;
            }
        }
        if let Some(archive) = &incoming.files {
            FileImport {
                identity: &layout::identity(&stage, id),
                database: &main,
                scratch: &stage,
                destination: layout::files(&stage, id),
            }
            .stage(state, id, archive, Arc::new(file_store::LocalFolder::new(&stage)), RestorePurpose::Requested)
            .await?;
        }
        fill_missing_blobs(state, id, &stage).await?;
        let (release, prepared_functions) = match replacement {
            Replacement::Publication(release) => {
                let prepared =
                    crate::deployments::stage_import_release(&stage, deployment, state, release.input).await?;
                let reference = crate::installation::source_objects::capture_configured(&stage, id, config).await?;
                (
                    Some(ReleaseReference {
                        owner: release.owner,
                        revision: release.revision,
                        metadata: release.metadata,
                        reference,
                    }),
                    Some(prepared),
                )
            }
            Replacement::Data(_) => (None, None),
        };
        let settings = Settings::read(&stage, id)?;
        let released = settings.released.as_ref().context("Import target has no published settings.")?;
        let db = Connection::open_with_flags(&main, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        ensure!(
            crate::schema_transform::fingerprint(&db)?
                == crate::schema_transform::fingerprint_schema(&released.schema_sql)?,
            "Durable data import must match the published schema. Publish the new rules and schema together first."
        );
        drop(db);
        restore_maintenance(&stage, id, previous.as_deref())?;
        close_staged_sqlite(&stage, id)?;
        let cut = crate::app_recovery::repository::prepare_staged(
            &config.repository(Store::App(id))?,
            &stage,
            id,
            state.files.store.as_ref(),
            state.app_recovery.confirmed_cut(id).await?,
        )
        .await?;
        if release.is_some() {
            fs::create_dir_all(build.join(".konae"))?;
            fs::copy(layout::settings(&stage, id), build.join(layout::SETTINGS_FILE))?;
            fs::copy(layout::record(&stage, id), build.join(".konae/deployment.json"))?;
            for name in ["dist", "server"] {
                let from = layout::folder(&stage, id).join(name);
                if from.exists() {
                    fs::rename(from, build.join(name))?;
                }
            }
        }
        let package = config
            .repository(Store::Installation)?
            .prepare_operation_payload(
                &stage,
                "installation app import package",
                serde_json::Map::from_iter([("appId".into(), json!(id))]),
            )
            .await?;
        Ok::<_, anyhow::Error>((
            change,
            Pending {
                version: 1,
                operation: Uuid::new_v4().to_string(),
                app: id.clone(),
                package,
                cut,
                maintenance: previous.clone(),
                release,
            },
            prepared_functions,
        ))
    })
    .await;
    let (change, pending, prepared_functions) = match prepared {
        Ok(value) => value,
        Err(error) => {
            restore_maintenance(&state.data_root, id, previous.as_deref())?;
            return Err(error);
        }
    };
    let confirmed = ConfirmedImport::register(state, &stage, pending)?;
    apply(state, config, &confirmed).await?;
    if let Some(prepared) = prepared_functions {
        let activated = async {
            ensure!(
                crate::deployments::retain_recovered_build(&build, &layout::folder(&state.data_root, id), id).await?,
                "The imported publication needs its build regenerated."
            );
            let existing = crate::load_deployments(&state.data_root, &state.public_origin).await?;
            let published = existing
                .shared_by_id(id)
                .map(std::sync::Arc::unwrap_or_clone)
                .context("The imported publication remains unavailable.")?;
            crate::deployments::activate_recovered_build(state, published, prepared).await;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(failure) = activated {
            state.app_recovery.mark_unavailable(id);
            return Err(failure.context("The import was confirmed. Rebuild the app before serving it."));
        }
    }
    Ok(change)
}

async fn apply(state: &AppState, config: &StorageConfig, confirmed: &ConfirmedImport) -> Result<()> {
    let pending = &confirmed.0;
    ensure!(
        pending.version == 1
            && crate::runtime::valid_app_id(&pending.app)
            && uuid::Uuid::parse_str(&pending.operation).is_ok(),
        "Invalid durable import control."
    );
    let id = &pending.app;
    let mut wakes = Vec::new();
    for resource in crate::installation::app_wakes::QUEUES {
        wakes.push(crate::installation::app_wakes::lock(state, resource, id).await);
    }
    crate::maintenance::set(&state.data_root, id, true)?;
    let workspace = TemporaryDirectory::create_with_parents(&state.data_root.join("transfers"), ".resume-import-")?;
    let stage = &workspace.0;
    let result = async {
        let root = stage.join("package");
        let package = config.repository(Store::Installation)?.materialize_prepared(&pending.package, &root).await?;
        ensure!(package.metadata["appId"].as_str() == Some(id.as_str()), "Import package names another app.");
        let cut_root = stage.join("cut");
        let cut = config.repository(Store::App(id))?.materialize_prepared(&pending.cut, &cut_root).await?;
        let main = layout::database(&root, id);
        crate::app_recovery::repository::validate_restored(&cut_root, id, &cut, &main)?;
        if let Some(release) = &pending.release {
            crate::installation::source_objects::verify_publication(
                config,
                &cut_root,
                id,
                cut.metadata["sourcesDigest"].as_str().context("Confirmed app cut has no sources digest.")?,
                &release.reference,
                &release.reference,
            )
            .await?;
        }
        crate::app_recovery::repository::publish_verified_file_blobs(
            &config.repository(Store::App(id))?,
            &cut_root,
            id,
            &main,
            &cut,
            state.files.store.as_ref(),
        )
        .await?;
        for kind in [Kind::Identity, Kind::Usage] {
            let database = state
                .app_recovery
                .database(&auxiliary::identity(id, kind)?)
                .context("Import auxiliary writer is missing.")?;
            database.replace_image(auxiliary::path(&root, id, kind)?).await?;
        }
        let database = state.app_recovery.database(id).context("Import main writer is missing.")?;
        database.replace_with_app_cut(main, pending.cut.clone()).await?;
        let cut_ref = database.app_cut_ref().await?.context("Confirmed import has no app cut.")?;
        ensure!(cut_ref.sha256 == pending.cut.sha256(), "The confirmed app cut differs from the import.");
        let live_files = layout::files(&state.data_root, id);
        fs::create_dir_all(&live_files)?;
        write_atomic(&live_files.join("index.json"), &fs::read(layout::files(&root, id).join("index.json"))?).await?;
        crate::files::invalidate_file_index(&live_files);
        crate::app_recovery::repository::verify_file_owners_against_identity(&state.data_root, id)?;
        state.app_recovery.verify_available(id).await?;
        if pending.release.is_some() {
            let marker =
                layout::private(&state.data_root, id).join(crate::installation::source_objects::REBUILD_PENDING);
            let settings = Settings::read(&root, id)?;
            let record = fs::read(layout::record(&root, id))?;
            let installed: Installed = serde_json::from_slice(&record)?;
            let source = sources::read(&root, id).await?;
            sources::materialize_version(&state.data_root, id, source.as_ref(), &settings, Some(&installed)).await?;
            write_atomic(&marker, br#"{"reason":"Rebuild the imported publication before serving."}"#).await?;
            let assets = layout::assets(&state.data_root, id);
            if assets.try_exists()? {
                fs::remove_dir_all(&assets)?;
            }
            crate::app_folders::assets::copy_tree(layout::assets(&cut_root, id), assets).await?;
            for path in [layout::dist(&state.data_root, id), layout::server(&state.data_root, id)] {
                if path.exists() {
                    fs::remove_dir_all(path)?;
                }
            }
        }
        let mut connection = crate::installation::database::open(&state.data_root)?;
        let tx = connection.transaction()?;
        if let Some(release) = &pending.release {
            (state.installation.confirm_import)(&tx, id, &release.owner, release.revision, &release.metadata)?;
            let reference = Some(release.reference.as_str());
            crate::installation::source_objects::record_versions(&tx, id, reference, reference)?;
        }
        let build = crate::installation::app_catalog::published_build_in(&cut.metadata)?;
        crate::installation::app_catalog::confirm_import(&tx, &cut_root, id, &cut_ref, build)?;
        crate::installation::app_wakes::confirm_import(&tx, id)?;
        ensure!(
            tx.execute(
                "DELETE FROM installation_app_imports WHERE app_id=?1 AND pending=?2",
                params![id, serde_json::to_string(pending)?],
            )? == 1,
            "The import control changed before completion."
        );
        tx.commit()?;
        connection.verify_read()?;
        drop(connection);
        restore_maintenance(&state.data_root, id, pending.maintenance.as_deref())?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if result.is_err() {
        state.app_recovery.mark_unavailable(id);
    }
    result
}

pub async fn resume_pending(state: &AppState) -> Result<()> {
    let Some(config) = StorageConfig::from_env()? else {
        return Ok(());
    };
    resume_configured(state, &config).await
}

async fn resume_configured(state: &AppState, config: &StorageConfig) -> Result<()> {
    for confirmed in ConfirmedImport::recover(&state.data_root)? {
        apply(state, config, &confirmed?).await?;
    }
    restore_backup_catalogue(state)?;
    Ok(())
}

pub async fn save_backup(state: &AppState, id: &str, folder: &Path, record: &DatabaseBackup) -> Result<()> {
    if !state.app_recovery.protects(id) {
        return Ok(());
    }
    let config = StorageConfig::from_env()?.context("Backup requires installation storage.")?;
    let package = seal_backup(&config.repository(Store::Installation)?, id, folder).await?;
    let connection = import_control_db(&state.data_root)?;
    insert_backup(&connection, id, &package, record)?;
    connection.verify_read()
}

async fn seal_backup(repository: &Repository, id: &str, folder: &Path) -> Result<String> {
    let package = repository
        .prepare_operation_payload(
            folder,
            "installation app import backup",
            serde_json::Map::from_iter([("appId".into(), json!(id))]),
        )
        .await?;
    Ok(serde_json::to_string(&package)?)
}

fn insert_backup(db: &Connection, id: &str, package: &str, record: &DatabaseBackup) -> Result<()> {
    db.execute(
        "INSERT INTO installation_app_import_backups(app_id,backup_id,package,record) VALUES(?1,?2,?3,?4)",
        params![id, record.id, package, serde_json::to_string(record)?],
    )?;
    Ok(())
}

fn restore_backup_catalogue(state: &AppState) -> Result<()> {
    let entries = backups::catalogue(&state.data_root)?;
    write_backup_records(&state.data_root, entries.iter().filter(|entry| state.app_recovery.protects(&entry.app)))
}

/// Lists the owner backups of one app in its folder again. A recovered folder
/// replaces the installed one and never carries them.
pub(crate) fn restore_backup_records(root: &Path, app: &str) -> Result<()> {
    let entries = backups::catalogue(root)?;
    write_backup_records(root, entries.iter().filter(|entry| entry.app == app))
}

fn write_backup_records<'a>(root: &Path, entries: impl Iterator<Item = &'a DurableBackup>) -> Result<()> {
    for entry in entries {
        ensure!(
            crate::runtime::valid_app_id(&entry.app) && uuid::Uuid::parse_str(&entry.record.id).is_ok(),
            "Invalid durable app backup identity."
        );
        let folder = layout::backups(root, &entry.app);
        fs::create_dir_all(&folder)?;
        fs::write(folder.join(format!("{}.json", entry.record.id)), serde_json::to_vec(&entry.record)?)?;
    }
    Ok(())
}

pub async fn materialize_backup(state: &AppState, id: &str, record: &DatabaseBackup) -> Result<()> {
    if !state.app_recovery.protects(id) {
        return Ok(());
    }
    let config = StorageConfig::from_env()?.context("Backup requires installation storage.")?;
    let saved = backups::reference(&state.data_root, id, &record.id)?
        .map(|entry| entry.package)
        .context("This backup has no confirmed S3 reference.")?;
    let repository = config.repository(Store::Installation)?;
    materialize_saved_backup(&state.data_root, &repository, id, record, &saved).await
}

/// Seals the owner backups in the app folders of `volumes` into `repository`
/// and names them in the catalogue of `root`. The references it replaces belong
/// to another bucket or scope. The catalogue changes in one step after every
/// upload, so an interrupted call leaves the volume as it was.
pub(crate) async fn seal_local_backups(repository: &Repository, root: &Path, volumes: &[&Path]) -> Result<()> {
    let mut named: std::collections::BTreeSet<_> =
        backups::catalogue(root)?.into_iter().map(|entry| (entry.app, entry.record.id)).collect();
    let mut sealed = Vec::new();
    let mut folders = Vec::new();
    for volume in volumes {
        for app in crate::optional_file(fs::read_dir(layout::apps(volume)))?.into_iter().flatten() {
            let app = app?.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid app folder name."))?;
            folders.push((layout::backups(volume, &app), app));
        }
    }
    for (directory, app) in folders {
        for entry in crate::optional_file(fs::read_dir(&directory))?.into_iter().flatten() {
            let name = entry?.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else { continue };
            let record = crate::copies::history::checked_record(&directory, id)?;
            if record.key != record.id {
                eprintln!("Backup {id} of app {app} is a plain database file. It stays only in this folder.");
                continue;
            }
            let package = seal_backup(repository, &app, &directory.join(id)).await?;
            named.remove(&(app.clone(), record.id.clone()));
            sealed.push((app.clone(), package, record));
        }
    }
    if let Some((app, id)) = named.first() {
        anyhow::bail!("Backup {id} of app {app} is missing from its folder.");
    }
    if sealed.is_empty() {
        return Ok(());
    }
    let connection = import_control_db(root)?;
    let transaction = connection.unchecked_transaction()?;
    transaction.execute("DELETE FROM installation_app_import_backups", [])?;
    for (app, package, record) in &sealed {
        insert_backup(&transaction, app, package, record)?;
    }
    transaction.commit()?;
    connection.verify_read()
}

/// Makes the catalogue of a staged copy name packages that `repository` can
/// read. The installation may still have the backup. If not, the copy has its files.
pub(crate) async fn adopt_backups(repository: &Repository, current: &Path, staged: &Path) -> Result<()> {
    for DurableBackup { app, record, package } in backups::catalogue(staged)? {
        if repository.holds_package(&serde_json::from_str(&package)?) {
            continue;
        }
        let package = match backups::reference(current, &app, &record.id)? {
            Some(backup) => backup.package,
            None => {
                let directory = layout::backups(staged, &app);
                crate::copies::history::checked_record(&directory, &record.id)
                    .with_context(|| format!("The copy has no files for backup {} of app {app}.", record.id))?;
                seal_backup(repository, &app, &directory.join(&record.id)).await?
            }
        };
        let db = import_control_db(staged)?;
        db.execute(
            "UPDATE installation_app_import_backups SET package=?3 WHERE app_id=?1 AND backup_id=?2",
            params![app, record.id, package],
        )?;
        db.verify_read()?;
    }
    Ok(())
}

async fn materialize_saved_backup(
    root: &Path,
    repository: &Repository,
    app: &str,
    record: &DatabaseBackup,
    package: &str,
) -> Result<()> {
    ensure!(
        crate::runtime::valid_app_id(app) && record.key == record.id && uuid::Uuid::parse_str(&record.id).is_ok(),
        "Invalid durable app backup path."
    );
    let directory = layout::backups(root, app);
    let target = directory.join(&record.id);
    if crate::copies::history::checked_record(&directory, &record.id).is_ok() {
        return Ok(());
    }
    fs::create_dir_all(&directory)?;
    let staging = directory.join(format!(".backup-{}", uuid::Uuid::new_v4()));
    let _cleanup = TemporaryDirectory(staging.clone());
    let payload = staging.join(&record.id);
    repository.materialize_prepared(&serde_json::from_str(package)?, &payload).await?;
    fs::write(staging.join(format!("{}.json", record.id)), serde_json::to_vec(record)?)?;
    crate::copies::history::checked_record(&staging, &record.id)?;
    let old = staging.join(".old-payload");
    if target.exists() {
        fs::rename(&target, &old)?;
    }
    if let Err(error) = fs::rename(&payload, &target) {
        if old.exists() {
            let _ = fs::rename(&old, &target);
        }
        return Err(error.into());
    }
    if let Err(error) =
        fs::rename(staging.join(format!("{}.json", record.id)), directory.join(format!("{}.json", record.id)))
    {
        let _ = fs::remove_dir_all(&target);
        if old.exists() {
            let _ = fs::rename(&old, &target);
        }
        return Err(error.into());
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use konae_backup::database_log::{Database, HeadClaim};
    use std::time::Duration;

    #[test]
    fn checking_for_pending_imports_does_not_create_tables() -> Result<()> {
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-import-read-")?;
        let db = crate::installation::database::open(&root.0)?;
        let version = || db.query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0));
        let initial = version()?;
        assert!(ConfirmedImport::recover(&root.0)?.next().is_none());
        assert_eq!(version()?, initial);
        Ok(())
    }

    async fn seed(root: &Path, id: &str) -> Result<Deployment> {
        fs::create_dir_all(layout::sources(root, id))?;
        fs::create_dir_all(layout::private(root, id))?;
        fs::create_dir_all(layout::files(root, id))?;
        fs::write(layout::sources(root, id).join("index.html"), b"fixture")?;
        fs::write(layout::files(root, id).join("index.json"), b"[]")?;
        let schema = "CREATE TABLE IF NOT EXISTS fixture(value TEXT);";
        let digest = crate::sources::digest_folder(&layout::sources(root, id)).await?;
        let mut settings = Settings::new(id, "Import fixture", "import-fixture", &json!({"visibility":"private"}));
        settings.modules.get_mut("auth").unwrap()["on"] = json!(false);
        let actions = json!({"version": 1, "actions": {}}).to_string();
        let released = crate::ReleasedSettings {
            name: settings.name.clone(),
            slug: settings.slug.clone(),
            visibility: settings.visibility.clone(),
            signup_policy: settings.signup_policy.clone(),
            sign_in_methods: settings.sign_in_methods.clone(),
            contact_email: None,
            manifest: settings.manifest.clone(),
            actions: actions.clone(),
            schema_sql: schema.into(),
            schema_transforms: None,
            server: None,
            source_digest: Some(digest.clone()),
            artifact_digest: None,
            released_at: Some(1),
        };
        settings.released = Some(released.clone());
        settings.write(root).await?;
        let installed = Installed {
            hostname: "import-fixture.localhost".into(),
            created_at: 1,
            released_at: Some(1),
            source_digest: Some(digest),
            actions,
            artifact_version: "fixture-v1".into(),
            released: Some(released),
        };
        fs::write(layout::record(root, id), serde_json::to_vec(&installed)?)?;
        Connection::open(layout::database(root, id))?
            .execute_batch(&format!("{schema} INSERT INTO fixture VALUES('before');"))?;
        Ok(settings.deployment(installed, "http://localhost"))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated loopback S3"]
    async fn partial_import_resumes_from_remote_control_after_disk_loss() -> Result<()> {
        let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
        ensure!(endpoint.starts_with("http://127.0.0.1:"), "Test requires loopback S3.");
        let config = StorageConfig {
            bootstrap: true,
            s3: file_store::S3Settings {
                endpoint,
                region: "us-east-1".into(),
                path_style: true,
                layout: konae_backup::database_log::BucketLayout::V2,
                bucket: std::env::var("KONAE_TEST_S3_BUCKET")?,
                access_key: std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
                secret_key: std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
            },
            key: Arc::new(konae_backup::CopyKey::derive("durable import fixture secret")),
            copy_objects: None,
        };
        let root = std::env::temp_dir().join(format!("konae-import-recovery-{}", Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = TemporaryDirectory(root.clone());
        let original = root.join("original");
        fs::create_dir(&original)?;
        let id = "app_import_recovery";
        let deployment = seed(&original, id).await?;
        let receipt = json!({"app": id, "results": {"member": "refused:unverified-email"}}).to_string();
        {
            let db = Connection::open(layout::database(&original, id))?;
            db.execute_batch(
                "CREATE TABLE __konae_notify_intents (id TEXT PRIMARY KEY, payload_json TEXT NOT NULL,
                  state TEXT NOT NULL, created_at INTEGER NOT NULL, transfer_state TEXT);",
            )?;
            db.execute("INSERT INTO __konae_notify_intents VALUES ('partial', ?1, 'pending', 1, NULL)", [&receipt])?;
        }
        let state = AppState::for_test(&original);
        let seed = root.join("installation-seed.sqlite");
        Connection::open(&seed)?.execute_batch("VACUUM;")?;
        let repository = config.repository(Store::Installation)?;
        let database =
            Database::create(repository.clone(), seed, crate::installation::database::path(&original)).await?;
        state.app_recovery.install_database(
            "installation".into(),
            crate::installation::database::path(&original),
            repository,
            database,
        )?;
        let repository = config.repository(Store::App(id))?;
        let cut =
            crate::app_recovery::repository::prepare(&repository, &original, id, state.files.store.as_ref(), None)
                .await?;
        let seed = root.join("main-seed.sqlite");
        SqliteSnapshot::pin(&layout::database(&original, id))?.materialize(&seed, || Ok(()))?;
        remove_database(&layout::database(&original, id));
        let database =
            Database::create_with_app_cut(repository.clone(), seed, layout::database(&original, id), cut).await?;
        state.app_recovery.install_database(id.into(), layout::database(&original, id), repository, database)?;
        let identity = root.join("incoming-identity.sqlite");
        let usage = root.join("incoming-usage.sqlite");
        AuthService::open(layout::identity(&original, id))?;
        AuthService::open(&identity)?;
        for (path, value) in [
            (layout::identity(&original, id), "before"),
            (layout::usage(&original, id), "before"),
            (identity.clone(), "imported"),
            (usage.clone(), "imported"),
        ] {
            let connection = Connection::open(path)?;
            connection.execute_batch("CREATE TABLE import_fixture(value TEXT);")?;
            connection.execute("INSERT INTO import_fixture VALUES (?1)", [value])?;
        }
        auxiliary::enroll_app(&original, &state.app_recovery, &config, id, HeadClaim::WhenFree).await?;
        crate::notify::prepare_transfer(&state, id)?;
        replace_configured(&state, &deployment, Incoming::default(), Replacement::Data(None), None, &config).await?;
        let usage_path = layout::usage(&original, id);
        assert!(usage_path.is_file());
        let summary = crate::usage::read_summary(&original, &deployment, "2026-01-01", "2026-01-01", true)?;
        assert_eq!(summary["usage"]["totals"], json!([]));
        assert_eq!(crate::usage::read_signals(&usage_path, None, None)?, json!({"signals": [], "nextCursor": null}));
        let action: crate::ActionDefinition = serde_json::from_value(json!({
            "kind": "signal", "access": "anonymous", "bindings": [],
            "signal": {"name": "import.completed", "properties": []}
        }))?;
        crate::usage::confirmed_signals(async {
            crate::usage::signal(&original, id, "import.completed", &action, &json!({}), None);
        })
        .await?;
        assert_eq!(crate::usage::read_signals(&usage_path, None, None)?["signals"][0]["name"], "import.completed");
        {
            let db = crate::app_recovery::open_read_only(&layout::database(&original, id))?;
            let preserved: (String, String, Option<String>) = db.query_row(
                "SELECT payload_json,state,transfer_state FROM __konae_notify_intents WHERE id='partial'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(preserved, (receipt, "pending".to_owned(), None));
        }
        let incoming = root.join("incoming.sqlite");
        Connection::open(&incoming)?
            .execute_batch("CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('imported');")?;
        let held = crate::app_recovery::open_read_only(&layout::database(&original, id))?;
        let hold = crate::notify::TransferHold::begin(&original, id)?;
        let error = replace_configured(
            &state,
            &deployment,
            Incoming { database: Some(incoming), identity: Some(identity), files: None, usage: Some(usage) },
            Replacement::Data(None),
            Some(&hold),
            &config,
        )
        .await
        .err()
        .context("The held main reader allowed image replacement.")?;
        assert!(error.is::<tokio::sync::TryLockError>(), "{error:#}");
        for kind in [Kind::Identity, Kind::Usage] {
            let connection = crate::app_recovery::open_read_only(&auxiliary::path(&original, id, kind)?)?;
            let value: String = connection.query_row("SELECT value FROM import_fixture", [], |row| row.get(0))?;
            connection.verify_read()?;
            assert_eq!(value, "imported");
        }
        let value: String = held.query_row("SELECT value FROM fixture", [], |row| row.get(0))?;
        assert_eq!(value, "before");
        assert!(has_pending(&original, id)?);
        assert!(crate::maintenance::pause(&original, id).is_some());
        drop(held);
        drop(state);
        tokio::time::sleep(Duration::from_secs(16)).await;
        fs::remove_dir_all(&original)?;
        let recovered = root.join("recovered");
        fs::create_dir(&recovered)?;
        let state = AppState::for_test(&recovered);
        let repository = config.repository(Store::Installation)?;
        let database = Database::recover(repository.clone(), crate::installation::database::path(&recovered)).await?;
        state.app_recovery.install_database(
            "installation".into(),
            crate::installation::database::path(&recovered),
            repository,
            database,
        )?;
        let repository = config.repository(Store::App(id))?;
        let replayed = root.join("main-replayed.sqlite");
        let mut recovery = repository.begin_recovery(&replayed, HeadClaim::WhenFree).await?;
        let package = recovery.materialize_app_cut(&recovered.join("cut")).await?;
        crate::app_recovery::repository::validate_restored(&recovered.join("cut"), id, &package, &replayed)?;
        fs::create_dir_all(layout::apps(&recovered))?;
        fs::rename(layout::folder(&recovered.join("cut"), id), layout::folder(&recovered, id))?;
        recovery.relocate_database(&layout::database(&recovered, id))?;
        recovery.mark_app_cut_ready().await?;
        let database = Database::open_recovered(recovery).await?;
        state.app_recovery.install_database(id.into(), layout::database(&recovered, id), repository, database)?;
        auxiliary::recover_app(&recovered, &state.app_recovery, &config, id, HeadClaim::WhenFree).await?;
        resume_configured(&state, &config).await?;
        assert!(!has_pending(&recovered, id)?);
        assert!(crate::maintenance::pause(&recovered, id).is_none());
        let connection = crate::app_recovery::open_read_only(&layout::database(&recovered, id))?;
        assert_eq!(connection.query_row("SELECT value FROM fixture", [], |row| row.get::<_, String>(0))?, "imported");
        connection.verify_read()?;
        Ok(())
    }
}
