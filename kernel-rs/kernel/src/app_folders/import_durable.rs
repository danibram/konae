use super::*;
use crate::app_recovery::{
    StorageConfig,
    auxiliary::{self, Kind},
};
use konae_backup::{SqliteSnapshot, database_log::{PreparedAppCut, Repository}};
use rusqlite::{OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{fs, sync::Arc};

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

pub fn has_pending(root: &Path, id: &str) -> Result<bool> {
    let connection = crate::installation::database::open(root)?;
    let exists = if crate::table_exists(&connection, "installation_app_imports")? {
        connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM installation_app_imports WHERE app_id=?1)",
            [id],
            |row| row.get(0),
        )?
    } else {
        false
    };
    connection.verify_read()?;
    Ok(exists)
}

struct ConfirmedImport(Pending);

impl ConfirmedImport {
    fn register(state: &AppState, pending: Pending) -> Result<Self> {
        let result = (|| {
            let connection = crate::installation::database::open(&state.data_root)?;
            install(&connection)?;
            connection.execute(
                "INSERT INTO installation_app_imports(app_id,pending) VALUES(?1,?2)",
                params![pending.app, serde_json::to_string(&pending)?],
            )?;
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
        install(&connection)?;
        let entries = connection
            .prepare("SELECT pending FROM installation_app_imports ORDER BY app_id")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        connection.verify_read()?;
        Ok(entries
            .into_iter()
            .map(|entry| Ok(Self(serde_json::from_str(&entry)?))))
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
    } else {
        match fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    fs::File::open(path.parent().context("Maintenance path has no parent.")?)?.sync_all()?;
    Ok(())
}

fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') || name == "node_modules" {
            continue;
        }
        let kind = entry.file_type()?;
        ensure!(!kind.is_symlink(), "Import staging refuses symbolic links.");
        if kind.is_dir() {
            copy_tree(&entry.path(), &target.join(name))?;
        } else {
            ensure!(kind.is_file(), "Import staging requires regular files.");
            fs::copy(entry.path(), target.join(name))?;
        }
    }
    Ok(())
}

fn snapshot(source: &Path, target: &Path) -> Result<()> {
    let fence = crate::app_recovery::open_read_only(source)?;
    SqliteSnapshot::pin(source)?.materialize(target, || Ok(()))?;
    fence.verify_read()
}

fn close_staged_sqlite(root: &Path, id: &str) -> Result<()> {
    for name in ["database.sqlite", "identity.sqlite", usage::USAGE_DATABASE, layout::SECRETS_DATABASE] {
        let path = layout::data(root, id).join(name);
        let image = path.with_extension("confirmed-image");
        crate::app_db::forget(&path);
        SqliteSnapshot::pin(&path)?.materialize(&image, || Ok(()))?;
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = path.with_file_name(format!("{name}{suffix}"));
            if sidecar.try_exists()? { fs::remove_file(sidecar)?; }
        }
        fs::rename(image, path)?;
    }
    Ok(())
}

async fn stage_current(state: &AppState, id: &str, root: &Path) -> Result<()> {
    let folder = layout::folder(root, id);
    fs::create_dir_all(layout::private(root, id))?;
    fs::create_dir_all(layout::files(root, id))?;
    fs::copy(
        layout::settings(&state.data_root, id),
        layout::settings(root, id),
    )?;
    fs::copy(
        layout::record(&state.data_root, id),
        layout::record(root, id),
    )?;
    copy_tree(
        &layout::sources(&state.data_root, id),
        &layout::sources(root, id),
    )?;
    for name in [
        "database.sqlite",
        "identity.sqlite",
        crate::usage::USAGE_DATABASE,
        layout::SECRETS_DATABASE,
    ] {
        snapshot(
            &layout::data(&state.data_root, id).join(name),
            &layout::data(root, id).join(name),
        )?;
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
        if live_index.exists() {
            fs::read(live_index)?
        } else {
            b"[]".to_vec()
        },
    )?;
    Ok(())
}

