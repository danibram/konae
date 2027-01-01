use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use konae_backup::database_log::{Database, PreparedAppCut};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::database;
use crate::{
    AppState,
    app_recovery::{
        AppRecovery, StorageConfig, Store,
        auxiliary::{self, Kind},
    },
    layout,
    temporary::TemporaryDirectory,
};

const TABLE: &str = "installation_historical_restore";
const KINDS: [Kind; 3] = [Kind::Identity, Kind::Usage, Kind::Secrets];

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    version: u8,
    operation: String,
    package: PreparedAppCut,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    version: u8,
    operation: String,
    stores: Vec<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_draft: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_released: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    identity: String,
    app: String,
    image: String,
    cut: Option<PreparedAppCut>,
}

fn install(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS installation_historical_restore (
        id INTEGER PRIMARY KEY CHECK(id=1), pending TEXT NOT NULL, phase TEXT NOT NULL)",
    )?;
    Ok(())
}

struct ConfirmedRestore(Pending);

impl ConfirmedRestore {
    fn register(root: &Path, pending: Pending) -> Result<Self> {
        phase(root, &pending, "prepared")?;
        Ok(Self(pending))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InterruptAfter {
    Store(usize),
    InstallationReplacement,
}

fn read_pending(root: &Path) -> Result<Option<ConfirmedRestore>> {
    let db = database::open(root)?;
    let pending = if crate::table_exists(&db, TABLE)? {
        db.query_row("SELECT pending FROM installation_historical_restore WHERE id=1", [], |row| {
            row.get::<_, String>(0)
        })
        .optional()?
        .map(|value| serde_json::from_str::<Pending>(&value))
        .transpose()?
    } else {
        None
    };
    db.verify_read()?;
    if let Some(pending) = &pending {
        ensure!(
            pending.version == 1 && uuid::Uuid::parse_str(&pending.operation).is_ok(),
            "Historical restore control is invalid. Keep the installation stopped and inspect konae.sqlite."
        );
    }
    Ok(pending.map(ConfirmedRestore))
}

fn write_pending(db: &Connection, pending: &Pending, phase: &str) -> Result<()> {
    install(db)?;
    db.execute(
        "INSERT INTO installation_historical_restore(id,pending,phase) VALUES(1,?1,?2)
        ON CONFLICT(id) DO UPDATE SET pending=excluded.pending,phase=excluded.phase",
        params![serde_json::to_string(pending)?, phase],
    )?;
    Ok(())
}

fn phase(root: &Path, pending: &Pending, name: &str) -> Result<()> {
    let db = database::open(root)?;
    write_pending(&db, pending, name)?;
    db.verify_read()
}

pub async fn publish(state: AppState, staged_root: &Path) -> Result<()> {
    let config = StorageConfig::from_env()?.context("Historical S3 restore needs installation storage.")?;
    publish_configured(&state, staged_root, &config, test_stop_after()).await
}

pub async fn publish_app(
    state: AppState,
    staged_root: &Path,
    app: &str,
    source_references: super::source_objects::ConfigurationReferences,
) -> Result<()> {
    let config = StorageConfig::from_env()?.context("App restore needs installation storage.")?;
    publish_app_configured(&state, staged_root, app, source_references, &config, test_stop_after(), None).await
}

async fn publish_configured(
    state: &AppState,
    staged_root: &Path,
    config: &StorageConfig,
    stop_after: Option<InterruptAfter>,
) -> Result<()> {
    require_writer(&state.data_root, &state.app_recovery).await?;
    ensure!(!config.bootstrap, "Unset KONAE_STORAGE_BOOTSTRAP before restoring a historical copy.");
    ensure!(
        read_pending(&state.data_root)?.is_none(),
        "A historical restore is pending. Start the Kernel to finish that operation before selecting another copy."
    );
    let staging = RestoreStaging::check(&state.data_root, staged_root)?;
    let plan = staging.prepare(&state.data_root, config, state.files.store.as_ref()).await?;
    register_and_apply(state, &staging.0, plan, config, stop_after, None).await
}

#[cfg(unix)]
pub(crate) async fn publish_live(
    state: &AppState,
    staged: &Path,
    app: &str,
    references: super::source_objects::ConfigurationReferences,
    config: &StorageConfig,
    admission: &mut crate::app_lifecycle::InstallGuard,
) -> Result<()> {
    publish_app_configured(state, staged, app, references, config, test_stop_after(), Some(admission)).await
}

async fn publish_app_configured(
    state: &AppState,
    staged_root: &Path,
    app: &str,
    source_references: super::source_objects::ConfigurationReferences,
    config: &StorageConfig,
    stop_after: Option<InterruptAfter>,
    admission: Option<&mut crate::app_lifecycle::InstallGuard>,
) -> Result<()> {
    require_writer(&state.data_root, &state.app_recovery).await?;
    ensure!(!config.bootstrap, "Unset KONAE_STORAGE_BOOTSTRAP before restoring a historical app.");
    ensure!(
        read_pending(&state.data_root)?.is_none(),
        "A historical restore is pending. Start the Kernel to finish that operation before selecting another copy."
    );
    ensure!(crate::runtime::valid_app_id(app), "Invalid app ID for historical restore.");
    let staging = RestoreStaging::check(&state.data_root, staged_root)?;
    ensure!(
        source_references.released.is_some(),
        "App restore needs the exact released source reference from its installation point."
    );
    let plan = staging.prepare_app(config, state.files.store.as_ref(), app, Some(source_references)).await?;
    let database = database::open(&state.data_root)?;
    super::app_catalog::check_import(&database, &staging.0, app)?;
    database.verify_read()?;
    drop(database);
    register_and_apply(state, &staging.0, plan, config, stop_after, admission).await
}

async fn register_and_apply(
    state: &AppState,
    staged_root: &Path,
    plan: Plan,
    config: &StorageConfig,
    stop_after: Option<InterruptAfter>,
    admission: Option<&mut crate::app_lifecycle::InstallGuard>,
) -> Result<()> {
    let operation = plan.operation.clone();
    let fingerprint = crate::digest(serde_json::to_vec(&plan)?.as_slice());
    let repository = config.repository(Store::Installation)?;
    let package = repository
        .prepare_app_cut(
            staged_root,
            json!({
                "publishedRevision": 0, "permissionsSha256": fingerprint,
                "historicalRestore": plan,
            }),
            0,
            &fingerprint,
        )
        .await?;
    let pending = Pending { version: 1, operation, package };

    if let Some(admission) = admission {
        admission.suspend_for_restore();
    }
    let confirmed = ConfirmedRestore::register(&state.data_root, pending)?;
    apply(&state.data_root, &state.app_recovery, config, &confirmed, stop_after).await
}

struct RestoreStaging(PathBuf);

impl RestoreStaging {
    fn check(root: &Path, staged_root: &Path) -> Result<Self> {
        ensure!(
            crate::recovery::hold(staged_root).is_none(),
            "The historical copy still needs its revocation record. No S3 heads were replaced."
        );
        let staged_root = staged_root.canonicalize()?;
        ensure!(
            !root.canonicalize()?.starts_with(&staged_root),
            "Historical restore needs a separate verified staging directory."
        );
        Ok(Self(staged_root))
    }

    async fn prepare(
        &self,
        root: &Path,
        config: &StorageConfig,
        files: &dyn crate::file_store::FileStore,
    ) -> Result<Plan> {
        let staged_root = &self.0;
        database::migrate(staged_root)?;
        ensure!(database::path(staged_root).is_file(), "The historical copy has no installation database.");
        ensure!(
            read_pending(staged_root)?.is_none(),
            "The historical copy contains an unfinished restore. Resolve that operation before using this copy."
        );
        crate::copies::layout_conversion::adopt_copy(config, root, staged_root)
            .await
            .context("The copy could not be prepared for one folder per app. Nothing was restored.")?;
        super::source_objects::preserve_historical(staged_root).await?;
        super::configuration::preserve_historical(staged_root, config).await?;

        let operation = uuid::Uuid::new_v4().to_string();
        let stores = prepare_targets(staged_root, config, files).await?;
        rebuild_catalog(staged_root, &stores)?;
        remove_regenerable_files(staged_root, &stores)?;
        close_image(&database::path(staged_root))?;
        for target in &stores {
            close_image(&staged_root.join(&target.image))?;
        }
        let legacy_calls = staged_root.join(crate::calls::CALLS_DATABASE);
        if legacy_calls.is_file() {
            close_image(&legacy_calls)?;
        }
        let plan = Plan { version: 1, operation, stores, app: None, source_draft: None, source_released: None };
        validate_plan(&plan)?;
        Ok(plan)
    }

    async fn prepare_app(
        &self,
        config: &StorageConfig,
        files: &dyn crate::file_store::FileStore,
        app: &str,
        source_references: Option<super::source_objects::ConfigurationReferences>,
    ) -> Result<Plan> {
        let root = &self.0;
        let folder = layout::folder(root, app);
        ensure!(folder.is_dir(), "Historical restore has no folder for app {app}.");
        ensure!(layout::record(root, app).is_file(), "Historical restore has no publication record for app {app}.");
        if !layout::dist(root, app).is_dir() {
            ensure!(
                layout::private(root, app).join(super::source_objects::REBUILD_PENDING).is_file()
                    && !layout::server(root, app).try_exists()?,
                "Historical app {app} has no verified published build."
            );
            let refs = source_references.as_ref().context("Rebuild requires the signed source versions.")?;
            super::source_objects::verify_publication(
                config,
                root,
                app,
                &crate::sources::digest_folder(&layout::sources(root, app)).await?,
                &refs.draft,
                refs.released.as_deref().context("Rebuild requires released sources.")?,
            )
            .await?;
        }
        let main_repository = config.repository(Store::App(app))?;
        ensure!(main_repository.has_head().await?, "Historical app {app} has no existing S3 head.");
        let cut = crate::app_recovery::repository::prepare_staged(&main_repository, root, app, files, None).await?;
        let mut stores = vec![Target {
            identity: app.to_owned(),
            app: app.to_owned(),
            image: relative(root, &layout::database(root, app))?,
            cut: Some(cut),
        }];
        for kind in KINDS {
            let identity = auxiliary::identity(app, kind)?;
            let repository = config.repository(Store::Auxiliary(app, kind))?;
            ensure!(repository.has_head().await?, "Historical app {app} has no existing {} S3 head.", kind.name());
            let path = auxiliary::path(root, app, kind)?;
            ensure!(path.is_file(), "Historical app {app} is missing its {} database.", kind.name());
            stores.push(Target { identity, app: app.to_owned(), image: relative(root, &path)?, cut: None });
        }
        for target in &stores {
            close_image(&root.join(&target.image))?;
        }
        let plan = Plan {
            version: 1,
            operation: uuid::Uuid::new_v4().to_string(),
            stores,
            app: Some(app.to_owned()),
            source_draft: source_references.as_ref().map(|references| references.draft.clone()),
            source_released: source_references.and_then(|references| references.released),
        };
        validate_plan(&plan)?;
        Ok(plan)
    }
}

pub async fn resume(root: &Path, stores: &AppRecovery, config: &StorageConfig) -> Result<bool> {
    require_writer(root, stores).await?;
    let Some(confirmed) = read_pending(root)? else {
        return Ok(false);
    };
    apply(root, stores, config, &confirmed, test_stop_after()).await.with_context(|| format!(
        "Historical restore {} remains pending. Keep the installation stopped, restore S3 access and start again to resume the same target.", confirmed.0.operation))?;
    Ok(true)
}

async fn require_writer(root: &Path, stores: &AppRecovery) -> Result<()> {
    ensure!(
        stores.database("installation").is_some() && crate::app_recovery::protects_path(&database::path(root)),
        "Historical restore requires the recovered installation writer before it can record an operation."
    );
    stores.verify_available("installation").await
}

async fn prepare_targets(
    root: &Path,
    config: &StorageConfig,
    files: &dyn crate::file_store::FileStore,
) -> Result<Vec<Target>> {
    let mut apps = Vec::new();
    if layout::apps(root).is_dir() {
        for entry in fs::read_dir(layout::apps(root))? {
            let entry = entry?;
            let id = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("Invalid historical app ID."))?;
            ensure!(entry.file_type()?.is_dir() && crate::runtime::valid_app_id(&id), "Invalid historical app folder.");
            if layout::record(root, &id).is_file() {
                apps.push(id);
            }
        }
    }
    apps.sort();
    let mut targets = Vec::new();
    for app in apps {
        let repository = config.repository(Store::App(&app))?;
        ensure!(
            repository.has_head().await?,
            "Historical app {app} has no existing S3 head. Refusing to seed a missing store."
        );
        for kind in KINDS {
            ensure!(
                config.repository(Store::Auxiliary(&app, kind))?.has_head().await?,
                "Historical app {app} has no existing {} S3 head. Refusing to seed a missing store.",
                kind.name()
            );
            let path = auxiliary::path(root, &app, kind)?;
            if !path.try_exists()? {
                fs::create_dir_all(path.parent().context("Auxiliary path has no parent.")?)?;
                match kind {
                    Kind::Identity => {
                        crate::auth::AuthService::open(path.clone())?;
                    }
                    _ => {
                        Connection::open(&path)?.execute_batch("VACUUM")?;
                    }
                }
            }
        }
        let cut = crate::app_recovery::repository::prepare_staged(&repository, root, &app, files, None).await?;
        targets.push(Target {
            identity: app.clone(),
            app: app.clone(),
            image: relative(root, &layout::database(root, &app))?,
            cut: Some(cut),
        });
        for kind in KINDS {
            targets.push(Target {
                identity: auxiliary::identity(&app, kind)?,
                app: app.clone(),
                image: relative(root, &auxiliary::path(root, &app, kind)?)?,
                cut: None,
            });
        }
    }
    Ok(targets)
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    Ok(path.strip_prefix(root)?.to_str().context("Historical image path must be UTF-8.")?.to_owned())
}

fn validate_plan(plan: &Plan) -> Result<()> {
    ensure!(plan.version == 1 && uuid::Uuid::parse_str(&plan.operation).is_ok(), "Invalid historical restore plan.");
    let mut identities = HashSet::new();
    for target in &plan.stores {
        ensure!(
            crate::runtime::valid_app_id(&target.app)
                && target.identity != "installation"
                && identities.insert(target.identity.clone()),
            "Historical restore has an invalid or repeated store."
        );
        if target.cut.is_some() {
            ensure!(
                target.identity == target.app && target.image == format!("apps/{}/data/database.sqlite", target.app),
                "Historical app image belongs to a different store."
            );
        } else {
            let kind = KINDS
                .into_iter()
                .find(|kind| auxiliary::identity(&target.app, *kind).ok().as_deref() == Some(&target.identity))
                .context("Historical auxiliary identity is invalid.")?;
            ensure!(
                target.image == format!("apps/{}/data/{}.sqlite", target.app, kind.name()),
                "Historical auxiliary image belongs to a different store."
            );
        }
    }
    if let Some(app) = &plan.app {
        ensure!(
            crate::runtime::valid_app_id(app)
                && !plan.stores.is_empty()
                && plan.stores.iter().all(|target| target.app == app.as_str())
                && plan.source_draft.is_some()
                && plan.source_released.is_some(),
            "App restore plan contains a different app or no app stores."
        );
    }
    for target in plan.stores.iter().filter(|target| target.cut.is_some()) {
        for kind in KINDS {
            ensure!(
                identities.contains(&auxiliary::identity(&target.app, kind)?),
                "Historical app is missing an auxiliary target."
            );
        }
    }
    for target in &plan.stores {
        ensure!(identities.contains(&target.app), "Historical auxiliary store has no main app target.");
    }
    if let Some(app) = &plan.app {
        ensure!(
            plan.stores.iter().filter(|target| target.cut.is_some()).count() == 1
                && identities.len() == KINDS.len() + 1
                && identities.contains(app),
            "App restore plan must name exactly one main store and its auxiliaries."
        );
    }
    Ok(())
}

fn rebuild_catalog(root: &Path, targets: &[Target]) -> Result<()> {
    let mut db = database::open(root)?;
    let tx = db.transaction()?;
    super::app_catalog::reset(&tx)?;
    super::app_wakes::reset(&tx)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS installation_storage_apps(app_id TEXT PRIMARY KEY NOT NULL);
        CREATE TABLE IF NOT EXISTS installation_storage_pending_apps(app_id TEXT PRIMARY KEY NOT NULL);
        CREATE TABLE IF NOT EXISTS installation_storage_auxiliary(app_id TEXT NOT NULL, kind TEXT NOT NULL,
            state TEXT NOT NULL, PRIMARY KEY(app_id,kind));
        DELETE FROM installation_storage_apps; DELETE FROM installation_storage_pending_apps;
        DELETE FROM installation_storage_auxiliary;",
    )?;
    for target in targets.iter().filter(|target| target.cut.is_some()) {
        tx.execute("INSERT INTO installation_storage_apps(app_id) VALUES(?1)", [&target.app])?;
        for kind in KINDS {
            tx.execute(
                "INSERT INTO installation_storage_auxiliary(app_id,kind,state) VALUES(?1,?2,'confirmed')",
                params![target.app, kind.name()],
            )?;
        }
    }
    tx.commit()?;
    db.verify_read()
}

