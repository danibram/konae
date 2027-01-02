#[path = "import_durable.rs"]
mod durable;
#[path = "import_local.rs"]
mod local;
pub(crate) use durable::{
    DurableBackup, adopt_backups, backup_catalogue, backup_reference, backup_references_match, delete_app,
    materialize_backups, prepare_backups_for_copy, restore_backup_records, seal_local_backups,
};
pub use durable::{has_pending, materialize_backup, resume_pending};
pub(crate) use local::{
    LocalImport, in_progress as local_import_in_progress, recover_local_imports, require_local_imports_resolved,
};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::deployments::{Recorded, persist_settings_and_record};
use crate::package::VerifiedPackage;
use crate::schema_change::{self, Change, Mode};
use crate::*;

pub const HOLDS_DATA: &str = "data";
pub const HOLDS_SOURCES: &str = "sources";

const SOURCES_FILE: &str = "sources.json";
const RELEASE_FILE: &str = "release.json";

pub struct Target {
    pub sql: String,
    pub program: ActionProgram,
    pub schema_transforms: Option<String>,
    search: crate::app_data::search::Search,
}

impl Target {
    fn release(input: &DeployInput, modules: &std::collections::BTreeMap<String, Value>) -> Result<Self> {
        let input = input.restored()?;
        let source = |file: &str| input.project.files.get(file).map(String::as_str);
        Ok(Self {
            sql: source("schema.sql").unwrap_or_default().into(),
            program: read_actions(source("actions.json"))?,
            schema_transforms: source("schema-transforms.json").map(str::to_owned),
            search: crate::app_data::search::Search::parse(
                source(crate::app_data::search::FILE),
                crate::modules::is_on(modules, "search"),
            )?,
        })
    }

    pub fn sources(state: &AppState, id: &str) -> Result<Self> {
        let sources = layout::sources(&state.data_root, id);
        let settings = Settings::read(&state.data_root, id)?;
        Ok(Self {
            sql: read_optional_transform_document(&sources.join("schema.sql"))?.unwrap_or_default(),
            program: read_actions(read_optional_transform_document(&sources.join("actions.json"))?.as_deref())?,
            schema_transforms: read_optional_transform_document(&sources.join("schema-transforms.json"))?,
            search: crate::app_data::search::Search::parse(
                read_optional_transform_document(&sources.join(crate::app_data::search::FILE))?.as_deref(),
                crate::modules::is_on(&settings.modules, "search"),
            )?,
        })
    }

    pub fn live(state: &AppState, deployment: &Deployment) -> Result<Self> {
        let settings = Settings::read(&state.data_root, &deployment.id)?;
        Ok(Self {
            sql: live_schema(&layout::database(&state.data_root, &deployment.id))?,
            program: read_actions(Some(&deployment.actions))?,
            schema_transforms: settings.released.and_then(|released| released.schema_transforms),
            search: crate::app_data::search::Search::published(deployment)?,
        })
    }

    fn schema(&self) -> schema_change::TargetSchema<'_> {
        schema_change::TargetSchema {
            definition: &self.sql,
            actions: &self.program,
            transforms: self.schema_transforms.as_deref(),
            search: &self.search,
        }
    }
}

fn read_actions(source: Option<&str>) -> Result<ActionProgram> {
    serde_json::from_str(source.unwrap_or(r#"{"version":1,"actions":{}}"#)).context("The app's actions cannot be read.")
}

fn read_optional_transform_document(path: &Path) -> Result<Option<String>> {
    Ok(crate::optional_file(std::fs::read_to_string(path))?)
}

pub enum Outcome {
    NeedsConfirmation(Change),
    Imported { backup: Value, change: Change },
}

#[derive(Default)]
struct Incoming {
    database: Option<PathBuf>,
    identity: Option<PathBuf>,
    files: Option<PathBuf>,
    usage: Option<PathBuf>,
}

impl Incoming {
    fn from_package(state: &AppState, package: &VerifiedPackage<'_>, deployment: &Deployment) -> Result<Self> {
        let uploads = package.uploads(state, &deployment.project_id)?;
        if uploads.iter().any(|(content, _)| content.name == "identity") {
            ensure!(
                package.uses_passkeys() == crate::app_accounts::policy::passkeys(deployment),
                "Imported accounts require the same sign-in method."
            );
        }
        let find = |name| uploads.iter().find(|(content, _)| content.name == name).map(|(_, path)| path.clone());
        Ok(Self { database: find("database"), identity: find("identity"), files: find("files"), usage: find("usage") })
    }

    fn components(&self) -> impl Iterator<Item = (&'static str, &Path)> {
        [("database", &self.database), ("identity", &self.identity), ("files", &self.files), ("usage", &self.usage)]
            .into_iter()
            .filter_map(|(name, path)| path.as_deref().map(|path| (name, path)))
    }

    fn size(&self) -> u64 {
        self.components().filter_map(|(_, path)| std::fs::metadata(path).ok()).map(|metadata| metadata.len()).sum()
    }

    fn from_backup_folder(folder: &Path) -> Self {
        let present = |name: &str| Some(folder.join(name)).filter(|path| path.is_file());
        Self {
            database: present("database.sqlite"),
            identity: present("identity.sqlite"),
            files: present("files.tar"),
            usage: present(usage::USAGE_DATABASE),
        }
    }
}

fn copy_component(source: Option<&Path>, destination: PathBuf) -> Result<Option<PathBuf>> {
    source
        .map(|source| {
            std::fs::copy(source, &destination)?;
            Ok(destination)
        })
        .transpose()
}

fn stage_database(
    incoming: &Incoming,
    current_files: Option<PathBuf>,
    destination: PathBuf,
    schema: Option<(&Target, Option<&str>)>,
    published: Option<&Deployment>,
) -> Result<(Option<PathBuf>, Change)> {
    let database = copy_component(incoming.database.as_deref(), destination)?;
    let Some(path) = database.as_deref() else {
        return Ok((None, Change::default()));
    };
    if incoming.files.is_none()
        && let Some(files) = current_files
    {
        crate::file_intake::retained::check_kept_files(path, &files)?;
    }
    let change = if let Some((target, confirmation)) = schema {
        schema_change::apply_target(path, target.schema(), Mode::Apply(confirmation))?
    } else {
        if let Some(deployment) = published {
            crate::app_data::search::restore_projection(path, deployment)?;
        }
        Change::default()
    };
    Ok((database, change))
}

struct FileImport<'a> {
    identity: &'a Path,
    database: &'a Path,
    scratch: &'a Path,
    destination: PathBuf,
}

impl FileImport<'_> {
    async fn stage(
        self,
        state: &AppState,
        id: &str,
        archive: &Path,
        store: std::sync::Arc<dyn file_store::FileStore>,
        purpose: RestorePurpose,
    ) -> Result<()> {
        let accounts =
            if purpose == RestorePurpose::Requested { crate::app_db::read_optional(self.identity)? } else { None };
        let archive = archive.to_owned();
        let database = self.database.to_owned();
        let scratch = self.scratch.to_owned();
        let limits = state.files.limits;
        let files = self.destination;
        let history = match crate::app_recovery::StorageConfig::from_env()?
            .filter(crate::app_recovery::StorageConfig::has_points)
        {
            Some(config) => Some(config.app_repository(&state.data_root, crate::app_recovery::Store::App(id))?),
            None => None,
        };
        file_store::BlockingFiles::run(store, id, move |blobs| {
            let blobs = blobs.beside_history(history);
            let policy = (purpose == RestorePurpose::Requested)
                .then_some(package::ImportFiles { accounts: accounts.as_deref(), limits: &limits });
            package::materialize_archive(&archive, Some(&database), &scratch, Some((&files, &blobs)), policy)
        })
        .await??;
        Ok(())
    }
}

fn idempotent_create_sql(sql: &str) -> Option<String> {
    ["CREATE TABLE", "CREATE UNIQUE INDEX", "CREATE INDEX"].iter().find_map(|keyword| {
        let head = sql.get(..keyword.len()).filter(|head| head.eq_ignore_ascii_case(keyword))?;
        let rest = &sql[head.len()..];
        Some(if rest.trim_start().get(..13).is_some_and(|word| word.eq_ignore_ascii_case("IF NOT EXISTS")) {
            sql.to_owned()
        } else {
            format!("{keyword} IF NOT EXISTS{rest}")
        })
    })
}

pub fn live_schema(path: &Path) -> Result<String> {
    let connection = crate::app_recovery::open_read_only(path)?;
    let mut statement = connection.prepare(
        &format!("SELECT sql FROM sqlite_master WHERE type IN ('table','index') AND sql IS NOT NULL AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' AND lower(name) NOT IN ({}) AND lower(tbl_name) NOT IN ({}) AND lower(name) NOT GLOB '__konae_fts_*' ORDER BY rowid", crate::modules::reserved_sql_names(), crate::modules::reserved_sql_names()),
    )?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut schema = String::new();
    for sql in rows {
        let sql = sql?;
        schema.push_str(
            &idempotent_create_sql(&sql)
                .with_context(|| format!("The live database holds a statement the Kernel cannot read back: {sql}"))?,
        );
        schema.push_str(";\n");
    }
    connection.verified_read(schema)
}

fn remove_database(path: &Path) {
    for file in konae_backup::sqlite_files::paths(path) {
        let _ = std::fs::remove_file(file);
    }
}

fn plan(state: &AppState, database: Option<&Path>, target: &Target) -> Result<Change> {
    let Some(database) = database else {
        return Ok(Change::default());
    };
    let scratch = state.data_root.join("transfers").join(format!(".import-plan-{}.sqlite", Uuid::new_v4()));
    std::fs::create_dir_all(state.data_root.join("transfers"))?;
    schema_change::plan_copy(&scratch, target.schema(), |path| {
        std::fs::copy(database, path)?;
        Ok(())
    })
}