async fn fill_missing_blobs(state: &AppState, id: &str, root: &Path) -> Result<()> {
    for reference in crate::modules::blob_references_in_data_dir(&layout::data(root, id))? {
        let path = layout::files(root, id).join(format!("{}.blob", reference.id));
        if path.is_file() {
            continue;
        }
        let (mut blob, _) = state
            .files
            .store
            .get_for_copy(id, &reference.id)
            .await?
            .context("Import references a missing file.")?;
        ensure!(
            blob.length == reference.size,
            "Import file size differs from its reference."
        );
        let mut output = tokio::fs::File::create(path).await?;
        ensure!(
            tokio::io::copy(&mut blob.reader, &mut output).await? == reference.size,
            "Import file ended early."
        );
        output.sync_all().await?;
    }
    Ok(())
}

pub async fn replace(
    state: &AppState,
    deployment: &Deployment,
    incoming: Incoming,
    schema: Option<(&Target, Option<&str>)>,
) -> Result<Change> {
    let config =
        StorageConfig::from_env()?.context("Durable import requires installation storage.")?;
    replace_configured(state, deployment, incoming, schema, &config, None).await
}

pub(super) async fn replace_with_release(
    state: &AppState,
    deployment: &Deployment,
    incoming: Incoming,
    release: super::ImportRelease,
) -> Result<()> {
    let config = StorageConfig::from_env()?.context("Durable import requires installation storage.")?;
    replace_configured(state, deployment, incoming, None, &config, Some(release)).await?;
    Ok(())
}