fn remove_regenerable_files(root: &Path, targets: &[Target]) -> Result<()> {
    for target in targets.iter().filter(|target| target.cut.is_some()) {
        for path in [layout::dist(root, &target.app), layout::server(root, &target.app)] {
            if path.try_exists()? {
                fs::remove_dir_all(path)?;
            }
        }
    }
    for name in database::LEGACY {
        for path in konae_backup::sqlite_files::paths(&root.join(name)) {
            if path.try_exists()? {
                fs::remove_file(path)?;
            }
        }
    }
    Ok(())
}

fn close_image(path: &Path) -> Result<()> {
    let image = path.with_extension(format!("closed-{}", uuid::Uuid::new_v4()));
    konae_backup::sqlite_files::close_image(path, &image)
}

async fn apply(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    confirmed: &ConfirmedRestore,
    stop_after: Option<InterruptAfter>,
) -> Result<()> {
    let pending = &confirmed.0;
    let temporary = TemporaryDirectory::create(root, ".historical-work-")?;
    let scratch = &temporary.0;
    let staged = scratch.join("target");
    let package = config.repository(Store::Installation)?.materialize_prepared(&pending.package, &staged).await?;
    let plan: Plan = serde_json::from_value(package.metadata["historicalRestore"].clone())?;
    validate_plan(&plan)?;
    ensure!(plan.operation == pending.operation, "Historical restore package belongs to another operation.");
    if plan.app.is_none() {
        super::configuration::verify_saved(&staged, config)
            .await
            .context("The historical installation configuration could not be verified.")?;
    }
    let files =
        crate::file_store::Files::open(root, crate::file_store::FileLimits::from_env()?, Some(config.s3.clone()))
            .await
            .context("Could not open the configured FileStore for the restore.")?;
    let mut writers = Vec::new();
    let mut publications = Vec::new();
    for (index, target) in plan.stores.iter().enumerate() {
        let mut build = None;
        if let Some(cut) = &target.cut {
            let app = &target.app;
            let repository = config.repository(Store::App(app))?;
            let app_package = repository.checked_package(cut).await?;
            crate::app_recovery::repository::publish_verified_file_blobs(
                &repository,
                &staged,
                app,
                &layout::database(&staged, app),
                &app_package,
                files.store.as_ref(),
            )
            .await
            .with_context(|| format!("Could not verify FileStore blobs for restored app {app}."))?;
            build = super::app_catalog::published_build_in(&app_package.metadata)?;
        }
        phase(root, pending, &format!("replacing {}", target.identity))?;
        let writer = replace_store(root, stores, config, target, &staged, scratch).await.with_context(|| {
            format!(
                "Historical restore {} stopped at store {}. Start again to resume.",
                pending.operation, target.identity
            )
        })?;
        if target.cut.is_some() {
            let cut = writer.app_cut_ref().await?.context("Restored app has no confirmed cut.")?;
            publications.push(Publication { app: target.app.clone(), cut, build });
        }
        writers.push(writer);
        ensure!(
            stop_after != Some(InterruptAfter::Store(index + 1)),
            "Injected historical restore interruption after store {}.",
            index + 1
        );
    }
    if config.has_points() {
        for publication in &publications {
            crate::copies::points::mark_opened(root, &publication.app)?;
        }
    }
    // Closing the writers before renaming their directory keeps SQLite from
    // appending to a WAL in the previous folder after the swap. It also releases
    // their leases, so another volume can open the apps at once.
    for writer in writers {
        writer.close().await?;
    }
    if let Some(app) = &plan.app {
        let publication = publications.pop().context("Restore has no app database.")?;
        stores.uninstall_app(app).await?;
        for target in &plan.stores {
            if stores.database(&target.identity).is_some() {
                stores.abort_open(&target.identity, false).await?;
            }
        }
        install_restored_app_folder(root, &staged, app, &plan.operation)
            .context("Could not install the selected app folder.")?;
        confirm_app_catalog(root, publication, &plan)
            .context("Could not confirm the restored app in the installation catalog.")?;
    } else {
        // The next start takes each app from the bucket. A folder with a later
        // publication would keep it from serving.
        for publication in publications.iter().filter(|publication| publication.build.is_some()) {
            crate::app_recovery::leftovers::set_aside_app(root, &publication.app)?;
        }
        confirm_catalog(&staged, publications)
            .context("Could not confirm the restored apps in the installation catalog.")?;
        crate::copies::deleted_projects::seal_heads(config, &staged).await?;
        replace_installation_with_control(root, stores, &staged, confirmed).await?;
    }
    ensure!(
        stop_after != Some(InterruptAfter::InstallationReplacement)
            && stop_after != Some(InterruptAfter::Store(plan.stores.len() + 1)),
        "Injected historical restore interruption after installation replacement."
    );
    {
        let db = database::open(root)?;
        let removed = db.execute(
            "DELETE FROM installation_historical_restore WHERE id=1 AND pending=?1",
            [serde_json::to_string(pending)?],
        )?;
        ensure!(removed == 1, "Historical restore control changed before completion.");
        db.verify_read()?;
    }
    if let Some(app) = &plan.app {
        let backup = root.join(format!(".historical-app-restore-{}", plan.operation));
        if backup.exists() {
            fs::remove_dir_all(&backup)?;
            fs::File::open(root)?.sync_all()?;
        }
        crate::files::invalidate_file_indexes(&layout::folder(root, app));
    }
    Ok(())
}