pub async fn import_data(
    locks: &ProjectImport<'_>,
    package: &VerifiedPackage<'_>,
    release: Option<&DeployInput>,
    confirmation: Option<&str>,
) -> Result<Outcome> {
    let (state, deployment) = (locks.state, &locks.deployment);
    let target = match release {
        Some(input) => {
            locks.check_release(input)?;
            Target::release(input, &deployment.modules)?
        }
        None => Target::live(state, deployment)?,
    };
    let incoming = Incoming::from_package(state, package, deployment)?;
    let holds: &[&str] = if release.is_some() { &[HOLDS_DATA, HOLDS_SOURCES] } else { &[HOLDS_DATA] };
    import_incoming(state, deployment, incoming, &target, confirmation, holds).await
}

pub struct ImportRelease {
    pub input: DeployInput,
    pub owner: String,
    pub revision: u64,
    pub metadata: Value,
}

pub struct ProjectImport<'a> {
    state: &'a AppState,
    deployment: Deployment,
    _publication: crate::ProjectPublication,
}

impl<'a> ProjectImport<'a> {
    pub async fn lock(state: &'a AppState, observed: &Deployment) -> Result<Self> {
        let publication =
            crate::AppLock::lock_project_publication(state, &observed.project_id, &observed.id, true).await;
        let deployment = state
            .deployments
            .read()
            .await
            .values()
            .find(|app| app.id == observed.id && app.project_id == observed.project_id)
            .cloned()
            .context("Deployment not found.")?;
        Ok(Self { state, deployment, _publication: publication })
    }

    fn check_release(&self, input: &DeployInput) -> Result<()> {
        ensure!(input.project.id == self.deployment.project_id, "The release belongs to another project.");
        Ok(())
    }

    pub async fn restore_before_import(&self, backup_id: &str) -> Result<Value> {
        let _switch = crate::app_data::lock_release_switch(self.state, &self.deployment.id).await;
        self.restore_before_import_held(backup_id).await
    }

    async fn restore_before_import_held(&self, backup_id: &str) -> Result<Value> {
        let path = layout::backups(&self.state.data_root, &self.deployment.id).join(format!("{backup_id}.json"));
        let record = serde_json::from_slice(&tokio::fs::read(path).await?)?;
        let publication =
            prepare_source_restore(self.state, &self.deployment.id, &record, RestorePurpose::Rollback).await?;
        restore_backup_held(self.state, &self.deployment, &record, publication, RestorePurpose::Rollback, None).await
    }
}

pub enum ImportPublication {
    Imported { backup: Value, deployment: Box<Deployment> },
    RestoredAfterRefusal(anyhow::Error),
}

pub async fn import_publication(
    locks: &ProjectImport<'_>,
    package: Option<&VerifiedPackage<'_>>,
    release: ImportRelease,
) -> Result<ImportPublication> {
    let (state, deployment) = (locks.state, &locks.deployment);
    locks.check_release(&release.input)?;
    state.app_recovery.allow_store_change(&deployment.id, "import app sources and data")?;
    let incoming = match package {
        Some(package) => Incoming::from_package(state, package, deployment)?,
        None => Incoming::default(),
    };
    let switch = crate::app_data::lock_release_switch(state, &deployment.id).await;
    let protected = state.app_recovery.protects(&deployment.id);
    let hold = protected.then(|| crate::notify::TransferHold::begin(&state.data_root, &deployment.id)).transpose()?;
    let preparation = (!protected).then(|| local::Preparation::begin(&state.data_root, &deployment.id)).transpose()?;
    if protected || package.is_some() {
        crate::files::reconcile_ftps_uploads(state, deployment).await?;
        crate::modules::prepare_transfer(state, &deployment.id)?;
    }
    let holds: &[&str] = if package.is_some() { &[HOLDS_DATA, HOLDS_SOURCES] } else { &[HOLDS_SOURCES] };
    let identity = if protected { None } else { Some(local::Identity::acquire(state, &deployment.id).await) };
    let backup = capture_backup(state, deployment, "Before import", holds, identity.as_ref()).await?;
    if let Some(preparation) = preparation {
        let identity = identity.as_ref().expect("local import holds the identity lock");
        let target = package.map(|_| Target::release(&release.input, &deployment.modules)).transpose()?;
        let journal = preparation.record(state, deployment, &backup)?;
        let activation = Box::pin(async {
            if let Some(target) = &target {
                let confirmation = release.input.schema_confirmation.as_deref();
                Box::pin(replace_held_with_access(
                    state,
                    deployment,
                    incoming,
                    Some((target, confirmation)),
                    RestorePurpose::Requested,
                    Some(identity),
                ))
                .await?;
            }
            Box::pin(crate::deployments::deploy_import_in_switch(state, release, &switch, &journal)).await?;
            Ok(())
        });
        if let Some(failure) = activate_or_roll_back(state, &journal, &backup, identity, activation).await? {
            return Ok(ImportPublication::RestoredAfterRefusal(failure));
        }
    } else {
        durable::replace(
            state,
            deployment,
            incoming,
            durable::Replacement::Publication(Box::new(release)),
            hold.as_ref(),
        )
        .await?;
    }
    let published = crate::deployment_by_id(state, &deployment.id).await.context("Imported deployment is missing.")?;
    crate::modules::wake_durable_work(state, &deployment.id);
    Ok(ImportPublication::Imported { backup: backup.view(), deployment: Box::new(published) })
}

/// Returns the failure that made it put the app back as `backup` holds it.
async fn activate_or_roll_back(
    state: &AppState,
    journal: &LocalImport,
    backup: &DatabaseBackup,
    identity: &local::Identity,
    activation: impl Future<Output = Result<()>>,
) -> Result<Option<anyhow::Error>> {
    let app = journal.app();
    let failure = crate::copies::Pending::during_local_import(journal.id(), Box::pin(async {
        let Err(failure) = activation.await else { return Ok(None) };
        if let Err(restore) = journal.rollback(state, backup, identity).await {
            state.app_recovery.mark_unavailable(app);
            state.deployments.write().await.retain(|_, live| live.id != app);
            anyhow::bail!("The app data or sources could not be replaced: {failure:#}. Restoring backup {} failed: {restore:#}", backup.id);
        }
        Ok(Some(failure))
    })).await?;
    if let Err(error) = journal.retire(&state.data_root) {
        eprintln!("Could not retire the local import for {app}. {error:#}");
    }
    Ok(failure)
}

pub async fn import_folder(
    state: &AppState,
    deployment: &Deployment,
    folder: &Path,
    target: &Target,
    confirmation: Option<&str>,
) -> Result<Outcome> {
    state.app_recovery.allow_store_change(&deployment.id, "import app data")?;
    let data = folder.join("data");
    let database = data.join("database.sqlite");
    ensure!(
        database.is_file() || !crate::modules::is_on(&deployment.modules, "actions"),
        "{} holds no database.sqlite to import while actions is on.",
        data.display()
    );
    let stage = crate::temporary::TemporaryDirectory::create_with_parents(
        &state.data_root.join("transfers"),
        ".import-folder-",
    )?;
    let result = async {
        let present = |name: &str| Some(data.join(name)).filter(|path| path.is_file());
        let references = crate::modules::blob_references_in_data_dir(&data)?;
        let files = if data.join("files").is_dir() || !references.is_empty() {
            let archive = stage.0.join("files.tar");
            package::folder_files_tar_with_references(&data.join("files"), &archive, &references)?;
            Some(archive)
        } else {
            None
        };
        let database = if let Some(source) = present("database.sqlite") {
            let database = stage.0.join("database.sqlite");
            copies::vacuum_into(&source, &database)?;
            if crate::app_data::search::has_indexes(&Connection::open(&database)?)? {
                let declaration =
                    read_optional_transform_document(&folder.join("app").join(crate::app_data::search::FILE))?;
                crate::app_data::search::Search::parse(declaration.as_deref(), false)?
                    .discard_declared_indexes(&database)?;
            }
            Some(database)
        } else {
            None
        };
        let incoming =
            Incoming { database, identity: present("identity.sqlite"), files, usage: present(usage::USAGE_DATABASE) };
        package::require_volume_space(&state.data_root, incoming.size() * 2, "import this folder")?;
        let components =
            incoming.components().map(|(name, path)| (name.to_owned(), path.to_owned())).collect::<Vec<_>>();
        let limits = state.files.limits;
        let actions_on = crate::modules::is_on(&deployment.modules, "actions");
        tokio::task::spawn_blocking(move || package::check_components_for_modules(&components, &limits, actions_on))
            .await??;
        import_incoming(state, deployment, incoming, target, confirmation, &[HOLDS_DATA]).await
    }
    .await;
    drop(stage);
    let outcome = result?;
    if matches!(outcome, Outcome::Imported { .. })
        && !state.app_recovery.protects(&deployment.id)
        && let Some(modules) =
            crate::folder::decide_app_modules(&state.data_root, &deployment.id, crate::folder::ModuleSource::Installed)
                .await?
    {
        let mut deployments = state.deployments.write().await;
        deployments.set_modules(&deployment.id, modules);
    }
    Ok(outcome)
}

async fn import_incoming(
    state: &AppState,
    deployment: &Deployment,
    incoming: Incoming,
    target: &Target,
    confirmation: Option<&str>,
    holds: &[&str],
) -> Result<Outcome> {
    state.app_recovery.allow_store_change(&deployment.id, "import app data")?;
    ensure!(
        !holds.contains(&HOLDS_SOURCES) || !state.app_recovery.protects(&deployment.id),
        "Durable import of sources and data requires a single published schema and rules operation. Import data against the current publication first."
    );
    let transfer_hold = crate::notify::TransferHold::begin(&state.data_root, &deployment.id)?;
    let change = plan(state, incoming.database.as_deref(), target)?;
    if change.confirmation().is_some_and(|expected| confirmation != Some(expected.as_str())) {
        return Ok(Outcome::NeedsConfirmation(change));
    }
    let _serve = if state.app_recovery.protects(&deployment.id) {
        Some(crate::AppLock::Serving.acquire(state, &deployment.id, true).await)
    } else {
        None
    };
    let _data = database_lock(state, &deployment.id).await;
    crate::files::reconcile_ftps_uploads(state, deployment).await?;
    crate::modules::prepare_transfer(state, &deployment.id)?;
    let backup = backup_held(state, deployment, "Before import", holds).await?;
    let schema = Some((target, confirmation));
    let applied = if state.app_recovery.protects(&deployment.id) {
        durable::replace(state, deployment, incoming, durable::Replacement::Data(schema), Some(&transfer_hold)).await
    } else {
        replace_held(state, deployment, incoming, schema).await
    };
    drop(transfer_hold);
    match applied {
        Ok(change) => {
            crate::modules::wake_durable_work(state, &deployment.id);
            Ok(Outcome::Imported { backup, change })
        }
        Err(error_value) => Err(error_value.context(format!(
            "The import stopped. Backup {} holds the app as it was before.",
            backup["id"].as_str().unwrap_or_default()
        ))),
    }
}

