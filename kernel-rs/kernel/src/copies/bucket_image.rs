//! Rebuilds an installation folder from its bucket. Nothing here writes to the
//! bucket or takes a lease, so the source stays as it was.
use std::{fs, path::Path};

use anyhow::{Context, Result, bail, ensure};
use konae_backup::database_log::{ConfirmedHead, HeadClaim, Recovery, Repository};
use rusqlite::Connection;

use crate::{
    app_recovery::{StorageConfig, Store, auxiliary, build, repository, storage},
    installation::{app_catalog, configuration, database, saved_sources, source_objects},
    layout,
    temporary::TemporaryDirectory,
};

/// One durable database and the head it was read from.
pub(crate) struct StoredDatabase {
    pub identity: String,
    pub app: Option<String>,
    repository: Repository,
    head: ConfirmedHead,
}

impl StoredDatabase {
    async fn recover(config: &StorageConfig, store: Store<'_>, destination: &Path) -> Result<(Self, Recovery)> {
        let repository = config.repository(store)?;
        let head = repository.capture_confirmed_head().await?;
        let recovery = repository.begin_recovery(destination, HeadClaim::ReadOnly).await?;
        let app = match store {
            Store::Installation => None,
            Store::App(app) | Store::Auxiliary(app, _) => Some(app.to_owned()),
        };
        Ok((Self { identity: store.identity()?, app, repository, head }, recovery))
    }

    pub fn contents(&self) -> Result<String> {
        self.head.contents()
    }

    async fn check_unchanged(&self) -> Result<()> {
        ensure!(
            self.head.same_generation_and_contents(&self.repository.capture_confirmed_head().await?),
            "Another process wrote to the bucket while it was being read. Stop every Kernel that uses it and try again."
        );
        Ok(())
    }
}

/// Where the build of an app comes from when its confirmed cut names none.
#[derive(Clone, Copy)]
pub(crate) enum MissingBuild<'a> {
    CopyFrom(&'a Path),
    Skip,
}

/// Fills `stage` with the installation, its apps, uploads, builds, drafts,
/// configuration, owner backups and deleted projects. Every part is checked
/// against its digest.
pub(crate) async fn materialize(
    config: &StorageConfig,
    stage: &Path,
    missing: MissingBuild<'_>,
) -> Result<Vec<StoredDatabase>> {
    fs::create_dir_all(layout::apps(stage))?;
    let image = database::path(stage);
    let (installation, _) = StoredDatabase::recover(config, Store::Installation, &image).await?;
    let (apps, deleted) = {
        let db = Connection::open(&image)?;
        refuse_unfinished_work(&db)?;
        (storage::confirmed_apps_on(&db)?, app_catalog::deleted_on(&db)?)
    };
    let mut databases = vec![installation];
    for app in &apps {
        databases.extend(
            materialize_app(config, stage, app, missing)
                .await
                .with_context(|| format!("App {app} could not be read from the bucket."))?,
        );
    }
    configuration::restore(stage, config).await?;
    source_objects::restore_all(stage, &deleted, false).await?;
    saved_sources::materialize(config, stage).await?;
    for app in &apps {
        let marker = layout::private(stage, app).join(source_objects::REBUILD_PENDING);
        if let Some(marker) = crate::optional_file(fs::read(marker))? {
            let marker: serde_json::Value = serde_json::from_slice(&marker)?;
            ensure!(
                marker["sourceVersionMismatch"] != true,
                "The data of app {app} and its saved sources come from different releases. Deploy the app again, then retry."
            );
        }
        ensure!(
            source_objects::references(&Connection::open(&image)?, app)?[1].is_some(),
            "The published sources of app {app} are not in the bucket. Deploy the app again, then retry."
        );
    }
    databases.extend(
        super::deleted_projects::materialize(config, stage)
            .await
            .context("A deleted project could not be read from the bucket.")?,
    );
    let (live, removed): (Vec<_>, Vec<_>) =
        crate::import::backup_catalogue(stage)?.into_iter().partition(|backup| apps.contains(&backup.app));
    let source = config.repository(Store::Installation)?;
    for (volume, backups) in [(stage.to_owned(), live), (super::deleted_projects::volume(stage), removed)] {
        crate::import::materialize_backups(&source, &backups, &volume, |_| Ok(())).await?;
    }
    for database in &databases {
        database.check_unchanged().await?;
    }
    Ok(databases)
}

pub(super) async fn materialize_app(
    config: &StorageConfig,
    stage: &Path,
    app: &str,
    missing: MissingBuild<'_>,
) -> Result<Vec<StoredDatabase>> {
    let scratch = TemporaryDirectory::create(stage, ".bucket-app-")?;
    let target = scratch.0.join("materialized");
    let (main, mut recovery) =
        StoredDatabase::recover(config, Store::App(app), &scratch.0.join("database.sqlite")).await?;
    let package = repository::materialize_validated_cut(&mut recovery, &target, app).await?;
    recovery.relocate_database(&layout::database(&target, app))?;
    let mut databases = vec![main];
    for kind in auxiliary::KINDS {
        // The cut holds an older image of each auxiliary database. Its own head has the current one.
        let path = auxiliary::path(&target, app, kind)?;
        konae_backup::sqlite_files::remove_database(&path)?;
        databases.push(StoredDatabase::recover(config, Store::Auxiliary(app, kind), &path).await?.0);
    }
    repository::install(&layout::folder(&target, app), &layout::folder(stage, app))?;
    if layout::dist(stage, app).try_exists()? {
        return Ok(databases);
    }
    let reference = &package.metadata["publishedBuild"];
    if reference.is_object() {
        let source = config.repository(Store::App(app))?;
        build::restore(&source, stage, app, reference).await?;
        build::materialize_static(&source, stage, app, &reference.to_string()).await?;
    } else if let MissingBuild::CopyFrom(volume) = missing {
        copy_installed_build(volume, stage, app)?;
    }
    Ok(databases)
}

pub(super) fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    konae_backup::copy_tree_with(from, to, &mut |entry, to| {
        if entry.path().is_dir() {
            return Ok(true);
        }
        fs::copy(entry.path(), to)?;
        Ok(false)
    })
}

fn copy_installed_build(volume: &Path, stage: &Path, app: &str) -> Result<()> {
    ensure!(
        layout::dist(volume, app).is_dir(),
        "The bucket has no build of app {app} and this volume has none either. Deploy the app again, then retry."
    );
    for folder in [layout::dist, layout::server] {
        if folder(volume, app).is_dir() {
            copy_tree(&folder(volume, app), &folder(stage, app))?;
        }
    }
    repository::verify_installed_build(stage, app)?;
    crate::optional_file(fs::remove_file(layout::private(stage, app).join(source_objects::REBUILD_PENDING)))?;
    Ok(())
}

/// These rows name objects in the bucket they were started in, and nothing
/// else can finish them.
fn refuse_unfinished_work(db: &Connection) -> Result<()> {
    for (table, work) in [
        ("installation_app_imports", "an app import"),
        ("installation_app_publications", "a publication"),
        ("installation_historical_restore", "a restore of a copy"),
    ] {
        if crate::exact_table_exists(db, table)?
            && db.query_row(&format!("SELECT EXISTS(SELECT 1 FROM {table})"), [], |row| row.get::<_, bool>(0))?
        {
            bail!(
                "The installation has not finished {work}. Start Konae on this volume so it can finish, stop it and try again."
            );
        }
    }
    Ok(())
}