fn install_restored_app_folder(root: &Path, staged: &Path, app: &str, operation: &str) -> Result<()> {
    let source = layout::folder(staged, app);
    let destination = layout::folder(root, app);
    let backup = root.join(format!(".historical-app-restore-{operation}"));
    if source.exists() {
        if destination.exists() && !backup.exists() {
            fs::rename(&destination, &backup).context("Could not preserve the pre-restore app folder.")?;
            fs::File::open(root)?.sync_all()?;
        }
        if destination.exists() {
            ensure!(backup.exists(), "App restore found an unexpected destination folder.");
            fs::remove_dir_all(source)?;
        } else {
            fs::rename(&source, &destination).context("Could not install the restored app folder.")?;
            fs::File::open(destination.parent().context("App folder has no parent.")?)?.sync_all()?;
        }
    } else {
        ensure!(destination.is_dir(), "Interrupted app restore lost both staged and installed app folders.");
    }
    Ok(())
}

/// An app as its restored head serves it.
struct Publication {
    app: String,
    cut: konae_backup::database_log::AppCutRef,
    build: Option<String>,
}

fn confirm_app_catalog(root: &Path, Publication { app, cut, build }: Publication, plan: &Plan) -> Result<()> {
    let mut connection = database::open(root)?;
    let tx = connection.transaction()?;
    super::app_catalog::confirm_import(&tx, root, &app, &cut, build)?;
    super::app_wakes::confirm_import(&tx, &app)?;
    super::source_objects::record_versions(&tx, &app, plan.source_draft.as_deref(), plan.source_released.as_deref())?;
    tx.commit()?;
    connection.verify_read()
}