pub async fn backup_sources(locks: &ProjectImport<'_>) -> Result<Value> {
    let (state, deployment) = (locks.state, &locks.deployment);
    let _data = database_lock(state, &deployment.id).await;
    backup_held(state, deployment, "Before import", &[HOLDS_SOURCES]).await
}

pub async fn backup_data_held(state: &AppState, deployment: &Deployment, label: &str) -> Result<Value> {
    backup_held(state, deployment, label, &[HOLDS_DATA]).await
}

async fn backup_held(state: &AppState, deployment: &Deployment, label: &str, holds: &[&str]) -> Result<Value> {
    Ok(capture_backup(state, deployment, label, holds, None).await?.view())
}

async fn capture_backup(
    state: &AppState,
    deployment: &Deployment,
    label: &str,
    holds: &[&str],
    local_identity: Option<&local::Identity>,
) -> Result<DatabaseBackup> {
    let id = Uuid::new_v4().to_string();
    let backups = layout::backups(&state.data_root, &deployment.id);
    let folder = backups.join(&id);
    tokio::fs::create_dir_all(&folder).await?;
    let written = async {
        if holds.contains(&HOLDS_DATA) {
            let data = layout::data(&state.data_root, &deployment.id);
            package::require_volume_space(&state.data_root, package::folder_size(&data)?, "back up this app")?;
            let _identity = local::identity_if_needed(state, &deployment.id, local_identity).await;
            let target = folder.clone();
            let modules = deployment.modules.clone();
            let local = local_identity.is_some();
            file_store::BlockingFiles::run(state.files.store.clone(), &deployment.id, move |blobs| {
                if local {
                    package::snapshot_local_import(&data, &target, &blobs)
                } else {
                    package::snapshot(&data, &target, &blobs, &modules)
                }
            })
            .await??;
        } else if local_identity.is_some() {
            let database = layout::database(&state.data_root, &deployment.id);
            if database.try_exists()? {
                copies::vacuum_into(&database, &folder.join("database.sqlite"))?;
            }
        }
        if holds.contains(&HOLDS_SOURCES) {
            super::assets::backup(layout::assets(&state.data_root, &deployment.id), &folder).await?;
            let saved = sources::read(&state.data_root, &deployment.id).await?;
            tokio::fs::write(folder.join(SOURCES_FILE), serde_json::to_vec(&saved.unwrap_or(Value::Null))?).await?;
            let portable = crate::app_recovery::build::portable_build(state, deployment).await?;
            let dist = portable
                .as_ref()
                .map(|tmp| tmp.0.join("dist"))
                .unwrap_or_else(|| layout::dist(&state.data_root, &deployment.id));
            let artifact = BuildArtifact::from_dist(crate::folder::read_dist(&dist)?);
            let server = crate::functions::read_artifact(&layout::server(&state.data_root, &deployment.id))?;
            let settings = Settings::read(&state.data_root, &deployment.id)?;
            let installed: Installed =
                serde_json::from_slice(&tokio::fs::read(layout::record(&state.data_root, &deployment.id)).await?)?;
            let release =
                json!({"settings":settings,"installed":installed,"serverArtifact":server,"artifact":artifact});
            tokio::fs::write(folder.join(RELEASE_FILE), serde_json::to_vec(&release)?).await?;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error_value) = written {
        let _ = tokio::fs::remove_dir_all(&folder).await;
        return Err(error_value.context("The backup before the import failed, so nothing changed"));
    }
    let size = folder_bytes(&folder)?;
    let record = DatabaseBackup {
        id: id.clone(),
        label: label.to_owned(),
        created_at: now_ms(),
        size_bytes: size,
        key: id.clone(),
        holds: holds.iter().map(|part| (*part).to_owned()).collect(),
    };
    let listed = async {
        durable::save_backup(state, &deployment.id, &folder, &record).await?;
        write_atomic(&backups.join(format!("{id}.json")), &serde_json::to_vec(&record)?).await?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = listed {
        let _ = tokio::fs::remove_dir_all(&folder).await;
        return Err(error.context("The backup could not be listed, so nothing changed"));
    }
    Ok(record)
}

fn folder_bytes(folder: &Path) -> Result<u64> {
    let mut total = 0;
    for entry in std::fs::read_dir(folder)? {
        total += entry?.metadata()?.len();
    }
    Ok(total)
}

pub(crate) struct PreparedSourceRestore {
    release: Value,
    server: Option<crate::functions::ServerArtifact>,
    functions: crate::functions::PreparedPin,
}

pub(crate) async fn prepare_source_restore(
    state: &AppState,
    id: &str,
    record: &DatabaseBackup,
    purpose: RestorePurpose,
) -> Result<Option<PreparedSourceRestore>> {
    if !record.holds.iter().any(|part| part == HOLDS_SOURCES) {
        return Ok(None);
    }
    let path = layout::backups(&state.data_root, id).join(&record.key).join(RELEASE_FILE);
    if !tokio::fs::try_exists(&path).await? {
        return Ok(None);
    }
    let release: Value = serde_json::from_slice(&tokio::fs::read(path).await?)?;
    let server: Option<crate::functions::ServerArtifact> = serde_json::from_value(release["serverArtifact"].clone())?;
    let functions = match purpose {
        RestorePurpose::Requested => crate::functions::prepare_artifact(state, server.as_ref()).await?,
        RestorePurpose::Rollback => crate::functions::prepare_artifact_for(&state.functions, server.as_ref()).await?,
    };
    Ok(Some(PreparedSourceRestore { release, server, functions }))
}

pub(crate) async fn restore_held(
    state: &AppState,
    deployment: &Deployment,
    record: &DatabaseBackup,
    publication: Option<PreparedSourceRestore>,
) -> Result<Value> {
    restore_backup_held(state, deployment, record, publication, RestorePurpose::Requested, None).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestorePurpose {
    Requested,
    Rollback,
}

async fn restore_backup_held(
    state: &AppState,
    deployment: &Deployment,
    record: &DatabaseBackup,
    publication: Option<PreparedSourceRestore>,
    purpose: RestorePurpose,
    local_identity: Option<&local::Identity>,
) -> Result<Value> {
    if state.app_recovery.protects(&deployment.id) {
        state.app_recovery.allow_store_change(&deployment.id, "restore app data")?;
        ensure!(
            !record.holds.iter().any(|part| part == HOLDS_SOURCES),
            "Durable source restore requires a matching publication operation."
        );
        durable::materialize_backup(state, &deployment.id, record).await?;
    }
    let folder = layout::backups(&state.data_root, &deployment.id).join(&record.key);
    ensure!(tokio::fs::try_exists(&folder).await?, "Backup {} has no files.", record.id);
    let holds: Vec<&str> = record.holds.iter().map(String::as_str).collect();
    let saved = if holds.contains(&HOLDS_SOURCES) {
        Some(serde_json::from_slice::<Value>(&tokio::fs::read(folder.join(SOURCES_FILE)).await?)?)
    } else {
        None
    };
    let incoming = holds.contains(&HOLDS_DATA).then(|| Incoming::from_backup_folder(&folder));
    if let Some(incoming) = &incoming {
        package::require_volume_space(&state.data_root, incoming.size() * 2, "restore this backup")?;
    }
    let restore_rules = if purpose == RestorePurpose::Requested {
        publication.as_ref().map(|backup| {
            let settings: Settings = serde_json::from_value(backup.release["settings"].clone())?;
            let record: Installed = serde_json::from_value(backup.release["installed"].clone())?;
            let mut app = settings.deployment(record, &state.public_origin);
            app.sign_in_methods.clone_from(&deployment.sign_in_methods);
            app.signup_policy.clone_from(&deployment.signup_policy);
            if crate::is_private(deployment) {
                app.manifest["visibility"] = json!("private");
                ensure!(crate::modules::is_on(&app.modules, "auth"), "This backup is from when the app had no accounts, and the app is private now, so nobody could sign in. Make the app public before you restore it.");
            }
            crate::app_accounts::policy::validate_app(&app)?;
            crate::path::check_shared_sessions(state, deployment, &app)?;
            Ok::<_, anyhow::Error>(app)
        }).transpose()?
    } else {
        None
    };
    let replaces_both = incoming.is_some() && saved.is_some();
    let contents = BackupContents { incoming, restore_rules, saved, publication, folder };
    let before = match purpose {
        RestorePurpose::Rollback => {
            contents.install(state, deployment, purpose, local_identity).await?;
            Value::Null
        }
        RestorePurpose::Requested if replaces_both => {
            let preparation = local::Preparation::begin(&state.data_root, &deployment.id)?;
            let identity = local::Identity::acquire(state, &deployment.id).await;
            let before = capture_backup(state, deployment, BEFORE_RESTORE, &holds, Some(&identity)).await?;
            let journal = preparation.record(state, deployment, &before)?;
            let activation = Box::pin(async {
                contents.install(state, deployment, purpose, Some(&identity)).await?;
                journal.sync_installed(&state.data_root)?;
                journal.confirm_installed(&state.data_root)
            });
            if let Some(failure) = activate_or_roll_back(state, &journal, &before, &identity, activation).await? {
                return Err(failure.context("The restore stopped, and the app is as it was before it"));
            }
            before.view()
        }
        RestorePurpose::Requested => {
            let before = backup_held(state, deployment, BEFORE_RESTORE, &holds).await?;
            contents.install(state, deployment, purpose, local_identity).await?;
            before
        }
    };
    Ok(json!({"id": record.id, "holds": record.holds, "before": before}))
}

const BEFORE_RESTORE: &str = "Before restore";

struct BackupContents {
    incoming: Option<Incoming>,
    restore_rules: Option<Deployment>,
    saved: Option<Value>,
    publication: Option<PreparedSourceRestore>,
    folder: PathBuf,
}

impl BackupContents {
    async fn install(
        self,
        state: &AppState,
        deployment: &Deployment,
        purpose: RestorePurpose,
        local_identity: Option<&local::Identity>,
    ) -> Result<()> {
        if let Some(incoming) = self.incoming {
            let rules = self.restore_rules.as_ref().unwrap_or(deployment);
            replace_held_with_access(state, rules, incoming, None, purpose, local_identity).await?;
        }
        let Some(saved) = self.saved.filter(|value| !value.is_null() || purpose == RestorePurpose::Rollback) else {
            return Ok(());
        };
        if let Some(publication) = self.publication {
            restore_source_release(state, deployment, publication, &saved, &self.folder, purpose).await?;
        } else if !saved.is_null() {
            sources::write(&state.data_root, &deployment.id, &saved).await?;
        }
        Ok(())
    }
}

async fn restore_source_release(
    state: &AppState,
    current: &Deployment,
    publication: PreparedSourceRestore,
    saved: &Value,
    backup: &Path,
    purpose: RestorePurpose,
) -> Result<()> {
    let PreparedSourceRestore { release, server, functions } = publication;
    let artifact: BuildArtifact = serde_json::from_value(release["artifact"].clone())?;
    let files = artifact::decode(&artifact).map_err(anyhow::Error::msg)?;
    let mut settings: Settings = serde_json::from_value(release["settings"].clone())?;
    let installed: Installed = serde_json::from_value(release["installed"].clone())?;
    ensure!(settings.id == current.id, "The backup belongs to another app.");
    let restored = if purpose == RestorePurpose::Rollback {
        current.clone()
    } else {
        let mut restored = settings.clone().deployment(installed.clone(), &state.public_origin);
        restored.signup_policy = current.signup_policy.clone();
        restored.sign_in_methods = current.sign_in_methods.clone();
        restored.contact_email = current.contact_email.clone();
        settings.signup_policy = current.signup_policy.clone();
        settings.sign_in_methods = current.sign_in_methods.clone();
        settings.contact_email = current.contact_email.clone();
        if crate::is_private(current) {
            restored.manifest["visibility"] = json!("private");
            "private".clone_into(&mut settings.visibility);
            if let Some(snapshot) = settings.released.as_mut() {
                "private".clone_into(&mut snapshot.visibility);
            }
        }
        if let Some(snapshot) = settings.released.as_mut() {
            snapshot.signup_policy = current.signup_policy.clone();
            snapshot.sign_in_methods = current.sign_in_methods.clone();
            snapshot.contact_email = current.contact_email.clone();
        }
        restored
    };
    crate::app_accounts::policy::validate_app(&restored)?;
    let snapshot = match purpose {
        RestorePurpose::Rollback => installed.released.as_ref().or(settings.released.as_ref()),
        RestorePurpose::Requested => settings.released.as_ref(),
    };
    if let Some(snapshot) = snapshot {
        ensure!(
            (snapshot.artifact_digest.is_none() && purpose == RestorePurpose::Rollback)
                || snapshot.artifact_digest.as_deref() == Some(crate::folder::version_of(&files).as_str()),
            "The backup static artifact does not match its snapshot."
        );
        ensure!(
            snapshot.server
                == crate::functions::validate_artifact(server.as_ref().map(|a| &a.manifest), server.as_ref())?,
            "The backup server artifact does not match its snapshot."
        );
    }
    let version = format!("restore-{}", Uuid::new_v4().simple());
    let sources = sources::decode(
        &serde_json::from_value(saved.get("files").cloned().unwrap_or(json!({})))?,
        &serde_json::from_value(saved.get("encodings").cloned().unwrap_or(json!({})))?,
    )
    .map_err(anyhow::Error::msg)?;
    let directories = saved["directories"].as_array().into_iter().flatten().filter_map(Value::as_str);
    let recorded = Recorded::read(&state.data_root, &current.id).await?;
    let staged = sources::stage_release(&state.data_root, &current.id, &sources, directories).await?;
    let result = async {
        let assets = crate::deployments::staged_assets(state, &current.id, &version);
        super::assets::restore(backup, assets).await?;
        stage_local_artifact(state, &current.id, &version, &files).await?;
        crate::functions::stage(&staged_server(state, &current.id, &version), server.as_ref()).await?;
        if purpose == RestorePurpose::Rollback {
            settings.write(&state.data_root).await?;
            write_atomic(&layout::record(&state.data_root, &current.id), &serde_json::to_vec_pretty(&installed)?)
                .await?;
        } else {
            let snapshot = settings.released.clone().context("The backup has no published snapshot.")?;
            persist_settings_and_record(&state.data_root, &restored, settings, snapshot).await?;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = result {
        recorded.put_back().await;
        staged.discard().await;
        remove_staged_dist(state, &current.id, &version).await;
        return Err(error);
    }
    let installed = match staged.swap().await {
        Ok(installed) => installed,
        Err(error) => {
            recorded.put_back().await;
            remove_staged_dist(state, &current.id, &version).await;
            return Err(error);
        }
    };
    let database = layout::database(&state.data_root, &current.id);
    let activate = async {
        if purpose == RestorePurpose::Requested {
            crate::app_data::search::restore_projection(&database, &restored)?;
        }
        switch_dist(state, &current.id, &version).await?;
        Ok::<_, anyhow::Error>(())
    };
    if let Err(error) = activate.await {
        recorded.put_back().await;
        installed.put_back().await;
        remove_staged_dist(state, &current.id, &version).await;
        if purpose == RestorePurpose::Requested {
            crate::app_data::search::restore_projection(&database, current).with_context(|| {
                format!("Could not restore the previous search indexes after source recovery failed: {error:#}")
            })?;
        }
        return Err(error);
    }
    crate::deployments::register_deployment(state, &restored).await;
    state.functions.retain_prepared(&restored.id, functions);
    http::routes_published(&restored);
    installed.finish().await;
    remove_stale_dist(state, &current.id).await;
    Ok(())
}

async fn replace_held(
    state: &AppState,
    deployment: &Deployment,
    incoming: Incoming,
    schema: Option<(&Target, Option<&str>)>,
) -> Result<Change> {
    replace_held_with_access(state, deployment, incoming, schema, RestorePurpose::Requested, None).await
}

async fn replace_held_with_access(
    state: &AppState,
    deployment: &Deployment,
    incoming: Incoming,
    schema: Option<(&Target, Option<&str>)>,
    purpose: RestorePurpose,
    local_identity: Option<&local::Identity>,
) -> Result<Change> {
    if state.app_recovery.protects(&deployment.id) {
        let hold = crate::notify::TransferHold::begin(&state.data_root, &deployment.id)?;
        return durable::replace(state, deployment, incoming, durable::Replacement::Data(schema), Some(&hold)).await;
    }
    let _generation = state.copies.generations.read().await;
    let stage = state.data_root.join("transfers").join(format!(".import-{}", Uuid::new_v4()));
    tokio::fs::create_dir_all(&stage).await?;
    let result = async {
        let live = layout::data(&state.data_root, &deployment.id);
        let requested = purpose == RestorePurpose::Requested;
        let (database, change) = stage_database(
            &incoming,
            requested.then(|| layout::files(&state.data_root, &deployment.id)),
            stage.join("database.sqlite"),
            schema,
            requested.then_some(deployment),
        )?;
        if requested && let Some(database) = &database {
            crate::notify::validate_imported_intents(database, &deployment.id)?;
        }
        let identity = copy_component(incoming.identity.as_deref(), stage.join("identity.sqlite"))?;
        if let Some(staged) = &identity {
            AuthService::open(staged).map_err(|error| anyhow::anyhow!(error.to_string()))?;
        }
        let usage = copy_component(incoming.usage.as_deref(), stage.join(usage::USAGE_DATABASE))?;
        anyhow::ensure!(
            tokio::task::spawn_blocking(usage::flush_status).await?,
            "Could not drain Usage before replacing it."
        );
        let _identity = local::identity_if_needed(state, &deployment.id, local_identity).await;
        if let Some(staged) = &identity {
            let path = live.join("identity.sqlite");
            crate::app_db::forget(&path);
            if requested {
                crate::passkeys::validate_store(staged, &deployment.sign_in_methods)?;
                carry_access(staged, &path)?;
            }
        }
        let pending = crate::copies::Pending::begin(
            &state.data_root,
            &deployment.id,
            "replacing the imported file index, blobs and SQLite stores",
        )?;
        let staged_files = stage.join("files");
        if let Some(archive) = &incoming.files {
            FileImport {
                identity: identity.as_deref().unwrap_or(&live.join("identity.sqlite")),
                database: database.as_deref().unwrap_or(&live.join("database.sqlite")),
                scratch: &stage,
                destination: staged_files.clone(),
            }
            .stage(state, &deployment.id, archive, state.files.store.clone(), purpose)
            .await?;
        }
        if let Some(database) = database {
            if requested {
                crate::modules::resume_imported_work(&database, &deployment.id)?;
            }
            replace_database_file(&database, &live.join("database.sqlite"))?;
        }
        if let Some(staged) = identity {
            replace_database_file(&staged, &live.join("identity.sqlite"))?;
        }
        let live_usage = live.join(usage::USAGE_DATABASE);
        tokio::task::spawn_blocking(move || usage::replace(&live_usage, usage.as_deref())).await??;
        if incoming.files.is_some() {
            let files = layout::files(&state.data_root, &deployment.id);
            tokio::fs::create_dir_all(&files).await?;
            tokio::fs::rename(staged_files.join("index.json"), files.join("index.json")).await?;
            crate::files::invalidate_file_index(&files);
            forget_unlisted(state, deployment).await?;
        }
        pending.finish()?;
        Ok::<_, anyhow::Error>(change)
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&stage).await;
    result
}

fn carry_access(incoming: &Path, live: &Path) -> Result<()> {
    let connection = Connection::open(incoming)?;
    connection.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA secure_delete=ON;")?;
    for table in crate::app_accounts::SESSION_AND_LINK_TABLES {
        connection.execute(&format!("DELETE FROM \"{table}\""), [])?;
    }
    crate::invitations::forget_tokens(&connection)?;
    connection.execute_batch("DROP TABLE IF EXISTS main.api_keys")?;
    crate::http::keys_table(&connection)?;
    if !live.exists() {
        return Ok(());
    }
    let live_fence = crate::app_recovery::open_read_only(live)?;
    let live_has_keys = crate::table_exists(&live_fence, "api_keys")?;
    connection.execute("ATTACH DATABASE ?1 AS live", [live.to_string_lossy().as_ref()])?;
    let mismatch: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.app_users incoming JOIN live.app_users current USING (id)
                       WHERE incoming.email IS NOT current.email COLLATE NOCASE)",
        [],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        !mismatch,
        "An account ID belongs to a different email in this app. Check the source of the import."
    );
    crate::ensure_table_columns(&connection, "app_users", &[("owner_verified_at", "INTEGER")])?;
    let owner_proof = if crate::table_has_column(&live_fence, "app_users", "owner_verified_at")? {
        "current.owner_verified_at"
    } else {
        "NULL"
    };
    connection.execute(
        &format!(
            "UPDATE main.app_users AS incoming SET
           password_hash=current.password_hash, verified_at=current.verified_at, owner_verified_at={owner_proof},
           state=CASE WHEN incoming.state='suspended' THEN 'suspended' ELSE current.state END
         FROM live.app_users AS current WHERE current.id=incoming.id"
        ),
        [],
    )?;
    connection.execute("DELETE FROM main.passkeys WHERE user_id IN (SELECT id FROM live.app_users)", [])?;
    if crate::table_exists(&live_fence, "passkeys")? {
        connection.execute_batch(
            "UPDATE main.app_users AS incoming SET handle=current.handle,display_name=current.display_name
             FROM live.app_users AS current WHERE current.id=incoming.id AND current.email IS NULL;
             INSERT INTO main.passkeys(id,user_id,rp,credential,created,used,revoked)
             SELECT id,user_id,rp,credential,created,used,revoked FROM live.passkeys
             WHERE user_id IN (SELECT id FROM main.app_users);",
        )?;
    }
    crate::passkeys::carry_restrictions(&connection, &live_fence)?;
    let skip_live_keys = if crate::table_exists(&live_fence, "passkeys")? {
        " AND user_id NOT IN (SELECT user_id FROM live.passkeys)"
    } else {
        ""
    };
    connection.execute(
        &format!(
            "INSERT INTO main.app_sessions (token_hash, user_id, expires_at, entered_by)
         SELECT token_hash, user_id, expires_at, entered_by FROM live.app_sessions
         WHERE user_id IN (SELECT id FROM main.app_users WHERE state = 'active' AND email IS NOT NULL)
           AND user_id NOT IN (SELECT user_id FROM main.passkeys){skip_live_keys}"
        ),
        [],
    )?;
    if live_has_keys {
        let live_keys =
            crate::query_rows(&connection, "SELECT name FROM pragma_table_info('api_keys', 'live')", [], |row| {
                row.get::<_, String>(0)
            })?;
        let shared = crate::http::API_KEY_COLUMNS
            .iter()
            .filter(|name| live_keys.iter().any(|live| live.eq_ignore_ascii_case(name)))
            .map(|name| format!("\"{name}\""))
            .collect::<Vec<_>>()
            .join(", ");
        connection.execute(&format!("INSERT INTO main.api_keys ({shared}) SELECT {shared} FROM live.api_keys"), [])?;
    }
    connection.execute("DETACH DATABASE live", [])?;
    live_fence.verify_read()?;
    Ok(())
}

async fn forget_unlisted(state: &AppState, deployment: &Deployment) -> Result<()> {
    let listed: std::collections::HashSet<String> = file_store::indexed_files(&state.data_root, &deployment.id)
        .await?
        .unwrap_or_default()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    // The S3 endpoint resolver can exhaust the worker stack inside a nested import.
    let store = state.files.store.clone();
    let app = deployment.id.clone();
    let objects = tokio::spawn(async move { store.list(&app).await }).await??;
    for id in objects {
        if !listed.contains(&id) {
            state.files.store.delete(&deployment.id, &id).await?;
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn importing_an_older_folder_keeps_owner_verification_without_claiming_email_proof() -> Result<()> {
        let root = temp_root("import-owner-verification");
        std::fs::create_dir_all(&root)?;
        let live = root.join("live.sqlite");
        let incoming = root.join("incoming.sqlite");
        for path in [&live, &incoming] {
            crate::auth::AuthService::open_in(
                path,
                &crate::auth::deployment_scope("shop"),
                crate::auth::Verification::Required,
            )?;
            Connection::open(path)?.execute_batch(
                "INSERT INTO app_users (id,email,password_hash,state,created_at)
                 VALUES ('u','ana@example.test','unset','pending',0);",
            )?;
        }
        Connection::open(&incoming)?.execute_batch("ALTER TABLE app_users DROP COLUMN owner_verified_at")?;
        Connection::open(&live)?.execute_batch("UPDATE app_users SET owner_verified_at=456, state='active'")?;
        carry_access(&incoming, &live)?;
        let proof: (String, i64, Option<i64>) = Connection::open(&incoming)?.query_row(
            "SELECT state,owner_verified_at,verified_at FROM app_users",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(proof, ("active".into(), 456, None));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    fn temp_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("konae-{label}-{}", Uuid::new_v4()))
    }

    fn stub_deployment(id: &str, name: &str, slug: &str, host: &str) -> Deployment {
        serde_json::from_value(json!({"id":id,"projectId":id,"projectName":name,"slug":slug,"url":format!("http://{host}"),"createdAt":1,"releasedAt":1,"manifest":{},"hostname":host,"actions":"{}","artifactVersion":"v1","signupPolicy":{"mode":"open","allowlist":[]},"signInMethods":["password"]})).unwrap()
    }

    fn empty_target() -> Target {
        Target {
            sql: String::new(),
            program: serde_json::from_str(r#"{"version":1,"actions":{}}"#).unwrap(),
            schema_transforms: None,
            search: Default::default(),
        }
    }

    fn register_deployment(state: &mut AppState, deployment: &Deployment) {
        state.deployments = Arc::new(tokio::sync::RwLock::new(crate::deployments::LiveDeployments::from([(
            deployment.hostname.clone(),
            deployment.clone(),
        )])));
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "requires KONAE_TEST_FUNCTION_WORKER"]
    async fn unavailable_ocr_refuses_staged_import_and_allows_rollback() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-import-ocr-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let mut state = AppState::for_test(&root);
        let mut payload = crate::functions::tests::release("ocr_import", "export const handle = () => new Response();");
        let function = &mut payload["serverArtifact"]["manifest"]["functions"]["orders"];
        function["access"] = json!("authenticated");
        function["methods"] = json!(["POST"]);
        function["operations"] = json!(["ocr.scan"]);
        payload["project"]["files"]["functions.json"] = json!(payload["serverArtifact"]["manifest"].to_string());
        payload["project"]["files"]["schema.sql"] = json!("CREATE TABLE IF NOT EXISTS rows(value TEXT NOT NULL);");
        payload["initialModules"] = json!({
            "functions":{"on":true}, "auth":{"on":true}, "files":{"on":true},
            "ocr":{"on":true}, "actions":{"on":true}
        });
        state.functions = Arc::new(crate::functions::runtime::Runtime::configured(
            std::env::var_os("KONAE_TEST_FUNCTION_WORKER").context("KONAE_TEST_FUNCTION_WORKER")?.into(),
            konae_functions_executor::MemoryPolicy::DevelopmentPolling,
            std::time::Duration::from_secs(10),
            std::time::Duration::from_secs(1),
        ));
        let deployed = crate::functions::tests::publish(&state, &payload).await;
        let db_path = layout::database(&root, &deployed.id);
        Connection::open(&db_path)?.execute("INSERT INTO rows VALUES ('before')", [])?;
        let backup =
            capture_backup(&state, &deployed, "Before failed import", &[HOLDS_DATA, HOLDS_SOURCES], None).await?;
        let record_path = layout::record(&root, &deployed.id);
        let original_record = std::fs::read(&record_path)?;

        state.ocr = Arc::new(konae_processing::sidecar::UnixOcr::new(root.join("offline.sock"), "eng".into()));
        payload.as_object_mut().unwrap().remove("initialModules");
        payload["artifact"]["files"]["index.html"] = json!("<p>replacement</p>");
        let error =
            crate::deployments::stage_import_release(&root, &deployed, &state, serde_json::from_value(payload)?)
                .await
                .err()
                .context("staging must refuse the unavailable OCR adapter")?;
        assert!(error.to_string().contains("ocr.scan/1"), "{error:#}");
        assert_eq!(std::fs::read(&record_path)?, original_record);
        assert!(prepare_source_restore(&state, &deployed.id, &backup, RestorePurpose::Requested).await.is_err());

        Connection::open(&db_path)?.execute("UPDATE rows SET value='imported'", [])?;
        ProjectImport::lock(&state, &deployed).await?.restore_before_import(&backup.id).await?;
        let row: String = Connection::open(&db_path)?.query_row("SELECT value FROM rows", [], |row| row.get(0))?;
        assert_eq!(row, "before");
        assert_eq!(std::fs::read(&record_path)?, original_record);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn a_restore_whose_sources_fail_leaves_the_data_as_it_was() -> Result<()> {
        let root = temp_root("restore-both");
        std::fs::create_dir_all(&root)?;
        let state = AppState::for_test(&root);
        let schema = "CREATE TABLE IF NOT EXISTS rows(value TEXT NOT NULL);";
        let publish = async |page: &str| {
            let mut body = crate::tests::release_body("restore_both", schema, json!({}), page, None);
            body["initialModules"] = json!({"actions":{"on":true},"auth":{"on":true}});
            if page != "<p>saved</p>" {
                body.as_object_mut().unwrap().remove("initialModules");
            }
            let response = crate::deployments::deploy(&state, body.to_string().as_bytes()).await;
            assert_eq!(response.status(), axum::http::StatusCode::OK, "{:?}", response.into_body());
        };
        publish("<p>saved</p>").await;
        let id = state.deployments.read().await.values().next().unwrap().id.clone();
        let deployed = crate::deployment_by_id(&state, &id).await.unwrap();
        let database = layout::database(&root, &id);
        let value =
            || Connection::open(&database)?.query_row("SELECT value FROM rows", [], |row| row.get::<_, String>(0));
        let page = || std::fs::read_to_string(layout::dist(&root, &id).join("index.html"));
        Connection::open(&database)?.execute("INSERT INTO rows VALUES ('saved')", [])?;
        let backup = capture_backup(&state, &deployed, "Saved", &[HOLDS_DATA, HOLDS_SOURCES], None).await?;
        Connection::open(&database)?.execute("UPDATE rows SET value='live'", [])?;
        publish("<p>live</p>").await;
        let live_page = page()?;

        let release = layout::backups(&root, &id).join(&backup.key).join(RELEASE_FILE);
        let good = std::fs::read(&release)?;
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let damaged =
            std::str::from_utf8(&good)?.replace(&STANDARD.encode("<p>saved</p>"), &STANDARD.encode("<p>sAved</p>"));
        assert!(damaged.as_bytes() != good);
        std::fs::write(&release, damaged)?;
        let failure = crate::app_data::restore_backup(&state, &id, &backup.id).await.unwrap_err();
        assert!(format!("{failure:#}").contains("does not match its snapshot"), "{failure:#}");
        assert_eq!(value()?, "live");
        assert_eq!(page()?, live_page);
        assert!(!local::in_progress(&root, &id));
        crate::copies::operation::check(&root)?;

        std::fs::write(&release, good)?;
        let request = json!({"operation":"restore-backup","backupId":backup.id}).to_string();
        let refused = crate::admin_database_with(&state, &id, request.as_bytes(), || {
            assert_eq!(page()?, live_page);
            anyhow::bail!("The source revision could not move.")
        })
        .await;
        assert_eq!(refused.status(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(value()?, "live");
        assert_eq!(page()?, live_page);
        crate::app_data::restore_backup(&state, &id, &backup.id).await?;
        assert_eq!(value()?, "saved");
        assert!(page()?.contains("saved"));
        assert!(!local::in_progress(&root, &id));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn project_import_uses_the_deployment_under_the_publication_lock() {
        let root = temp_root("project-import");
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::for_test(&root);
        let observed = stub_deployment("notes", "Notes", "notes", "notes.localhost");
        let current = Deployment { artifact_version: "v2".into(), ..observed.clone() };
        state.deployments.write().await.insert(current.hostname.clone(), current);
        let locked = ProjectImport::lock(&state, &observed).await.unwrap();
        assert_eq!(locked.deployment.artifact_version, "v2");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn database_only_import_cannot_forget_retained_deliveries() -> Result<()> {
        let root = crate::tests::TempRoot::new("konae-import-retained");
        let deployment = stub_deployment("archive", "Archive", "archive", "archive.localhost");
        let files = layout::files(&root, &deployment.id);
        std::fs::create_dir_all(&files)?;
        let state = AppState::for_test(&root);
        let id = Uuid::new_v4().to_string();
        let index = json!([{"id":id,"name":"input.csv","size":4,"retained":true,"intakePlan":"a".repeat(64)}]);
        std::fs::write(files.join("index.json"), index.to_string())?;
        let live = layout::database(&root, &deployment.id);
        let old = root.join("old.sqlite");
        initialize_database(&live)?;
        copies::vacuum_into(&live, &old)?;
        let db = Connection::open(&live)?;
        db.execute_batch(include_str!("../file_intake/schema.sql"))?;
        db.execute("INSERT INTO __konae_intake_versions VALUES(?1,'files:nas',1,'input.csv','hash',4,0)", [&id])?;
        drop(db);
        let incoming = Incoming { database: Some(old), ..Default::default() };
        let error = replace_held(&state, &deployment, incoming, None).await.unwrap_err();
        assert!(error.to_string().contains("retained deliveries"), "{error:#}");
        let count: usize =
            Connection::open(&live)?.query_row("SELECT count(*) FROM __konae_intake_versions", [], |row| row.get(0))?;
        assert_eq!(count, 1);
        let matched = root.join("matched.sqlite");
        copies::vacuum_into(&live, &matched)?;
        replace_held(&state, &deployment, Incoming { database: Some(matched), ..Default::default() }, None).await?;
        Ok(())
    }

    #[tokio::test]
    async fn importing_a_database_keeps_its_transformation_journal_and_rows() {
        let root = temp_root("import-transform");
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::for_test(&root);
        let incoming = root.join("incoming.sqlite");
        initialize_database(&incoming).unwrap();
        let schema = "CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL);";
        let document = serde_json::json!({
            "version": 1,
            "transitions": [{
                "id": "baseline",
                "predecessor": null,
                "before": format!("sha256:{}", "0".repeat(64)),
                "after": crate::schema_transform::fingerprint_schema(schema).unwrap(),
                "maxRows": 10,
                "statements": ["CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL)"] }] })
        .to_string();
        let definition = crate::schema_transform::parse(&document).unwrap();
        let db = Connection::open(&incoming).unwrap();
        let tx = db.unchecked_transaction().unwrap();
        crate::schema_transform::initialize_fresh_baseline(&tx, &definition, schema).unwrap();
        tx.commit().unwrap();
        db.execute("INSERT INTO notes(body) VALUES('kept')", []).unwrap();
        drop(db);
        let target = Target {
            sql: schema.into(),
            program: serde_json::from_str(r#"{"version":1,"actions":{}}"#).unwrap(),
            schema_transforms: Some(document),
            search: Default::default(),
        };
        let deployment = stub_deployment("notes_app", "Notes", "notes", "notes.localhost");
        let files = layout::data(&root, &deployment.id);
        std::fs::create_dir_all(&files).unwrap();
        let incoming_files = Incoming { database: Some(incoming), identity: None, files: None, usage: None };
        replace_held(&state, &deployment, incoming_files, Some((&target, None))).await.unwrap();
        let live = Connection::open(layout::database(&root, &deployment.id)).unwrap();
        let body: String = live.query_row("SELECT body FROM notes", [], |row| row.get(0)).unwrap();
        assert_eq!(body, "kept");
        let history = crate::schema_transform::load_history(&live).unwrap();
        assert_eq!(history.entries.len(), 1);
        assert_eq!(history.entries[0].id, "baseline");
        assert!(history.entries[0].baseline_skipped);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn importing_folder_files_turns_on_the_files_module_and_returns_that_state() {
        let root = temp_root("import-files-module");
        std::fs::create_dir_all(&root).unwrap();
        let mut state = AppState::for_test(&root);
        let id = "import_files";
        let mut deployment = stub_deployment(id, "Import files", "import-files", "import-files.localhost");
        deployment.modules = crate::modules::defaults();
        deployment.modules.get_mut("files").unwrap()["on"] = serde_json::json!(false);
        register_deployment(&mut state, &deployment);
        crate::Settings::of(&deployment).write(&root).await.unwrap();
        let live = layout::database(&root, id);
        std::fs::create_dir_all(live.parent().unwrap()).unwrap();
        initialize_database(&live).unwrap();

        let folder = root.join("incoming");
        let data = folder.join("data");
        let files = data.join("files");
        std::fs::create_dir_all(&files).unwrap();
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../test-fixtures/module-files-0.9.0");
        std::fs::copy(fixture.join("files-index.json"), files.join("index.json")).unwrap();
        std::fs::copy(
            fixture.join("files-018f2b2c-4a10-7a01-8000-000000000001.blob"),
            files.join("018f2b2c-4a10-7a01-8000-000000000001.blob"),
        )
        .unwrap();
        let incoming_db = data.join("database.sqlite");
        std::fs::create_dir_all(&data).unwrap();
        initialize_database(&incoming_db).unwrap();
        Connection::open(&incoming_db)
            .unwrap()
            .execute_batch("CREATE TABLE obsolete(text TEXT); INSERT INTO obsolete VALUES('before confirmation');")
            .unwrap();
        let target = empty_target();
        let settings_path = layout::settings(&root, id);
        let mut settings: Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
        settings["modules"].as_object_mut().unwrap().remove("auth");
        let before = serde_json::to_vec(&settings).unwrap();
        std::fs::write(&settings_path, &before).unwrap();
        let Outcome::NeedsConfirmation(change) =
            import_folder(&state, &deployment, &folder, &target, None).await.unwrap()
        else {
            panic!("expected confirmation before dropping the incoming table");
        };
        assert_eq!(std::fs::read(settings_path).unwrap(), before);
        assert!(!layout::backups(&root, id).exists());
        let confirmation = change.confirmation().unwrap();
        import_folder(&state, &deployment, &folder, &target, Some(&confirmation)).await.unwrap();
        let current = state.deployments.read().await.values().next().unwrap().clone();
        assert_eq!(current.modules["files"]["on"], true);
        assert!(!layout::identity(&root, id).exists(), "ownerless files need no identity store");
        assert_eq!(crate::Settings::read(&root, id).unwrap().modules["files"]["on"], true);
        assert!(layout::files(&root, id).join("018f2b2c-4a10-7a01-8000-000000000001.blob").exists());
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn importing_data_without_a_database_keeps_the_live_database_when_actions_are_off() {
        let root = temp_root("import-no-database");
        std::fs::create_dir_all(&root).unwrap();
        let mut state = AppState::for_test(&root);
        let id = "import_no_database";
        let mut deployment = stub_deployment(id, "No database", "no-database", "no-database.localhost");
        deployment.modules = crate::modules::defaults();
        deployment.modules.get_mut("actions").unwrap()["on"] = serde_json::json!(false);
        register_deployment(&mut state, &deployment);
        crate::Settings::of(&deployment).write(&root).await.unwrap();
        let live = layout::database(&root, id);
        std::fs::create_dir_all(live.parent().unwrap()).unwrap();
        let db = Connection::open(&live).unwrap();
        db.execute_batch("CREATE TABLE notes(body TEXT); INSERT INTO notes VALUES('keep');").unwrap();
        drop(db);
        let folder = root.join("incoming");
        std::fs::create_dir_all(folder.join("data")).unwrap();
        import_folder(&state, &deployment, &folder, &empty_target(), None).await.unwrap();
        let db = Connection::open(&live).unwrap();
        let body: String = db.query_row("SELECT body FROM notes", [], |row| row.get(0)).unwrap();
        assert_eq!(body, "keep");
        drop(db);
        let backup = backup_held(&state, &deployment, "Before import", &[HOLDS_DATA]).await.unwrap();
        let id = backup["id"].as_str().unwrap().to_owned();
        let record = DatabaseBackup {
            id: id.clone(),
            label: "Before import".into(),
            created_at: now_ms(),
            size_bytes: 0,
            key: id,
            holds: vec![HOLDS_DATA.into()],
        };
        restore_held(&state, &deployment, &record, None).await.unwrap();
        let db = Connection::open(&live).unwrap();
        let body: String = db.query_row("SELECT body FROM notes", [], |row| row.get(0)).unwrap();
        assert_eq!(body, "keep");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[test]
    fn the_live_schema_runs_twice_and_creates_the_same_tables() {
        let root = temp_root("import-schema");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("live.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL, done INTEGER DEFAULT 0);
             CREATE TABLE IF NOT EXISTS tags(name TEXT);
             CREATE INDEX notes_body ON notes(body);
             create unique index tags_name on tags(name);
             CREATE TABLE __konae_schema_state(format_version INTEGER NOT NULL);
             CREATE TABLE __konae_schema_history(id TEXT);
             CREATE TABLE __konae_calls(id TEXT PRIMARY KEY);
             CREATE INDEX __konae_calls_due ON __konae_calls(id);",
        )
        .unwrap();
        let schema = live_schema(&path).unwrap();
        assert!(schema.starts_with("CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY"), "{schema}");
        assert!(schema.contains("CREATE UNIQUE INDEX IF NOT EXISTS tags_name on tags(name);"), "{schema}");
        assert!(
            !schema.contains("__konae_schema_"),
            "internal journal tables belong in the database file, not schema.sql: {schema}"
        );
        assert!(
            !schema.contains("__konae_calls"),
            "indexes owned by reserved module tables stay out of the app schema: {schema}"
        );
        let copy = Connection::open_in_memory().unwrap();
        copy.execute_batch(&schema).unwrap();
        copy.execute_batch(&schema).unwrap();
        let tables: i64 = copy.query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| row.get(0)).unwrap();
        assert_eq!(tables, 4);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn session_reads_wait_for_identity_replacement_and_recheck_the_live_store() {
        let root = std::env::temp_dir().join(format!("konae-import-session-{}", Uuid::new_v4()));
        let (state, mut headers) = crate::tests::login_test_state(&root, "private").await;
        let deployment = state.deployments.read().await.values().next().unwrap().clone();
        let auth = crate::open_auth(&state, &deployment).unwrap();
        let session = auth.signup("old@example.test", "a test password").unwrap();
        headers.insert(axum::http::header::AUTHORIZATION, format!("Bearer {}", session.token).parse().unwrap());

        let lookup = || crate::authenticate_deployment(&state, &deployment, &headers);
        assert!(lookup().await.unwrap().is_some());

        let held = crate::AppLock::Identity.acquire(&state, &deployment.id, true).await;
        let mut lookup_in_flight = std::pin::pin!(lookup());
        assert!(tokio::time::timeout(std::time::Duration::from_millis(20), &mut lookup_in_flight).await.is_err());
        drop(held);
        assert!(lookup_in_flight.await.unwrap().is_some());

        let incoming = root.join("incoming.sqlite");
        AuthService::open(&incoming).unwrap().signup("new@example.test", "another test password").unwrap();
        let _data = database_lock(&state, &deployment.id).await;
        replace_held(
            &state,
            &deployment,
            Incoming { database: None, identity: Some(incoming), files: None, usage: None },
            None,
        )
        .await
        .unwrap();
        assert!(lookup().await.unwrap().is_none(), "the old account was removed by the import");
        crate::app_db::forget(&layout::identity(&root, &deployment.id));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn passkey_restrictions_survive_restore_before_the_identity_upgrade() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-legacy-{}", Uuid::new_v4()));
        let live = crate::layout::identity(&root, "app-1");
        std::fs::create_dir_all(live.parent().unwrap())?;
        let db = Connection::open(&live)?;
        db.execute_batch(
            "CREATE TABLE app_users(id TEXT PRIMARY KEY, email TEXT NOT NULL UNIQUE,
                password_hash TEXT NOT NULL, created_at INTEGER NOT NULL,
                state TEXT NOT NULL DEFAULT 'active', verified_at INTEGER);
             CREATE TABLE app_sessions(token_hash TEXT PRIMARY KEY, user_id TEXT NOT NULL,
                expires_at INTEGER NOT NULL, entered_by TEXT);",
        )?;
        let entries = [
            crate::recovery::Entry::new("passkey", Some("app-1"), "lost", "revoked"),
            crate::recovery::Entry::new("app-user", Some("app-1"), "blocked", "suspended"),
        ];
        let installation = crate::installation::Installation::for_test();
        assert!(!crate::passkeys::app_suspended(&db, "blocked")?);
        assert_eq!(crate::recovery::reconcile(&root, &installation, &entries)?, 2);
        assert_eq!(crate::recovery::reconcile(&root, &installation, &entries)?, 0);
        assert!(!crate::table_exists(&db, "passkeys")?);
        assert!(crate::passkeys::app_suspended(&db, "blocked")?);
        assert!(crate::passkeys::revoked(&db, "lost")?);
        assert!(!crate::passkeys::revoked(&db, "other")?);
        drop(db);

        for migrate in [false, true] {
            if migrate {
                AuthService::open(&live)?;
                assert!(crate::passkeys::revoked(&Connection::open(&live)?, "lost")?);
            }
            let incoming = root.join(format!("incoming-{migrate}.sqlite"));
            AuthService::open(&incoming)?;
            Connection::open(&incoming)?.execute_batch(
                "INSERT INTO app_users(id,display_name,handle,password_hash,created_at)
                 VALUES('blocked','Dani','one','unset',1),('other','Dani','two','unset',1);
                 INSERT INTO passkeys(id,user_id,rp,credential,created)
                 VALUES('lost','other','app.test','{}',1),('kept','other','app.test','{}',1);",
            )?;
            carry_access(&incoming, &live)?;
            let db = Connection::open(&incoming)?;
            assert!(crate::auth::is_suspended(&db, "blocked")?);
            assert!(!crate::auth::is_suspended(&db, "other")?);
            assert!(
                db.query_row("SELECT revoked IS NOT NULL FROM passkeys WHERE id='lost'", [], |r| r.get::<_, bool>(0))?
            );
            assert!(!crate::passkeys::revoked(&db, "kept")?);
        }
        let email = root.join("email.sqlite");
        AuthService::open(&email)?;
        Connection::open(&email)?.execute_batch(
            "INSERT INTO app_users(id,email,password_hash,created_at)
             VALUES('blocked','existing@example.test','x',1);",
        )?;
        carry_access(&email, &live)?;
        assert!(!crate::passkeys::app_suspended(&Connection::open(&email)?, "blocked")?);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn passkey_restore_and_import_keep_later_revocations_and_suspensions() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-import-{}", Uuid::new_v4()));
        let live = crate::layout::folder(&root, "app-1").join("data/identity.sqlite");
        std::fs::create_dir_all(live.parent().unwrap())?;
        AuthService::open(&live)?;
        let incoming = root.join("incoming.sqlite");
        let restored = root.join("restored.sqlite");
        {
            let db = Connection::open(&live)?;
            db.execute_batch(
                "INSERT INTO app_users(id,display_name,handle,password_hash,created_at)
                 VALUES('a','Dani','one','unset',1),('b','Dani','two','unset',1);
                 INSERT INTO passkeys(id,user_id,rp,credential,created)
                 VALUES('lost','a','app.test','{}',1),('kept','a','app.test','{}',1);
                 INSERT INTO app_sessions(token_hash,user_id,expires_at)
                 VALUES('one','a',4102444800),('two','b',4102444800);
                 INSERT INTO passkey_challenges VALUES('h','https://app.test','register','{}','a',NULL,4102444800);",
            )?;
            db.execute("VACUUM INTO ?1", [incoming.to_string_lossy().as_ref()])?;
            db.execute("VACUUM INTO ?1", [restored.to_string_lossy().as_ref()])?;
        }
        let entries = [
            crate::recovery::Entry::new("passkey", Some("app-1"), "lost", "revoked"),
            crate::recovery::Entry::new("app-user", Some("app-1"), "b", "suspended"),
        ];
        let installation = crate::installation::Installation::for_test();
        assert!(crate::recovery::reconcile(&root, &installation, &entries)? >= 2);
        assert_eq!(crate::recovery::reconcile(&root, &installation, &entries)?, 0);
        let empty = root.join("before-enrollment.sqlite");
        AuthService::open(&empty)?;
        carry_access(&empty, &live)?;
        let db = Connection::open(&empty)?;
        assert_eq!(db.query_row("SELECT COUNT(*) FROM app_users", [], |row| row.get::<_, i64>(0))?, 0);
        assert!(crate::passkeys::revoked(&db, "lost")?);
        drop(db);
        carry_access(&incoming, &empty)?;
        let earlier = root.join("earlier");
        let missing = crate::layout::identity(&earlier, "app-1");
        std::fs::create_dir_all(missing.parent().unwrap())?;
        AuthService::open(&missing)?;
        assert_eq!(crate::recovery::reconcile(&earlier, &installation, &entries)?, 2);
        assert_eq!(crate::recovery::reconcile(&earlier, &installation, &entries)?, 0);
        carry_access(&restored, &missing)?;
        for path in [live, incoming, restored] {
            let db = Connection::open(path)?;
            assert!(db.query_row("SELECT revoked IS NOT NULL FROM passkeys WHERE id='lost'", [], |row| {
                row.get::<_, bool>(0)
            })?);
            assert!(!crate::passkeys::revoked(&db, "kept")?);
            let safe: bool = db.query_row(
                "SELECT state='suspended' AND NOT EXISTS(SELECT 1 FROM app_sessions)
                 AND NOT EXISTS(SELECT 1 FROM passkey_challenges) FROM app_users WHERE id='b'",
                [],
                |row| row.get(0),
            )?;
            assert!(safe);
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn older_imports_keep_current_proof_and_reject_reassigned_ids() -> Result<()> {
        let root = temp_root("import-account-proof");
        std::fs::create_dir_all(&root)?;
        let live = root.join("live.sqlite");
        let incoming = root.join("incoming.sqlite");
        for path in [&live, &incoming] {
            AuthService::open_in(path, &crate::auth::deployment_scope("shop"), crate::auth::Verification::Required)?;
            Connection::open(path)?.execute_batch(
                "INSERT INTO app_users (id,email,password_hash,state,created_at)
                 VALUES ('u','ana@example.test','old','pending',0);
                 INSERT INTO passkeys VALUES ('k','u','shop.example','{}',1,NULL,NULL);",
            )?;
        }
        Connection::open(&live)?.execute_batch(
            "UPDATE app_users SET password_hash='current', verified_at=123, state='active';
             DROP TABLE passkeys;",
        )?;
        carry_access(&incoming, &live)?;
        let db = Connection::open(&incoming)?;
        let after: (String, String, i64, i64) = db.query_row(
            "SELECT state,password_hash,verified_at,(SELECT count(*) FROM passkeys) FROM app_users",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        assert_eq!(after, ("active".into(), "current".into(), 123, 0));
        db.execute("UPDATE app_users SET email='someone-else@example.test'", [])?;
        drop(db);
        assert!(carry_access(&incoming, &live).unwrap_err().to_string().contains("different email"));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn the_incoming_identity_keeps_the_live_sessions_and_keys() {
        let root = std::env::temp_dir().join(format!("konae-import-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let live = AuthService::open(root.join("live.sqlite")).unwrap();
        let ana = live.signup("ana@example.test", "ana's password").unwrap();
        let bo = live.signup("bo@example.test", "bo's password").unwrap();
        {
            let db = Connection::open(root.join("live.sqlite")).unwrap();
            crate::http::keys_table(&db).unwrap();
            db.execute_batch("INSERT INTO api_keys(id, token_hash, name, actions, files, created_at) VALUES('k1', 'h1', 'live key', '[]', '[]', 1);").unwrap();
        }
        let incoming_path = root.join("incoming.sqlite");
        let incoming = AuthService::open(&incoming_path).unwrap();
        incoming
            .transaction(|tx| {
                tx.execute("INSERT INTO app_users (id, email, password_hash, created_at) VALUES (?1, 'ana@example.test', 'x', 0)", [&ana.user.user_id])?;
                tx.execute_batch("CREATE TABLE api_keys(id TEXT PRIMARY KEY, name TEXT, revoked_at INTEGER); INSERT INTO api_keys VALUES('k1','live key',1);")?;
                Ok(()) }).unwrap();
        carry_access(&incoming_path, &root.join("live.sqlite")).unwrap();
        let after = AuthService::open(&incoming_path).unwrap();
        assert_eq!(after.authenticate(Some(&ana.token)).unwrap().unwrap().user_id, ana.user.user_id);
        assert!(after.authenticate(Some(&bo.token)).unwrap().is_none(), "Bo is not in the new data");
        let revoked: Option<i64> = after
            .read(|db| {
                db.query_row("SELECT revoked_at FROM api_keys WHERE id='k1'", [], |row| row.get(0))
                    .map_err(AuthError::Storage)
            })
            .unwrap();
        assert_eq!(revoked, None, "the live key keeps working");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_incoming_identity_without_keys_takes_the_live_ones() {
        let root = std::env::temp_dir().join(format!("konae-import-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        AuthService::open(root.join("live.sqlite")).unwrap();
        let live = Connection::open(root.join("live.sqlite")).unwrap();
        crate::http::keys_table(&live).unwrap();
        live.execute_batch("INSERT INTO api_keys(id, token_hash, name, actions, files, created_at) VALUES('k1', 'h1', 'live key', '[]', '[]', 1);").unwrap();
        drop(live);
        let incoming_path = root.join("incoming.sqlite");
        AuthService::open(&incoming_path).unwrap();
        carry_access(&incoming_path, &root.join("live.sqlite")).unwrap();
        let name: String = Connection::open(&incoming_path)
            .unwrap()
            .query_row("SELECT name FROM api_keys WHERE id='k1'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(name, "live key");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn carry_access_never_runs_sql_text_read_from_the_live_file() {
        let root = std::env::temp_dir().join(format!("konae-import-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let victim = root.join("victim.sqlite");
        Connection::open(&victim)
            .unwrap()
            .execute_batch("CREATE TABLE t(v TEXT); INSERT INTO t VALUES('kept');")
            .unwrap();
        let live_path = root.join("live.sqlite");
        AuthService::open(&live_path).unwrap();
        {
            let db = Connection::open(&live_path).unwrap();
            crate::http::keys_table(&db).unwrap();
            db.execute_batch("INSERT INTO api_keys(id, token_hash, name, actions, files, created_at) VALUES('k1', 'h1', 'live key', '[]', '[]', 1);").unwrap();
            let evil = format!("; ATTACH DATABASE '{}' AS o; UPDATE o.t SET v = 'changed'", victim.display());
            db.execute_batch("PRAGMA writable_schema=ON;").unwrap();
            db.execute("UPDATE sqlite_master SET sql = sql || ?1 WHERE type='table' AND name='api_keys'", [evil])
                .unwrap();
            db.execute_batch("PRAGMA writable_schema=OFF;").unwrap();
        }
        let incoming_path = root.join("incoming.sqlite");
        AuthService::open(&incoming_path).unwrap();
        carry_access(&incoming_path, &live_path).unwrap();
        let value: String =
            Connection::open(&victim).unwrap().query_row("SELECT v FROM t", [], |row| row.get(0)).unwrap();
        assert_eq!(value, "kept", "text from the live file ran as SQL");
        let incoming = Connection::open(&incoming_path).unwrap();
        let columns: Vec<String> = incoming
            .prepare("SELECT name FROM pragma_table_info('api_keys') ORDER BY cid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            columns,
            ["id", "token_hash", "name", "actions", "files", "created_at", "revoked_at", "revoked_reason"]
        );
        let name: String = incoming.query_row("SELECT name FROM api_keys WHERE id='k1'", [], |row| row.get(0)).unwrap();
        assert_eq!(name, "live key");
        let _ = std::fs::remove_dir_all(root);
    }

    const KEY_ROW: &str = "(id, token_hash, name, actions, files, created_at, revoked_at) VALUES";

    fn keys_of(path: &Path) -> Vec<(String, Option<i64>)> {
        Connection::open(path)
            .unwrap()
            .prepare("SELECT id, revoked_at FROM api_keys ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn a_key_table_in_the_incoming_file_never_survives_when_the_live_file_has_none() {
        let root = std::env::temp_dir().join(format!("konae-import-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        AuthService::open(root.join("live.sqlite")).unwrap();
        let incoming_path = root.join("incoming.sqlite");
        AuthService::open(&incoming_path).unwrap();
        let incoming = Connection::open(&incoming_path).unwrap();
        crate::http::keys_table(&incoming).unwrap();
        incoming
            .execute_batch(&format!(
                "INSERT INTO api_keys {KEY_ROW} ('uploader', 'uploader-hash', 'Uploader', '[]', '[]', 1, NULL);"
            ))
            .unwrap();
        drop(incoming);
        carry_access(&incoming_path, &root.join("live.sqlite")).unwrap();
        assert_eq!(
            keys_of(&incoming_path),
            Vec::<(String, Option<i64>)>::new(),
            "the uploader's key does not reach the importer's app"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_revoked_at_column_spelled_in_capitals_does_not_bring_revoked_keys_back() {
        let root = std::env::temp_dir().join(format!("konae-import-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let live_path = root.join("live.sqlite");
        AuthService::open(&live_path).unwrap();
        let live = Connection::open(&live_path).unwrap();
        crate::http::keys_table(&live).unwrap();
        live.execute_batch(&format!(
            "INSERT INTO api_keys {KEY_ROW} ('k-live', 'h1', 'Live', '[]', '[]', 1, NULL), ('k-revoked', 'h2', 'Revoked', '[]', '[]', 1, 5);"
)).unwrap();
        drop(live);
        let incoming_path = root.join("incoming.sqlite");
        AuthService::open(&incoming_path).unwrap();
        Connection::open(&incoming_path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE api_keys(id TEXT PRIMARY KEY, token_hash TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
                   actions TEXT NOT NULL, files TEXT NOT NULL, created_at INTEGER NOT NULL, REVOKED_AT INTEGER, revoked_reason TEXT)",
).unwrap();
        carry_access(&incoming_path, &live_path).unwrap();
        assert_eq!(keys_of(&incoming_path), [("k-live".to_owned(), None), ("k-revoked".to_owned(), Some(5))]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_live_key_table_spelled_in_capitals_is_carried() {
        let root = std::env::temp_dir().join(format!("konae-import-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let live_path = root.join("live.sqlite");
        AuthService::open(&live_path).unwrap();
        Connection::open(&live_path)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE API_KEYS(id TEXT PRIMARY KEY, token_hash TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
                   actions TEXT NOT NULL, files TEXT NOT NULL, created_at INTEGER NOT NULL, revoked_at INTEGER, revoked_reason TEXT);
                 INSERT INTO api_keys {KEY_ROW} ('k1', 'h1', 'Live', '[]', '[]', 1, NULL);"
)).unwrap();
        let incoming_path = root.join("incoming.sqlite");
        AuthService::open(&incoming_path).unwrap();
        carry_access(&incoming_path, &live_path).unwrap();
        assert_eq!(keys_of(&incoming_path), [("k1".to_owned(), None)]);
        let _ = std::fs::remove_dir_all(root);
    }
}