async fn replace_configured(
    state: &AppState,
    deployment: &Deployment,
    incoming: Incoming,
    schema: Option<(&Target, Option<&str>)>,
    config: &StorageConfig,
    release: Option<super::ImportRelease>,
) -> Result<Change> {
    let id = &deployment.id;
    state
        .app_recovery
        .allow_store_change(id, "import app data")?;
    ensure!(
        !has_pending(&state.data_root, id)?,
        "This app has a pending import. Resume it before importing again."
    );
    let _generation = state.copies.generations.read().await;
    ensure!(
        tokio::task::spawn_blocking(usage::flush_status).await?,
        "Could not drain Usage before import."
    );
    let _identity = database_lock(state, &format!("identity:{id}")).await;
    let marker = maintenance_path(&state.data_root, id);
    let previous = match fs::read(&marker) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    crate::maintenance::set(&state.data_root, id, true)?;
    let stage = state
        .data_root
        .join("transfers")
        .join(format!(".durable-import-{}", Uuid::new_v4()));
    fs::create_dir_all(&stage)?;
    let _cleanup = Cleanup(stage.clone());
    let workspace = stage;
    let stage = workspace.join("package");
    let build = workspace.join("build");
    let prepared=async {
        stage_current(state,id,&stage).await?;
        let main=layout::database(&stage,id);
        if let Some(source)=&incoming.database { fs::copy(source,&main)?; }
        let change=match (&incoming.database,schema,release.as_ref()) {
            (Some(_),Some((target,confirmation)),None)=>schema_change::apply_with_transforms(&main,&target.sql,&target.program,target.schema_transforms.as_deref(),Mode::Apply(confirmation))?,
            _=>Change::default(),
        };
        crate::notify::validate_imported_intents(&main)?;
        crate::modules::resume_imported_work(&main)?;
        if let Some(source)=&incoming.identity {
            let identity=layout::identity(&stage,id);
            fs::copy(source,&identity)?;
            AuthService::open(&identity)?;
            carry_access(&identity,&layout::identity(&state.data_root,id))?;
        }
        let usage=layout::usage(&stage,id);
        if let Some(source)=&incoming.usage {
            remove_database(&usage);
            fs::copy(source,&usage)?;
        } else if release.is_none() || incoming.database.is_some() || incoming.files.is_some() || incoming.identity.is_some() {
            remove_database(&usage);
            Connection::open(&usage)?.execute_batch("VACUUM;")?;
        }
        if let Some(archive)=&incoming.files {
            let accounts=crate::app_db::read_optional(&layout::identity(&stage,id))?;
            let files=layout::files(&stage,id);
            let local=Arc::new(file_store::LocalFolder::new(&stage));
            let blobs=file_store::BlockingFiles::new(local,id);
            let references=package::references_for_archive(archive,Some(&main),&stage)?;
            let (archive,limits)=(archive.clone(),state.files.limits);
            tokio::task::spawn_blocking(move || package::unpack_files_with_references(&archive,accounts.as_deref(),Some((&files,&blobs)),&limits,&references)).await??;
        }
        fill_missing_blobs(state,id,&stage).await?;
        let release = match release {
            Some(release) => {
                let mut candidate = state.clone();
                candidate.data_root = stage.clone();
                candidate.app_recovery = Default::default();
                candidate.db_locks = Default::default();
                candidate.files = file_store::Files::new(Arc::new(file_store::LocalFolder::new(&stage)), state.files.limits);
                candidate.deployments = Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::from([(deployment.hostname.clone(), deployment.clone())])));
                candidate.copies = Default::default();
                candidate.dispatcher = Arc::new(execution::Dispatcher::default());
                candidate.functions = Arc::new(functions::runtime::Runtime::from_env()?);
                let response = copies::Pending::through_catalogue(async {
                    Ok(crate::deployments::stage_import_release(&candidate, release.input).await)
                }).await?;
                let status = response.status();
                if !status.is_success() {
                    let bytes = axum::body::to_bytes(response.into_body(), 65536).await?;
                    anyhow::bail!("Import release failed ({status}): {}", String::from_utf8_lossy(&bytes));
                }
                let reference = crate::installation::source_objects::capture_configured(&stage, id, config).await?;
                fs::create_dir_all(build.join(".konae"))?;
                fs::copy(layout::settings(&stage,id), build.join(layout::SETTINGS_FILE))?;
                fs::copy(layout::record(&stage,id), build.join(".konae/deployment.json"))?;
                for name in ["dist", "server"] {
                    let from = layout::folder(&stage,id).join(name);
                    if from.exists() { fs::rename(from, build.join(name))?; }
                }
                Some(ReleaseReference { owner: release.owner, revision: release.revision, metadata: release.metadata, reference })
            }
            None => None,
        };
        let settings=Settings::read(&stage,id)?;
        let released=settings.released.as_ref().context("Import target has no published settings.")?;
        let db=Connection::open_with_flags(&main,OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        ensure!(crate::schema_transform::fingerprint(&db)?==crate::schema_transform::fingerprint_schema(&released.schema_sql)?,
            "Durable data import must match the published schema. Publish the new rules and schema together first.");
        drop(db);
        restore_maintenance(&stage, id, previous.as_deref())?;
        close_staged_sqlite(&stage,id)?;
        let files=file_store::LocalFolder::new(&stage);
        let cut=crate::app_recovery::repository::prepare(&config.repository(id)?,&stage,id,&files,None).await?;
        let permissions=crate::digest(b"installation app import package");
        let package=config.repository("installation")?.prepare_app_cut(&stage,json!({"publishedRevision":1,"permissionsSha256":permissions,"appId":id}),1,&permissions).await?;
        Ok::<_,anyhow::Error>((change,Pending {version:1,operation:Uuid::new_v4().to_string(),app:id.clone(),package,cut,maintenance:previous.clone(),release}))
    }.await;
    let (change, pending) = match prepared {
        Ok(value) => value,
        Err(error) => {
            restore_maintenance(&state.data_root, id, previous.as_deref())?;
            return Err(error);
        }
    };
    let confirmed = ConfirmedImport::register(state, pending)?;
    apply(state, &config, &confirmed).await?;
    if confirmed.0.release.is_some() {
        let activated = async {
            ensure!(crate::deployments::retain_recovered_build(&build, &layout::folder(&state.data_root, id), id).await?,
                "The imported publication needs its build regenerated.");
            let existing = crate::load_deployments(&state.data_root, &state.public_origin).await?;
            let published = existing.into_values().find(|app| &app.id == id).context("The imported publication remains unavailable.")?;
            let artifact = functions::read_artifact(&layout::server(&state.data_root, id))?;
            let prepared = functions::prepare_artifact(state, artifact.as_ref()).await?;
            state.functions.retain_prepared(id, prepared);
            state.deployments.write().await.insert(published.hostname.clone(), published.clone());
            http::routes_published(&published);
            state.functions.release_changed(id, &published.artifact_version).await;
            Ok::<_, anyhow::Error>(())
        }.await;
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
    crate::maintenance::set(&state.data_root, id, true)?;
    let stage = state
        .data_root
        .join("transfers")
        .join(format!(".resume-import-{}", Uuid::new_v4()));
    fs::create_dir_all(&stage)?;
    let _cleanup = Cleanup(stage.clone());
    let result = async {
        let root = stage.join("package");
        let package = config
            .repository("installation")?
            .materialize_prepared(&pending.package, &root)
            .await?;
        ensure!(
            package.metadata["appId"].as_str() == Some(id.as_str()),
            "Import package names another app."
        );
        let cut_root = stage.join("cut");
        let cut = config
            .repository(id)?
            .materialize_prepared(&pending.cut, &cut_root)
            .await?;
        let main = layout::database(&root, id);
        crate::app_recovery::repository::validate_restored(&cut_root, id, &cut, &main)?;
        crate::app_recovery::repository::publish_verified_file_blobs(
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
            database
                .replace_image(auxiliary::path(&root, id, kind)?)
                .await?;
        }
        state
            .app_recovery
            .database(id)
            .context("Import main writer is missing.")?
            .replace_with_app_cut(main, pending.cut.clone())
            .await?;
        let live_files = layout::files(&state.data_root, id);
        fs::create_dir_all(&live_files)?;
        write_atomic(
            &live_files.join("index.json"),
            &fs::read(layout::files(&root, id).join("index.json"))?,
        )
        .await?;
        crate::files::invalidate_file_index(&live_files);
        crate::app_recovery::repository::verify_file_owners_against_identity(&state.data_root, id)?;
        state.app_recovery.verify_available(id).await?;
        if let Some(release) = &pending.release {
            let marker = layout::private(&state.data_root,id).join(crate::installation::source_objects::REBUILD_PENDING);
            let settings = Settings::read(&root,id)?;
            let record = fs::read(layout::record(&root,id))?;
            let installed: Installed = serde_json::from_slice(&record)?;
            let source = sources::read(&root,id).await?;
            sources::materialize_version(&state.data_root, id, source.as_ref(), &settings, Some(&installed)).await?;
            write_atomic(&marker, br#"{"reason":"Rebuild the imported publication before serving."}"#).await?;
            for path in [layout::dist(&state.data_root,id), layout::server(&state.data_root,id)] {
                if path.exists() { fs::remove_dir_all(path)?; }
            }
            ensure!(!release.reference.is_empty(), "Missing imported source reference.");
        }
        let mut connection = crate::installation::database::open(&state.data_root)?;
        let tx = connection.transaction()?;
        if let Some(release) = &pending.release {
            ensure!(tx.execute("UPDATE projects SET revision=revision+1,sources=sources+1,body=?1 WHERE id=?2 AND owner=?3 AND revision=?4",
                params![release.metadata.to_string(), id, release.owner, release.revision])? == 1, "The project changed before the import could complete.");
            for kind in ["draft", "released"] {
                crate::installation::source_objects::set_reference(&tx,id,kind,Some(&release.reference))?;
            }
        }
        ensure!(tx.execute(
            "DELETE FROM installation_app_imports WHERE app_id=?1 AND pending=?2",
            params![id, serde_json::to_string(pending)?],
        )? == 1, "The import control changed before completion.");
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

pub async fn save_backup(
    state: &AppState,
    id: &str,
    folder: &Path,
    record: &DatabaseBackup,
) -> Result<()> {
    if !state.app_recovery.protects(id) {
        return Ok(());
    }
    let config = StorageConfig::from_env()?.context("Backup requires installation storage.")?;
    let permissions = crate::digest(b"installation app import backup");
    let package = config
        .repository("installation")?
        .prepare_app_cut(
            folder,
            json!({"publishedRevision":1,"permissionsSha256":permissions,"appId":id}),
            1,
            &permissions,
        )
        .await?;
    let connection = crate::installation::database::open(&state.data_root)?;
    install(&connection)?;
    connection.execute("INSERT INTO installation_app_import_backups(app_id,backup_id,package,record) VALUES(?1,?2,?3,?4)",params![id,record.id,serde_json::to_string(&package)?,serde_json::to_string(record)?])?;
    connection.verify_read()
}

fn restore_backup_catalogue(state: &AppState) -> Result<()> {
    let connection = crate::installation::database::open(&state.data_root)?;
    install(&connection)?;
    let entries = connection
        .prepare("SELECT app_id,backup_id,record FROM installation_app_import_backups")?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    connection.verify_read()?;
    drop(connection);
    for (app, id, record) in entries {
        if !state.app_recovery.protects(&app) { continue; }
        ensure!(
            crate::runtime::valid_app_id(&app) && uuid::Uuid::parse_str(&id).is_ok(),
            "Invalid durable app backup identity."
        );
        let folder = layout::backups(&state.data_root, &app);
        fs::create_dir_all(&folder)?;
        fs::write(folder.join(format!("{id}.json")), record)?;
    }
    Ok(())
}

pub async fn materialize_backup(state: &AppState, id: &str, record: &DatabaseBackup) -> Result<()> {
    if !state.app_recovery.protects(id) {
        return Ok(());
    }
    let config = StorageConfig::from_env()?.context("Backup requires installation storage.")?;
    let saved = {
        let connection = crate::installation::database::open(&state.data_root)?;
        install(&connection)?;
        let saved=connection.query_row("SELECT package FROM installation_app_import_backups WHERE app_id=?1 AND backup_id=?2",params![id,record.id],|row|row.get::<_,String>(0)).optional()?;
        connection.verify_read()?;
        saved.context("This backup has no confirmed S3 reference.")?
    };
    let repository = config.repository("installation")?;
    materialize_saved_backup(&state.data_root, &repository, id, record, &saved).await
}

pub(crate) async fn prepare_backups_for_copy(state: &AppState) -> Result<()> {
    let Some(config) = StorageConfig::from_env()? else { return Ok(()) };
    let entries = {
        let db = crate::installation::database::open_with_flags(
            crate::installation::database::path(&state.data_root), OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let entries = db
            .prepare("SELECT app_id, backup_id, record, package FROM installation_app_import_backups ORDER BY app_id, backup_id")?
            .query_map([], |row| Ok((
                row.get::<_, String>(0)?, row.get::<_, String>(1)?,
                row.get::<_, String>(2)?, row.get::<_, String>(3)?,
            )))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        db.verify_read()?;
        entries
    };
    let repository = config.repository("installation")?;
    for (app, id, record, package) in entries {
        if !state.app_recovery.protects(&app) { continue; }
        let record: DatabaseBackup = serde_json::from_str(&record)?;
        ensure!(record.id == id, "Backup reference belongs to another backup.");
        materialize_saved_backup(&state.data_root, &repository, &app, &record, &package)
            .await
            .with_context(|| format!("Cannot prepare backup {id} of app {app} for the copy."))?;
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
    if target.is_dir() {
        return Ok(());
    }
    let staging = directory.join(format!(".backup-{}", uuid::Uuid::new_v4()));
    let _cleanup = Cleanup(staging.clone());
    repository
        .materialize_prepared(&serde_json::from_str(package)?, &staging)
        .await?;
    match fs::rename(staging, &target) {
        Ok(()) => Ok(()),
        Err(_) if target.is_dir() => Ok(()),
        Err(error) => Err(error.into()),
    }
}

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use konae_backup::database_log::Database;
    use std::time::Duration;

    async fn seed(root: &Path, id: &str) -> Result<Deployment> {
        fs::create_dir_all(layout::sources(root, id))?;
        fs::create_dir_all(layout::private(root, id))?;
        fs::create_dir_all(layout::files(root, id))?;
        fs::write(layout::sources(root, id).join("index.html"), b"fixture")?;
        fs::write(layout::files(root, id).join("index.json"), b"[]")?;
        let schema = "CREATE TABLE IF NOT EXISTS fixture(value TEXT);";
        let digest = crate::sources::digest_folder(&layout::sources(root, id)).await?;
        let mut settings = Settings::new(
            id,
            "Import fixture",
            "import-fixture",
            &json!({"visibility":"private"}),
        );
        settings.modules.get_mut("auth").unwrap()["on"] = json!(false);
        let released = crate::ReleasedSettings {
            name: settings.name.clone(),
            slug: settings.slug.clone(),
            visibility: settings.visibility.clone(),
            signup_policy: settings.signup_policy.clone(),
            sign_in_methods: settings.sign_in_methods.clone(),
            contact_email: None,
            manifest: settings.manifest.clone(),
            actions: "{}".into(),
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
            actions: "{}".into(),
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
        ensure!(
            endpoint.starts_with("http://127.0.0.1:"),
            "Test requires loopback S3."
        );
        let config = StorageConfig {
            bootstrap: true,
            s3: file_store::S3Settings {
                endpoint,
                region: "us-east-1".into(),
                path_style: true,
                bucket: std::env::var("KONAE_TEST_S3_BUCKET")?,
                access_key: std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
                secret_key: std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
            },
            key: Arc::new(konae_backup::CopyKey::derive(
                "durable import fixture secret",
            )),
        };
        let root = std::env::temp_dir().join(format!("konae-import-recovery-{}", Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = Cleanup(root.clone());
        let original = root.join("original");
        fs::create_dir(&original)?;
        let id = "app_import_recovery";
        let deployment = seed(&original, id).await?;
        let state = AppState::for_test(&original);
        let seed = root.join("installation-seed.sqlite");
        Connection::open(&seed)?.execute_batch("VACUUM;")?;
        let repository = config.repository("installation")?;
        let database = Database::create(
            repository.clone(),
            seed,
            crate::installation::database::path(&original),
        )
        .await?;
        state.app_recovery.install_database(
            "installation".into(),
            crate::installation::database::path(&original),
            repository,
            database,
        )?;
        let repository = config.repository(id)?;
        let cut = crate::app_recovery::repository::prepare(
            &repository,
            &original,
            id,
            state.files.store.as_ref(),
            None,
        )
        .await?;
        let seed = root.join("main-seed.sqlite");
        SqliteSnapshot::pin(&layout::database(&original, id))?.materialize(&seed, || Ok(()))?;
        remove_database(&layout::database(&original, id));
        let database = Database::create_with_app_cut(
            repository.clone(),
            seed,
            layout::database(&original, id),
            cut,
        )
        .await?;
        state.app_recovery.install_database(
            id.into(),
            layout::database(&original, id),
            repository,
            database,
        )?;
        let identity = root.join("incoming-identity.sqlite");
        let usage = root.join("incoming-usage.sqlite");
        AuthService::open(&layout::identity(&original, id))?;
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
        auxiliary::enroll_app(&original, &state.app_recovery, &config, id).await?;
        let incoming = root.join("incoming.sqlite");
        Connection::open(&incoming)?.execute_batch(
            "CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('imported');",
        )?;
        let held = crate::app_recovery::open_read_only(&layout::database(&original, id))?;
        let error = replace_configured(
            &state,
            &deployment,
            Incoming {
                database: Some(incoming),
                identity: Some(identity),
                files: None,
                usage: Some(usage),
            },
            None,
            &config,
            None,
        )
        .await
        .err()
        .context("The held main reader allowed image replacement.")?;
        assert!(error.is::<tokio::sync::TryLockError>(), "{error:#}");
        for kind in [Kind::Identity, Kind::Usage] {
            let connection =
                crate::app_recovery::open_read_only(&auxiliary::path(&original, id, kind)?)?;
            let value: String =
                connection.query_row("SELECT value FROM import_fixture", [], |row| row.get(0))?;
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
        let repository = config.repository("installation")?;
        let database = Database::recover(
            repository.clone(),
            crate::installation::database::path(&recovered),
        )
        .await?;
        state.app_recovery.install_database(
            "installation".into(),
            crate::installation::database::path(&recovered),
            repository,
            database,
        )?;
        let repository = config.repository(id)?;
        let replayed = root.join("main-replayed.sqlite");
        let mut recovery = repository.begin_recovery(&replayed).await?;
        let package = recovery.materialize_app_cut(&recovered.join("cut")).await?;
        crate::app_recovery::repository::validate_restored(
            &recovered.join("cut"),
            id,
            &package,
            &replayed,
        )?;
        fs::create_dir_all(layout::apps(&recovered))?;
        fs::rename(
            layout::folder(&recovered.join("cut"), id),
            layout::folder(&recovered, id),
        )?;
        recovery.relocate_database(&layout::database(&recovered, id))?;
        recovery.mark_app_cut_ready().await?;
        let database = Database::open_recovered(recovery).await?;
        state.app_recovery.install_database(
            id.into(),
            layout::database(&recovered, id),
            repository,
            database,
        )?;
        auxiliary::recover_app(&recovered, &state.app_recovery, &config, id).await?;
        resume_configured(&state, &config).await?;
        assert!(!has_pending(&recovered, id)?);
        assert!(crate::maintenance::pause(&recovered, id).is_none());
        let connection = crate::app_recovery::open_read_only(&layout::database(&recovered, id))?;
        assert_eq!(
            connection.query_row("SELECT value FROM fixture", [], |row| row
                .get::<_, String>(0))?,
            "imported"
        );
        connection.verify_read()?;
        Ok(())
    }
}