/// Fills the catalog that `rebuild_catalog` left empty in the staged installation.
fn confirm_catalog(staged: &Path, publications: Vec<Publication>) -> Result<()> {
    let mut connection = Connection::open_with_flags(database::path(staged), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let tx = connection.transaction()?;
    for Publication { app, cut, build } in publications {
        super::app_catalog::confirm_import(&tx, staged, &app, &cut, build)?;
    }
    tx.commit()?;
    Ok(())
}

async fn replace_installation_with_control(
    root: &Path,
    stores: &AppRecovery,
    staged: &Path,
    confirmed: &ConfirmedRestore,
) -> Result<()> {
    let pending = &confirmed.0;
    phase(root, pending, "replacing installation")?;
    let image = database::path(staged);
    {
        let db = Connection::open_with_flags(&image, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        write_pending(&db, pending, "installation replaced")?;
    }
    let installation = stores.database("installation").context("Installation recovery writer is missing.")?;
    installation.replace_image(image).await?;
    installation.verify_reader().await
}

async fn replace_store(
    root: &Path,
    stores: &AppRecovery,
    config: &StorageConfig,
    target: &Target,
    staged: &Path,
    scratch: &Path,
) -> Result<Database> {
    let database = if let Some(database) = stores.database(&target.identity) {
        database
    } else {
        let repository = config.app_repository(root, Store::named(&target.app, &target.identity)?)?;
        let directory = scratch.join(&target.identity);
        fs::create_dir(&directory)?;
        let mut recovery = repository.begin_recovery_after_lease(&directory.join("current.sqlite")).await?;
        ensure!(
            recovery.app_cut_ref().is_some() == target.cut.is_some(),
            "Historical target does not match the existing S3 store kind."
        );
        if recovery.app_cut_ref().is_some() {
            let current = directory.join("current-cut");
            // The uploads of the state that goes away can be missing or damaged.
            crate::app_recovery::repository::materialize_publication(&mut recovery, root, &current, &target.app)
                .await?;
            recovery.mark_app_cut_ready().await?;
        }
        Database::open_recovered(recovery).await?
    };
    ensure!(
        database.app_cut_ref().await?.is_some() == target.cut.is_some(),
        "Historical target does not match the existing S3 store kind."
    );
    let image = staged.join(&target.image);
    match target.cut.clone() {
        Some(cut) => database.replace_with_app_cut(image, cut).await?,
        None => database.replace_image(image).await?,
    }
    database.verify_reader().await?;
    Ok(database)
}

fn test_stop_after() -> Option<InterruptAfter> {
    #[cfg(any(test, feature = "testing"))]
    return std::env::var("KONAE_TEST_HISTORICAL_RESTORE_STOP_AFTER_STORE")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .map(InterruptAfter::Store);
    #[cfg(not(any(test, feature = "testing")))]
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    use konae_backup::{SqliteSnapshot, database_log::HeadClaim};
    use sha2::Digest;
    use std::{sync::Arc, time::Duration};

    struct ScopedEnvironment(Vec<(std::ffi::OsString, Option<std::ffi::OsString>)>);

    impl ScopedEnvironment {
        fn new() -> Self {
            Self(Vec::new())
        }

        fn remember(&mut self, name: &str) {
            if self.0.iter().all(|(saved, _)| saved != name) {
                self.0.push((name.into(), std::env::var_os(name)));
            }
        }

        fn set(&mut self, name: &str, value: &str) {
            self.remember(name);
            unsafe { std::env::set_var(name, value) };
        }

        fn remove(&mut self, name: &str) {
            self.remember(name);
            unsafe { std::env::remove_var(name) };
        }
    }

    impl Drop for ScopedEnvironment {
        fn drop(&mut self) {
            for (name, value) in self.0.drain(..).rev() {
                match value {
                    Some(value) => unsafe { std::env::set_var(name, value) },
                    None => unsafe { std::env::remove_var(name) },
                }
            }
        }
    }

    async fn seed_historical_app(root: &Path) -> Result<(String, String, String, String)> {
        let id = "historical_app";
        let schema = "CREATE TABLE IF NOT EXISTS fixture(value TEXT);";
        let source = json!({"id": id, "name": "Historical", "slug": id,
            "manifest": {"version": 1, "routing": "spa"},
            "files": {"index.html": "historical page", "schema.sql": schema,
                "public/readme.sqlite": "an opaque source file"}, "directories": [], "updatedAt": 1});
        let settings = crate::Settings::new(id, "Historical", id, &source["manifest"]);
        settings.write(root).await?;
        crate::sources::write(root, id, &source).await?;
        let mut deployment = settings.deployment(
            crate::Installed {
                hostname: format!("{id}.localhost"),
                created_at: 1,
                released_at: Some(2),
                source_digest: Some(crate::sources::digest_folder(&layout::sources(root, id)).await?),
                actions: "{\"version\":1,\"actions\":{}}".into(),
                artifact_version: "v1".into(),
                released: None,
            },
            "http://localhost",
        );
        deployment.released_schema = schema.into();
        crate::write_record_for_test(root, &deployment);
        fs::create_dir_all(layout::files(root, id))?;
        fs::write(layout::files(root, id).join("index.json"), b"[]")?;
        fs::create_dir_all(layout::dist(root, id))?;
        fs::write(layout::dist(root, id).join("index.html"), b"published historical build")?;
        let artifact_digest = crate::folder::version_of(&crate::folder::read_dist(&layout::dist(root, id))?);
        let mut settings = crate::Settings::read(root, id)?;
        let mut installed: crate::Installed = serde_json::from_slice(&fs::read(layout::record(root, id))?)?;
        let mut released = installed.released.clone().context("Fixture deployment has no released settings.")?;
        released.artifact_digest = Some(artifact_digest);
        settings.released = Some(released.clone());
        installed.released = Some(released);
        settings.write(root).await?;
        fs::write(layout::record(root, id), serde_json::to_vec(&installed)?)?;
        for path in [
            database::path(root),
            layout::database(root, id),
            layout::identity(root, id),
            layout::usage(root, id),
            layout::secrets(root, id),
        ] {
            if path == layout::identity(root, id) {
                crate::auth::AuthService::open(&path)?;
            }
            Connection::open(path)?.execute_batch(&format!("{schema} INSERT INTO fixture VALUES('historical');"))?;
        }
        let identity = layout::identity(root, id);
        let auth = crate::auth::AuthService::open(&identity)?;
        let owner = auth.signup("owner@historical.test", "correct horse battery")?;
        let other = auth.signup("other@historical.test", "correct horse battery")?;
        let file_id = uuid::Uuid::new_v4().to_string();
        let blob = b"private file from the selected app point";
        let files = layout::files(root, id);
        fs::write(files.join(format!("{file_id}.blob")), blob)?;
        let metadata = json!({
            "id": file_id,
            "name": "private.txt",
            "type": "text/plain",
            "size": blob.len(),
            "sha256": hex::encode(sha2::Sha256::digest(blob)),
            "visibility": "private",
            "ownerId": owner.user.user_id,
            "ownerOnly": true,
            "createdAt": 1
        });
        fs::write(files.join("index.json"), serde_json::to_vec(&vec![metadata])?)?;
        Connection::open(identity)?.execute_batch(
            "CREATE TABLE api_keys(
                id TEXT PRIMARY KEY, token_hash TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
                actions TEXT NOT NULL, files TEXT NOT NULL, created_at INTEGER NOT NULL,
                revoked_at INTEGER, revoked_reason TEXT);
             INSERT INTO api_keys VALUES
                ('key-live','hash-live','Live','[]','[]',1,NULL,NULL),
                ('key-revoked','hash-revoked','Revoked','[]','[]',1,2,'operator');",
        )?;
        Ok((owner.token, owner.user.user_id, other.user.user_id, file_id))
    }

    async fn recover_installation(root: &Path, config: &StorageConfig) -> Result<AppRecovery> {
        fs::create_dir_all(root)?;
        let repository = config.repository(Store::Installation)?;
        let recovered = repository.begin_recovery(&database::path(root), HeadClaim::WhenFree).await?;
        let writer = Database::open_recovered(recovered).await?;
        let stores = AppRecovery::default();
        stores.install_database("installation".into(), database::path(root), repository, writer)?;
        Ok(stores)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires isolated loopback S3 from tests/smoke/with-rustfs.py"]
    async fn interrupted_restore_survives_disk_loss_and_replaces_latest_heads() -> Result<()> {
        ensure!(
            StorageConfig::from_env()?.is_none(),
            "Run this fixture without installation storage environment variables."
        );
        let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
        ensure!(endpoint.starts_with("http://127.0.0.1:"), "Historical restore test requires loopback S3.");
        let config = StorageConfig {
            bootstrap: false,
            key: Arc::new(konae_backup::CopyKey::derive("isolated historical restore fixture secret")),
            s3: crate::file_store::S3Settings {
                endpoint,
                bucket: std::env::var("KONAE_TEST_S3_BUCKET")?,
                access_key: std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
                secret_key: std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
                region: "us-east-1".into(),
                path_style: true,
                layout: konae_backup::database_log::BucketLayout::V2,
            },
            copy_objects: None,
        };
        let root = std::env::temp_dir().join(format!("historical-s3-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = TemporaryDirectory(root.clone());
        let historical = root.join("historical");
        let (stale_session, owner_id, other_id, private_file) = seed_historical_app(&historical).await?;
        let historical_clients = br#"{"version":1,"clients":[]}"#;
        fs::write(historical.join("mcp-app-clients.json"), historical_clients)?;
        super::super::configuration::preserve(&historical, &config).await?;
        fs::remove_file(historical.join("mcp-app-clients.json"))?;
        let configuration_reference: String = Connection::open(database::path(&historical))?.query_row(
            "SELECT reference FROM installation_configuration WHERE id=1",
            [],
            |row| row.get(0),
        )?;
        let live = root.join("live");
        fs::create_dir(&live)?;
        let mut state = AppState::for_test(&live);
        let app = "historical_app";
        let main_repository = config.repository(Store::App(app))?;
        let cut = crate::app_recovery::repository::prepare(
            &main_repository,
            &historical,
            app,
            &crate::file_store::LocalFolder::new(&historical),
            None,
        )
        .await?;
        let mut seeds = vec![
            ("installation".to_owned(), database::path(&historical), database::path(&live), None),
            (app.to_owned(), layout::database(&historical, app), layout::database(&live, app), Some(cut)),
        ];
        for kind in KINDS {
            seeds.push((
                auxiliary::identity(app, kind)?,
                auxiliary::path(&historical, app, kind)?,
                auxiliary::path(&live, app, kind)?,
                None,
            ));
        }
        for (index, (identity, original, path, cut)) in seeds.into_iter().enumerate() {
            let seed = root.join(format!("seed-{index}.sqlite"));
            SqliteSnapshot::pin(&original)?.materialize(&seed, || Ok(()))?;
            Connection::open(&seed)?.execute("UPDATE fixture SET value='newer'", [])?;
            fs::create_dir_all(path.parent().unwrap())?;
            let repository = if identity == "installation" {
                config.repository(Store::Installation)?
            } else {
                config.app_repository(&live, Store::named(app, &identity)?)?
            };
            let writer = match cut {
                Some(cut) => Database::create_with_app_cut(repository.clone(), seed, path.clone(), cut).await?,
                None => Database::create(repository.clone(), seed, path.clone()).await?,
            };
            state.app_recovery.install_database(identity, path, repository, writer)?;
        }
        let app_sources =
            super::super::source_objects::capture_configuration_configured(&historical, app, &config).await?;
        let expected_draft = app_sources.draft.clone();
        let expected_released = app_sources.released.clone().context("Fixture has no released source reference.")?;
        super::super::source_objects::verify_publication(
            &config,
            &historical,
            app,
            &crate::sources::digest_folder(&layout::sources(&historical, app)).await?,
            &app_sources.draft,
            app_sources.released.as_deref().context("Fixture has no released source reference.")?,
        )
        .await?;
        crate::copies::invalidate_app_sessions(&historical, app)?;
        let interrupted_app = publish_app_configured(
            &state,
            &historical,
            app,
            app_sources,
            &config,
            Some(InterruptAfter::Store(1)),
            None,
        )
        .await
        .unwrap_err();
        assert!(
            interrupted_app.to_string().contains("Injected historical restore interruption"),
            "{interrupted_app:#}"
        );
        assert!(read_pending(&live)?.is_some());
        assert_eq!(
            crate::app_recovery::open_read_only(&layout::database(&live, app))?.query_row(
                "SELECT value FROM fixture",
                [],
                |row| row.get::<_, String>(0)
            )?,
            "historical"
        );
        assert_eq!(
            Connection::open_with_flags(layout::identity(&live, app), OpenFlags::SQLITE_OPEN_READ_ONLY)?.query_row(
                "SELECT value FROM fixture",
                [],
                |row| row.get::<_, String>(0)
            )?,
            "newer"
        );
        let sibling = "untouched_sibling";
        for path in [
            layout::database(&live, sibling),
            layout::identity(&live, sibling),
            layout::usage(&live, sibling),
            layout::secrets(&live, sibling),
        ] {
            fs::create_dir_all(path.parent().unwrap())?;
            Connection::open(path)?.execute_batch(
                "CREATE TABLE isolation_marker(value TEXT);
                 INSERT INTO isolation_marker VALUES('preserved sibling data');",
            )?;
        }
        database::open(&live)?
            .execute("INSERT INTO installation_app_catalog(app_id) VALUES('untouched_sibling')", [])?;
        assert!(resume(&live, &state.app_recovery, &config).await?);
        assert_eq!(
            database::open(&live)?.query_row(
                "SELECT count(*) FROM installation_app_catalog WHERE app_id='untouched_sibling'",
                [],
                |row| row.get::<_, i64>(0),
            )?,
            1
        );
        assert!(layout::folder(&live, sibling).is_dir());
        assert_eq!(
            std::fs::read_dir(layout::apps(&live))?.filter_map(std::result::Result::ok).count(),
            2,
            "The per-app restore installed data outside its selected app."
        );
        for path in [
            layout::database(&live, sibling),
            layout::identity(&live, sibling),
            layout::usage(&live, sibling),
            layout::secrets(&live, sibling),
        ] {
            assert_eq!(
                Connection::open(path)?
                    .query_row("SELECT value FROM isolation_marker", [], |row| row.get::<_, String>(0),)?,
                "preserved sibling data"
            );
        }
        let source_references = {
            let db = database::open(&live)?;
            let mut statement =
                db.prepare("SELECT kind,reference FROM source_versions WHERE project=?1 ORDER BY kind")?;
            statement
                .query_map([app], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        assert_eq!(source_references, vec![("draft".into(), expected_draft), ("released".into(), expected_released)]);
        let installed: crate::Installed = serde_json::from_slice(&fs::read(layout::record(&live, app))?)?;
        let released = installed.released.as_ref().context("Restored app has no released metadata.")?;
        assert_eq!(
            crate::folder::version_of(&crate::folder::read_dist(&layout::dist(&live, app))?),
            released.artifact_digest.as_deref().context("Restored app has no artifact digest.")?
        );
        for path in [
            layout::database(&live, app),
            layout::identity(&live, app),
            layout::usage(&live, app),
            layout::secrets(&live, app),
        ] {
            let connection = crate::app_recovery::open_read_only(&path)?;
            assert_eq!(
                connection.query_row("SELECT value FROM fixture", [], |row| row.get::<_, String>(0))?,
                "historical"
            );
        }
        let restored_identity = crate::app_recovery::open_read_only(&layout::identity(&live, app))?;
        assert_eq!(
            restored_identity.query_row("SELECT count(*) FROM app_sessions", [], |row| row.get::<_, i64>(0))?,
            0
        );
        assert_eq!(
            restored_identity
                .query_row("SELECT count(*) FROM app_users WHERE id=?1", [&owner_id], |row| row.get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            restored_identity
                .query_row("SELECT count(*) FROM app_users WHERE id=?1", [&other_id], |row| row.get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            restored_identity.query_row(
                "SELECT count(*) FROM api_keys WHERE id='key-live' AND revoked_at IS NULL",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            1
        );
        assert_eq!(
            restored_identity.query_row(
                "SELECT count(*) FROM api_keys WHERE id='key-revoked' AND revoked_at=2",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            1
        );
        drop(restored_identity);
        let mut http_state = AppState::for_test(&live);
        http_state.files =
            crate::file_store::Files::open(&live, crate::file_store::FileLimits::default(), Some(config.s3.clone()))
                .await?;
        let deployments = crate::load_deployments(&live, "http://localhost").await?;
        let mut deployment = deployments
            .values()
            .find(|deployment| deployment.id == app)
            .context("Restored deployment is missing.")?
            .clone();
        deployment.modules.entry("files".into()).or_insert_with(|| json!({}))["on"] = json!(true);
        http_state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
        let request_file = |token: Option<&str>| {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(axum::http::header::HOST, deployment.hostname.parse().unwrap());
            if let Some(token) = token {
                let cookie = format!("{}={token}", crate::app_cookie_name(&http_state, app, &headers));
                headers.insert(axum::http::header::COOKIE, cookie.parse().unwrap());
            }
            headers
        };
        let anonymous = crate::files::serve_file(
            axum::extract::State(http_state.clone()),
            axum::extract::Path(private_file.clone()),
            request_file(None),
        )
        .await;
        assert_eq!(anonymous.status(), axum::http::StatusCode::UNAUTHORIZED);
        let stale = crate::files::serve_file(
            axum::extract::State(http_state.clone()),
            axum::extract::Path(private_file.clone()),
            request_file(Some(&stale_session)),
        )
        .await;
        assert_eq!(stale.status(), axum::http::StatusCode::UNAUTHORIZED);
        let auth = crate::auth::AuthService::open(layout::identity(&live, app))?;
        let owner_session = auth.login("owner@historical.test", "correct horse battery")?;
        let owner_response = crate::files::serve_file(
            axum::extract::State(http_state.clone()),
            axum::extract::Path(private_file.clone()),
            request_file(Some(&owner_session.token)),
        )
        .await;
        assert_eq!(owner_response.status(), axum::http::StatusCode::OK);
        let owner_bytes = axum::body::to_bytes(owner_response.into_body(), 1024).await?;
        assert_eq!(owner_bytes, b"private file from the selected app point"[..]);
        assert_eq!(
            hex::encode(sha2::Sha256::digest(&owner_bytes)),
            hex::encode(sha2::Sha256::digest(b"private file from the selected app point"))
        );
        let other_session = auth.login("other@historical.test", "correct horse battery")?;
        let other_response = crate::files::serve_file(
            axum::extract::State(http_state.clone()),
            axum::extract::Path(private_file.clone()),
            request_file(Some(&other_session.token)),
        )
        .await;
        assert_eq!(other_response.status(), axum::http::StatusCode::NOT_FOUND);

        // Exercise the supported per-app restore route from a signed split
        // point containing portable database histories, not a hand-built
        // historical package.
        let mut environment = ScopedEnvironment::new();
        environment.set("KONAE_STORAGE_SECRET", "isolated historical restore fixture secret");
        environment.set("KONAE_STORAGE_S3_BUCKET", &config.s3.bucket);
        environment.set("KONAE_STORAGE_S3_ENDPOINT", &config.s3.endpoint);
        environment.set("KONAE_STORAGE_S3_ACCESS_KEY", &config.s3.access_key);
        environment.set("KONAE_STORAGE_S3_SECRET_KEY", &config.s3.secret_key);
        environment.set("KONAE_STORAGE_S3_REGION", &config.s3.region);
        environment.set("KONAE_STORAGE_S3_PATH_STYLE", "1");
        environment.set("KONAE_COPY_SECRET", "isolated historical v3 copy signing secret");
        environment.remove("KONAE_STORAGE_BOOTSTRAP");

        let sibling = "untouched_sibling";
        let sibling_build = root.join("sibling-build");
        fs::create_dir_all(layout::folder(&sibling_build, sibling).join("app"))?;
        fs::create_dir_all(layout::dist(&sibling_build, sibling))?;
        fs::write(layout::folder(&sibling_build, sibling).join("app/index.html"), b"sibling source")?;
        fs::write(layout::dist(&sibling_build, sibling).join("index.html"), b"sibling build")?;
        let sibling_repository = config.app_repository(&live, Store::App(sibling))?;
        let sibling_permissions = "d".repeat(64);
        let sibling_cut = sibling_repository
            .prepare_app_cut(
                &sibling_build,
                json!({
                    "appId": sibling,
                    "artifactVersion": "sibling-build-1",
                    "publishedRevision": 1,
                    "permissionsSha256": sibling_permissions,
                }),
                1,
                &sibling_permissions,
            )
            .await?;
        let mut sibling_writers = Vec::new();
        let mut sibling_identities = vec![sibling.to_owned()];
        sibling_identities
            .extend(KINDS.into_iter().map(|kind| auxiliary::identity(sibling, kind)).collect::<Result<Vec<_>>>()?);
        for identity in sibling_identities {
            let seed = root.join(format!("{identity}-v3-seed.sqlite"));
            Connection::open(&seed)?.execute_batch(
                "CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('sibling durable row');
                 CREATE TABLE payload(value BLOB); INSERT INTO payload VALUES(zeroblob(1048576));",
            )?;
            let repository = if identity == sibling {
                sibling_repository.clone()
            } else {
                config.app_repository(&live, Store::named(sibling, &identity)?)?
            };
            let destination = root.join(format!("{identity}-v3-live.sqlite"));
            let writer = if identity == sibling {
                Database::create_with_app_cut(repository, seed, destination, sibling_cut.clone()).await?
            } else {
                Database::create(repository, seed, destination).await?
            };
            sibling_writers.push(writer);
        }

        state.copy_s3 = Some((crate::file_store::s3_client(&config.s3), config.s3.bucket.clone()));
        state.files =
            crate::file_store::Files::open(&live, crate::file_store::FileLimits::default(), Some(config.s3.clone()))
                .await?;
        let target =
            crate::copies::Target::BlocksS3 { prefix: format!("copies-v3/{}/", uuid::Uuid::new_v4().simple()) };
        let copy_config =
            crate::copies::CopyConfig { targets: vec![target.clone()], interval: Duration::from_secs(3600) };
        state.copies = Arc::new(crate::copies::CopyStatus::open(
            Some(&copy_config),
            &root.join("copy-health"),
            &config.s3.endpoint,
            &config.s3.bucket,
        ));
        assert!(state.app_recovery.database(app).is_none());
        let mut paths = vec![(app.to_string(), layout::database(&live, app))];
        for kind in KINDS {
            paths.push((auxiliary::identity(app, kind)?, auxiliary::path(&live, app, kind)?));
        }
        for (identity, path) in paths {
            let repo = config.app_repository(&live, Store::named(app, &identity)?)?;
            let target = root.join(format!("reopened-{identity}"));
            let mut recovery = repo.begin_recovery(&target, HeadClaim::WhenFree).await?;
            if identity == app {
                crate::app_recovery::repository::materialize_validated_cut(
                    &mut recovery,
                    &root.join("reopened-cut"),
                    app,
                )
                .await?;
                recovery.mark_app_cut_ready().await?;
            }
            crate::app_recovery::storage::quarantine_database(&root, &format!("old-{identity}"), &path)?;
            recovery.relocate_database(&path)?;
            state.app_recovery.install_database(identity, path, repo, Database::open_recovered(recovery).await?)?;
        }
        crate::app_recovery::storage::register_app(&live, app)?;
        let selected_copy = crate::copies::run_copy(&state, std::slice::from_ref(&target)).await?;
        let source = crate::copies::blocks::source(
            &target,
            state.copy_s3.as_ref().map(|(client, _)| client),
            &config.s3.bucket,
        )?;
        let identities = std::iter::once(app.to_owned())
            .chain(KINDS.into_iter().map(|kind| auxiliary::identity(app, kind)).collect::<Result<Vec<_>>>()?);
        for identity in identities {
            let writer = state
                .app_recovery
                .database(&identity)
                .with_context(|| format!("App restore fixture has no writer for {identity}."))?;
            writer
                .write(|tx| {
                    tx.execute("UPDATE fixture SET value='latest'", [])?;
                    Ok(())
                })
                .await?;
        }
        crate::copies::verify_app_point(
            &source,
            state.copies.key().unwrap(),
            &selected_copy,
            app,
            state.installation.as_ref(),
            &config,
        )
        .await?;
        assert!(read_pending(&live)?.is_none());
        assert_eq!(
            crate::app_recovery::open_read_only(&layout::database(&live, app))?.query_row(
                "SELECT value FROM fixture",
                [],
                |row| row.get::<_, String>(0)
            )?,
            "latest"
        );
        environment.set("KONAE_TEST_HISTORICAL_RESTORE_STOP_AFTER_STORE", "1");
        let interrupted = crate::copies::restore_app_from_source(
            &state,
            &source,
            Some(&selected_copy),
            app,
            state.installation.as_ref(),
            &config,
        )
        .await
        .unwrap_err();
        environment.remove("KONAE_TEST_HISTORICAL_RESTORE_STOP_AFTER_STORE");
        assert!(format!("{interrupted:#}").contains("Injected historical restore interruption"), "{interrupted:#}");
        assert!(read_pending(&live)?.is_some());
        assert_eq!(
            crate::app_recovery::open_read_only(&layout::database(&live, app))?.query_row(
                "SELECT value FROM fixture",
                [],
                |row| row.get::<_, String>(0)
            )?,
            "historical"
        );
        assert_eq!(
            Connection::open_with_flags(layout::identity(&live, app), OpenFlags::SQLITE_OPEN_READ_ONLY)?.query_row(
                "SELECT value FROM fixture",
                [],
                |row| row.get::<_, String>(0)
            )?,
            "latest"
        );
        assert!(resume(&live, &state.app_recovery, &config).await?);
        assert!(read_pending(&live)?.is_none());
        let health = state.copies.health();
        let safety_copy = health["targets"][0]["lastCopyId"]
            .as_str()
            .context("The app restore did not record its pre-restore safety copy.")?;
        assert_ne!(safety_copy, selected_copy);
        for path in [
            layout::database(&live, app),
            layout::identity(&live, app),
            layout::usage(&live, app),
            layout::secrets(&live, app),
        ] {
            assert_eq!(
                crate::app_recovery::open_read_only(&path)?
                    .query_row("SELECT value FROM fixture", [], |row| row.get::<_, String>(0))?,
                "historical"
            );
        }
        let restored_identity = crate::app_recovery::open_read_only(&layout::identity(&live, app))?;
        assert_eq!(
            restored_identity.query_row("SELECT count(*) FROM app_sessions", [], |row| row.get::<_, i64>(0))?,
            0
        );
        assert_eq!(
            restored_identity
                .query_row("SELECT count(*) FROM app_users WHERE id=?1", [&owner_id], |row| row.get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            restored_identity.query_row(
                "SELECT count(*) FROM api_keys WHERE id='key-live' AND revoked_at IS NULL",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            1
        );
        assert_eq!(
            restored_identity.query_row(
                "SELECT count(*) FROM api_keys WHERE id='key-revoked' AND revoked_at=2",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            1
        );
        drop(restored_identity);
        for path in [
            layout::database(&live, sibling),
            layout::identity(&live, sibling),
            layout::usage(&live, sibling),
            layout::secrets(&live, sibling),
        ] {
            assert_eq!(
                Connection::open(path)?
                    .query_row("SELECT value FROM isolation_marker", [], |row| row.get::<_, String>(0))?,
                "preserved sibling data"
            );
        }
        let restored_auth = crate::auth::AuthService::open(layout::identity(&live, app))?;
        let fresh_owner = restored_auth.login("owner@historical.test", "correct horse battery")?;
        let after_restore = crate::files::serve_file(
            axum::extract::State(http_state.clone()),
            axum::extract::Path(private_file.clone()),
            request_file(Some(&fresh_owner.token)),
        )
        .await;
        assert_eq!(after_restore.status(), axum::http::StatusCode::OK);
        let after_restore_bytes = axum::body::to_bytes(after_restore.into_body(), 1024).await?;
        assert_eq!(after_restore_bytes, b"private file from the selected app point"[..]);
        assert_eq!(
            hex::encode(sha2::Sha256::digest(&after_restore_bytes)),
            hex::encode(sha2::Sha256::digest(b"private file from the selected app point"))
        );
        let old_owner = crate::files::serve_file(
            axum::extract::State(http_state.clone()),
            axum::extract::Path(private_file.clone()),
            request_file(Some(&owner_session.token)),
        )
        .await;
        assert_eq!(old_owner.status(), axum::http::StatusCode::UNAUTHORIZED);
        sibling_writers[0]
            .write(|tx| {
                tx.execute("UPDATE fixture SET value='last sibling row'", [])?;
                Ok(())
            })
            .await?;
        let deleted_head = sibling_repository.capture_confirmed_head().await?;
        assert_eq!(serde_json::to_value(&deleted_head)?["head"]["format"], 2);
        drop(sibling_writers);
        {
            let mut db = Connection::open(database::path(&historical))?;
            let tx = db.transaction()?;
            super::super::keep_deleted_project(&tx, sibling, sibling, "owner", &json!({"id": sibling}))?;
            tx.commit()?;
        }

        assert!(read_pending(&live)?.is_none());
        fs::write(live.join("mcp-app-clients.json"), br#"{"version":1,"clients":["current"]}"#)?;
        super::super::configuration::preserve(&live, &config).await?;
        crate::app_recovery::storage::register_app(&live, "app_created_after_copy")?;
        crate::app_recovery::storage::begin_app_enrollment(&live, "app_pending_after_copy")?;
        database::open(&live)?.execute_batch(
            "CREATE TABLE installation_storage_auxiliary(
            app_id TEXT,kind TEXT,state TEXT,PRIMARY KEY(app_id,kind));
            INSERT INTO installation_storage_auxiliary VALUES('app_created_after_copy','identity','confirmed');",
        )?;
        let interrupted =
            publish_configured(&state, &historical, &config, Some(InterruptAfter::Store(1))).await.unwrap_err();
        assert!(interrupted.to_string().contains("Injected historical restore interruption"), "{interrupted:#}");
        assert!(read_pending(&live)?.is_some());
        assert_eq!(
            database::open(&live)?.query_row("SELECT value FROM fixture", [], |row| row.get::<_, String>(0))?,
            "newer"
        );
        drop(state);
        fs::remove_dir_all(&live)?;
        fs::remove_dir_all(&historical)?;
        tokio::time::sleep(Duration::from_secs(16)).await;

        let resumed = root.join("resumed");
        let stores = recover_installation(&resumed, &config).await?;
        let pending = read_pending(&resumed)?.context("Disk loss erased the restore journal.")?;
        let repository = config.repository(Store::Installation)?;
        let configuration = repository.read_source_object(&configuration_reference).await?;
        crate::file_store::s3_client(&config.s3)
            .delete_object()
            .bucket(&config.s3.bucket)
            .key(format!("installation/sources/{configuration_reference}"))
            .send()
            .await?;
        let error = apply(&resumed, &stores, &config, &pending, None).await.unwrap_err();
        assert!(error.to_string().contains("historical installation configuration"), "{error:#}");
        assert!(read_pending(&resumed)?.is_some());
        assert_eq!(repository.put_source_object(&configuration).await?, configuration_reference);
        let mut unavailable = config.clone();
        unavailable.s3.secret_key = "wrong-fixture-secret".into();
        assert!(apply(&resumed, &stores, &unavailable, &pending, None).await.is_err());
        assert!(read_pending(&resumed)?.is_some());
        let interrupted = apply(&resumed, &stores, &config, &pending, Some(InterruptAfter::InstallationReplacement))
            .await
            .unwrap_err();
        assert!(interrupted.to_string().contains("installation replacement"), "{interrupted:#}");
        assert!(read_pending(&resumed)?.is_some());
        drop(stores);
        fs::remove_dir_all(&resumed)?;
        tokio::time::sleep(Duration::from_secs(16)).await;

        let completed = root.join("completed");
        let stores = recover_installation(&completed, &config).await?;
        assert!(resume(&completed, &stores, &config).await?);
        super::super::configuration::restore(&completed, &config).await?;
        assert_eq!(fs::read(completed.join("mcp-app-clients.json"))?, historical_clients);
        assert!(read_pending(&completed)?.is_none());
        assert_eq!(crate::app_recovery::storage::list_apps(&completed)?, vec![app]);
        assert_eq!(database::open(&completed)?.query_row(
            "SELECT count(*) FROM installation_storage_auxiliary WHERE app_id='historical_app' AND state='confirmed'",
            [], |row| row.get::<_, i64>(0))?, 3);
        assert_eq!(
            database::open(&completed)?.query_row(
                "SELECT count(*) FROM installation_storage_auxiliary WHERE app_id<>'historical_app'",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            0
        );
        assert_eq!(
            database::open(&completed)?.query_row("SELECT value FROM fixture", [], |row| row.get::<_, String>(0))?,
            "historical"
        );
        assert_eq!(
            database::open(&completed)?
                .query_row("SELECT app FROM installation_deleted_projects", [], |row| row.get::<_, String>(0))?,
            sibling
        );
        let sealed_head = sibling_repository.capture_confirmed_head().await?;
        assert_eq!(sealed_head.contents()?, deleted_head.contents()?);
        let (sealed, deleted) = (serde_json::to_value(&sealed_head)?, serde_json::to_value(&deleted_head)?);
        assert_eq!(sealed["head"]["format"], 1);
        for field in ["owner", "node", "epoch"] {
            assert_eq!(sealed["head"][field], deleted["head"][field], "sealing changed {field}");
        }
        let kept = root.join("deleted-sibling.sqlite");
        sibling_repository.begin_recovery(&kept, HeadClaim::ReadOnly).await?;
        assert_eq!(
            Connection::open(&kept)?.query_row("SELECT value FROM fixture", [], |row| row.get::<_, String>(0))?,
            "last sibling row"
        );
        drop(stores);
        fs::remove_dir_all(&completed)?;
        tokio::time::sleep(Duration::from_secs(16)).await;

        let latest = root.join("latest");
        let stores = recover_installation(&latest, &config).await?;
        assert!(!resume(&latest, &stores, &config).await?);
        assert_eq!(
            database::open(&latest)?.query_row("SELECT value FROM fixture", [], |row| row.get::<_, String>(0))?,
            "historical"
        );
        for identity in
            std::iter::once(app.to_owned()).chain(KINDS.into_iter().map(|kind| auxiliary::identity(app, kind).unwrap()))
        {
            let path = latest.join(format!("{identity}.sqlite"));
            let recovery =
                config.repository(Store::named(app, &identity)?)?.begin_recovery(&path, HeadClaim::WhenFree).await?;
            assert_eq!(
                Connection::open_with_flags(recovery.destination(), OpenFlags::SQLITE_OPEN_READ_ONLY)?.query_row(
                    "SELECT value FROM fixture",
                    [],
                    |row| row.get::<_, String>(0)
                )?,
                "historical"
            );
        }
        drop(stores);
        Ok(())
    }

    #[test]
    fn target_paths_cannot_cross_app_boundaries() {
        let mut plan = Plan {
            version: 1,
            operation: uuid::Uuid::new_v4().to_string(),
            stores: vec![],
            app: None,
            source_draft: None,
            source_released: None,
        };
        assert!(validate_plan(&plan).is_ok());
        plan.stores.push(Target {
            identity: auxiliary::identity("first", Kind::Identity).unwrap(),
            app: "first".into(),
            image: "apps/second/data/identity.sqlite".into(),
            cut: None,
        });
        assert!(validate_plan(&plan).unwrap_err().to_string().contains("different store"));
        plan.stores[0].image = "apps/first/data/identity.sqlite".into();
        assert!(validate_plan(&plan).unwrap_err().to_string().contains("no main app"));
    }

    #[test]
    fn normalization_keeps_committed_wal_rows_in_the_image() -> Result<()> {
        let root = std::env::temp_dir().join(format!("historical-image-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root)?;
        let _cleanup = TemporaryDirectory(root.clone());
        let path = root.join("fixture.sqlite");
        let db = Connection::open(&path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE fixture(value TEXT); INSERT INTO fixture VALUES('historical');",
        )?;
        drop(db);
        close_image(&path)?;
        let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert_eq!(db.query_row("SELECT value FROM fixture", [], |row| row.get::<_, String>(0))?, "historical");
        Ok(())
    }
}
