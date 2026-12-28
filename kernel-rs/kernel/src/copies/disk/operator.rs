use super::*;
use crate::{app_recovery::auxiliary, installation::saved_sources};

pub(crate) async fn command(installation: &Installation) -> Result<()> {
    let startup = crate::Startup::from_env()?;
    let root = &startup.data_root;
    let args: Vec<_> = std::env::args().skip(2).collect();
    let words: Vec<_> = args.iter().map(String::as_str).collect();
    if words == ["status"] {
        let id = Config::read()?.check(root)?;
        println!(
            "{}",
            crate::optional_file(fs::read_to_string(root.join(STATUS)))?
                .unwrap_or_else(|| json!({"state":"pending","repository":id}).to_string())
        );
        return Ok(());
    }
    if words == ["activate"] {
        return activate_disk(root, installation).await;
    }
    if words == ["to-s3"] {
        return bootstrap(&startup, installation).await;
    }
    if let ["retire", rest @ ..] = words.as_slice() {
        let confirm = match rest {
            [] => None,
            ["--confirm", digest] => Some(*digest),
            _ => bail!("Usage: storage-migrate retire [--confirm DIGEST]"),
        };
        let _lock = file_store::hold_while_stopped(root, "storage-migrate retire")?;
        check_activation(root)?;
        return layout_retirement::retire(root, confirm).await;
    }
    let _lock = file_store::hold_kernel_lock(root)?;
    match words.as_slice() {
        ["to-disk", dir, scope] => {
            migrate(&startup, installation, Path::new(dir), Some(scope)).await?
        }
        ["stage-s3", dir] => match StorageConfig::from_env()? {
            Some(config) => stage_bucket(root, installation, &config, Path::new(dir)).await?,
            None => migrate(&startup, installation, Path::new(dir), None).await?,
        },
        ["restore", id, point] => restore(root, installation, id, point).await?,
        ["init"] => {
            ensure_empty(root)?;
            let c = Config::read()?;
            let id = uuid::Uuid::new_v4().simple().to_string();
            authority::initialize(root, &c, &id)?;
            c.enroll(root, root, &id).await?;
            println!("{id}");
        }
        ["inspect", id, point] => inspect(installation, id, point).await?,
        ["extract", id, point, folder] => {
            extract(installation, id, point, Path::new(folder)).await?
        }
        ["points", id] => {
            let c = Config::read()?;
            let source = c.source(id)?;
            println!(
                "{}",
                json!(
                    Repository::new(&source, id, &c.remote.key)?
                        .points()
                        .await?
                )
            );
        }
        ["sync"] => {
            ensure!(recovery::hold(root).is_none(), "Reconcile before syncing.");
            let c = Config::read()?;
            let id = c.check(root)?;
            let state = crate::state_from_env(
                &startup,
                installation.clone(),
                &crate::operator::mail_key(root)?,
                Vec::new(),
                None,
            )
            .await?
            .0;
            flush_revocations(root, &c, &id).await?;
            sync(&state, &c, &id).await?;
        }
        _ => bail!(
            "storage-migrate init | status | sync | points REPOSITORY | inspect REPOSITORY POINT | extract REPOSITORY POINT DIR | to-disk DIR SCOPE | activate | stage-s3 DIR | to-s3 | retire [--confirm DIGEST] | restore REPOSITORY POINT"
        ),
    }
    Ok(())
}

fn validate(stage: &Path, installation: &Installation) -> Result<()> {
    ensure!(
        crate::installation::database::path(stage).is_file(),
        "Missing installation database."
    );
    check_databases(stage, installation)?;
    validation::check_restored_cut(stage, installation, &Default::default())
}

/// Folds every journal into its database. The manifest names each file of the
/// stage, and the next connection to close would remove a journal it names.
fn close_databases(stage: &Path) -> Result<()> {
    let mut databases = vec![crate::installation::database::path(stage)];
    for volume in [stage, &deleted_projects::volume(stage)] {
        for app in deleted_projects::names(&layout::apps(volume))? {
            databases.push(layout::database(volume, &app));
            for kind in auxiliary::KINDS {
                databases.push(auxiliary::path(volume, &app, kind)?);
            }
        }
    }
    for path in databases.iter().filter(|path| path.is_file()) {
        Connection::open(path)?.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        ensure!(!konae_backup::sqlite_files::sidecars(path).any(|file| file.exists()),
            "Another process has {} open.", path.display());
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Purpose {
    ServeFromDisk,
    ConvertLayout,
}

fn clear_remote_bindings(stage: &Path, purpose: Purpose) -> Result<()> {
    let mut db = Connection::open(crate::installation::database::path(stage))?;
    let tx = db.transaction()?;
    for table in [
        "installation_storage_apps",
        "installation_storage_pending_apps",
        "installation_storage_auxiliary",
        "installation_app_catalog",
        "installation_app_routes",
        "installation_configuration",
        "installation_storage_conversion",
        "installation_layout_conversion",
    ] {
        if crate::exact_table_exists(&tx, table)? {
            let kept = if purpose == Purpose::ConvertLayout && crate::table_has_column(&tx, table, "deleted_at_ms")? {
                " WHERE deleted_at_ms IS NULL"
            } else {
                ""
            };
            tx.execute(&format!("DELETE FROM {table}{kept}"), [])?;
        }
    }
    // Only a conversion stages the source documents and the backups of deleted projects.
    if purpose == Purpose::ServeFromDisk {
        crate::app_data::clear_existing_tables(&tx, &["source_versions"])?;
        if crate::exact_table_exists(&tx, "installation_deleted_projects")?
            && crate::exact_table_exists(&tx, "installation_app_import_backups")? {
            tx.execute("DELETE FROM installation_app_import_backups
                        WHERE app_id IN (SELECT app FROM installation_deleted_projects)", [])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn open_destination(root: &Path, destination: &Path) -> Result<(file_store::StoppedVolume, PathBuf, Staging)> {
    let resolved = blocks::resolve_existing_ancestors(&std::path::absolute(destination)?)?;
    let origin = root.canonicalize()?;
    ensure!(
        !resolved.starts_with(&origin) && !origin.starts_with(&resolved),
        "Use a separate destination."
    );
    let target = file_store::hold_while_stopped(destination, "storage-migrate")?;
    ensure_empty(destination)?;
    let dest = destination.canonicalize()?;
    ensure!(
        !dest.starts_with(&origin) && !origin.starts_with(&dest),
        "Use a separate destination."
    );
    let stage = Staging(dest.join(format!(".restore-{}", uuid::Uuid::new_v4())));
    Ok((target, dest, stage))
}

/// Stages an installation whose bucket is on layout 1. It reads the bucket
/// and never writes to it.
async fn stage_bucket(
    root: &Path, installation: &Installation, config: &StorageConfig, destination: &Path,
) -> Result<()> {
    use konae_backup::database_log::BucketLayout;
    match crate::app_recovery::storage::enrolled_layout(root)? {
        Some(BucketLayout::V1) if !config.bootstrap => {}
        Some(BucketLayout::V2) => bail!("This installation is already on layout 2. There is nothing to stage."),
        _ => bail!("Expected a confirmed S3 installation without bootstrap. Start Konae on this volume first."),
    }
    ensure!(!config.moved().await?,
        "This installation already moved to one folder per app. To convert this volume again, first delete installation/ and apps/ from the bucket.");
    crate::app_recovery::storage::validate_admission(root, Some(config))?;
    ensure!(recovery::hold(root).is_none(), "Reconcile the source before migration.");
    let (_target, dest, stage) = open_destination(root, destination)?;
    crate::private_dir_builder().create(&stage.0)?;
    let conversion = layout_conversion::Conversion::stage(root, config, &stage.0).await?;
    clear_remote_bindings(&stage.0, Purpose::ConvertLayout)?;
    conversion.write(&Connection::open(crate::installation::database::path(&stage.0))?)?;
    let local = local_only::carry(root, &stage.0, &conversion.apps())?;
    validate(&stage.0, installation)?;
    close_databases(&stage.0)?;
    let manifest = Manifest::capture(&stage.0, now_ms())?;
    crate::write_atomic(&stage.0.join(RETURN), &serde_json::to_vec(&manifest)?).await?;
    install_stage(stage, &dest)?;
    validation::check_materialized(&dest, &manifest.files)?;
    let deleted = deleted_projects::names(&layout::apps(&deleted_projects::volume(&dest)))?.len();
    println!("{}", json!({"repository":null,"files":manifest.files.len(),
        "openedApps":conversion.apps().len() - deleted,"deletedApps":deleted,
        "skippedProjects":deleted_projects::skipped(&dest)?,
        "localOnly":local.carried,"leftBehind":local.left_behind}));
    Ok(())
}

async fn migrate(
    startup: &crate::Startup,
    installation: &Installation,
    destination: &Path,
    to_disk: Option<&str>,
) -> Result<()> {
    let root = &startup.data_root;
    let storage = StorageConfig::from_env()?;
    let target = match to_disk {
        Some(scope) => {
            let remote = storage
                .as_ref()
                .context("Use the existing synchronous storage settings.")?;
            ensure!(
                !remote.bootstrap && root.join(".s3-storage-enrollment").is_file(),
                "Expected a confirmed S3 installation without bootstrap."
            );
            ensure!(
                matches!(scope, "databases" | "assets" | "all"),
                "Expected databases, assets or all."
            );
            Some(Config {
                remote: remote.clone(),
                scope: scope.into(),
                interval: 60,
            })
        }
        None => {
            Config::read()?.check(root)?;
            None
        }
    };
    ensure!(
        recovery::hold(root).is_none(),
        "Reconcile the source before migration."
    );
    let (_target, dest, stage) = open_destination(root, destination)?;
    let state = crate::state_from_env(
        startup,
        installation.clone(),
        &crate::operator::mail_key(root)?,
        Vec::new(),
        None,
    )
    .await?
    .0;
    let mut handles = Vec::new();
    let mut heads = Vec::new();
    if let Some(remote) = &storage {
        let apps = crate::app_recovery::storage::confirmed_apps_for_copy(root)?;
        for id in &apps {
            handles.push(
                state
                    .open_app(id)
                    .await?
                    .context("Missing app enrollment.")?,
            );
            state.app_recovery.verify_available(id).await?;
        }
        let stores = std::iter::once(Store::Installation).chain(apps.iter().flat_map(|app| Store::of_app(app)));
        for store in stores {
            let repo = remote.repository(store)?;
            let head = repo.capture_confirmed_head().await?;
            heads.push((repo, head));
        }
        crate::installation::source_objects::restore_all(
            root,
            &crate::installation::app_catalog::deleted_apps(&state).await?,
            false,
        )
        .await?;
    }
    crate::private_dir_builder().create(&stage.0)?;
    let (_, files) = cut::stage_with_storage(
        &state,
        &stage.0,
        &HashMap::new(),
        &mut cut::SourceCache::default(),
        None,
        true,
    )
    .await?;
    for file in files {
        ensure!(
            checksum_file(&stage.0.join(&file.path))? == (file.size, file.digest),
            "Incorrect staged blob."
        );
    }

    if let Some(remote) = storage {
        for app in crate::app_recovery::storage::confirmed_apps_for_copy(root)? {
            if !layout::dist(&stage.0, &app).try_exists()? {
                let record = crate::installation::app_catalog::confirmed_build(
                    &Connection::open(crate::installation::database::path(&stage.0))?,
                    &app,
                    None,
                )?
                .context("Restore the published build before migrating.")?;
                crate::app_recovery::build::materialize_static(
                    &remote.repository(Store::App(&app))?,
                    &stage.0,
                    &app,
                    &record,
                )
                .await?;
            }
            crate::installation::source_objects::stage_release(root, &stage.0, &app).await?;
        }
        clear_remote_bindings(&stage.0, Purpose::ServeFromDisk)?;
    }
    validate(&stage.0, installation)?;
    for (repo, head) in heads {
        ensure!(
            head.same_generation_and_contents(&repo.capture_confirmed_head().await?),
            "An S3 writer or its data changed during migration. Keep the source offline and stage again."
        );
    }
    let _grant = if target.is_some() {
        Some(authority::lock(&dest)?)
    } else {
        None
    };
    let repository = if let Some(c) = &target {
        let id = uuid::Uuid::new_v4().simple().to_string();
        authority::initialize(&dest, c, &id)?;
        if c.scope == "all" {
            authority::capture(
                &stage.0,
                &authority::position(&authority::check(&dest, c, &id)?),
            )?;
        }
        Some(id)
    } else {
        close_databases(&stage.0)?;
        None
    };
    let manifest = Manifest::capture(&stage.0, now_ms())?;
    if let (Some(c), Some(id)) = (&target, &repository) {
        crate::write_atomic(&stage.0.join(PENDING), &serde_json::to_vec(&manifest)?).await?;
        c.enroll(&dest, &stage.0, id).await?;
    } else {
        crate::write_atomic(&stage.0.join(RETURN), &serde_json::to_vec(&manifest)?).await?;
    }
    install_stage(stage, &dest)?;
    validation::check_materialized(&dest, &manifest.files)?;
    println!(
        "{}",
        json!({"repository":repository,"files":manifest.files.len(),"openedApps":handles.len()})
    );
    Ok(())
}

async fn restore(root: &Path, installation: &Installation, id: &str, point: &str) -> Result<()> {
    let c = Config::read()?;
    ensure!(
        c.scope == "all",
        "Partial points cannot restore an installation."
    );
    ensure_empty(root)?;
    let source = c.source(id)?;
    let repo = Repository::new(&source, id, &c.remote.key)?;
    let stage = Staging(root.join(format!(".restore-{}", uuid::Uuid::new_v4())));
    let scope = Scope(installation, &c.scope);
    let point = repo.open(point, &scope).await?;
    let manifest = point.inventory();
    let result = repo.restore(&point, &stage.0).await;
    point.close().await?;
    result?;
    validation::check_materialized(&stage.0, &manifest.files)?;
    validate(&stage.0, installation)?;
    invalidate_sessions(&stage.0, installation)?;
    let generation = uuid::Uuid::new_v4().simple().to_string();
    c.enroll(root, &stage.0, &generation).await?;
    authority::hold(root, &stage.0, &c, &generation, installation)?;
    install_stage(stage, root)?;
    println!("Recovered into maintenance. New repository {generation}.");
    Ok(())
}

fn install_stage(mut stage: Staging, destination: &Path) -> Result<()> {
    // After the first rename only activate may retire the incomplete-restore marker.
    #[cfg(unix)]
    for name in crate::installation::configuration::FILES {
        use std::os::unix::fs::PermissionsExt;
        let path = stage.0.join(name);
        if path.try_exists()? {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
    }
    let path = std::mem::take(&mut stage.0);
    activate(&path, destination, sync_path)
}

async fn inspect(installation: &Installation, id: &str, point: &str) -> Result<()> {
    let c = Config::read()?;
    let source = c.source(id)?;
    let repo = Repository::new(&source, id, &c.remote.key)?;
    let scope = Scope(installation, &c.scope);
    let point = repo.open(point, &scope).await?;
    let manifest = point.inventory();
    point.close().await?;
    println!("{}", serde_json::to_string(&manifest)?);
    Ok(())
}

const RETURN: &str = ".restore-disk-to-s3";

const RESTAGE: &str = "This directory is not the one that stage-s3 wrote, or an interrupted to-s3 already changed it. The source is unchanged. Put back the copy you made after stage-s3, or run stage-s3 again into an empty directory, then run to-s3 there.";

async fn bootstrap(startup: &crate::Startup, installation: &Installation) -> Result<()> {
    use crate::app_recovery::storage;
    let root = &startup.data_root;
    let _lock = file_store::hold_while_stopped(root, "storage-migrate to-s3")?;
    let config =
        StorageConfig::from_env()?.context("Set the new synchronous storage configuration.")?;
    ensure!(config.bootstrap, "Use KONAE_STORAGE_BOOTSTRAP=1 to create the installation in the bucket.");
    let receipt = root.join(RETURN);
    let manifest: Manifest = serde_json::from_slice(
        &fs::read(&receipt).context("Use a new storage-migrate stage-s3 destination.")?,
    )?;
    refuse_other_stages(root, RETURN)?;
    let enrolled = storage::enrolled_layout(root)?.is_some();
    if config.repository(Store::Installation)?.has_head().await? {
        ensure!(enrolled,
            "The bucket already holds an installation. Start Konae on an empty volume to recover it.");
        return finish_bootstrap(root, &config, &receipt).await;
    }
    ensure!(!enrolled && !root.join(MARKER).try_exists()?, RESTAGE);
    validation::check_materialized(root, &manifest.files).context(RESTAGE)?;
    validate(root, installation)?;
    let staged = layout_conversion::Conversion::read(&Connection::open(crate::installation::database::path(root))?)?;
    if staged.as_ref().is_some_and(|conversion| !conversion.is_in(&config.s3)) {
        eprintln!("Warning: stage-s3 read another bucket, so to-s3 does not check whether the installation wrote to it since.");
    }
    let conversion = staged.filter(|conversion| conversion.is_in(&config.s3));
    if let Some(conversion) = &conversion {
        conversion.check_source_unchanged(&config).await?;
    }
    let claim = layout_conversion::Claim::take(&config, conversion.is_some()).await?;
    config.require_enforced_conditions().await?;
    file_store::upload_again(root, &config.s3).await?;
    deleted_projects::store(&config, root).await?;
    saved_sources::store(&config, root).await?;
    crate::import::seal_local_backups(
        &config.repository(Store::Installation)?, root, &[root, &deleted_projects::volume(root)]).await?;
    let state = crate::server::enroll_staged_apps(startup, installation.clone(), &config).await?;
    for app in storage::confirmed_apps_for_copy(root)? {
        state.app_recovery.verify_available(&app).await?;
        ensure!(
            crate::installation::app_catalog::has_recoverable_build(root, &app)?,
            "Missing remote build for {app}."
        );
    }
    if let Some(conversion) = &conversion {
        conversion.check_source_unchanged(&config).await?;
    }
    claim.check_held().await?;
    storage::commit_installation(root, &state.app_recovery, &config).await?;
    // Another volume can start at once only if this one gives up its leases.
    state.shutdown_exporters().await;
    if let Some(installation) = state.app_recovery.database(storage::INSTALLATION_ID) {
        installation.close().await?;
    }
    if let Err(taken) = claim.check_held().await {
        // The other to-s3 may have deleted objects that this head names.
        config.repository(Store::Installation)?.retire_head().await?;
        return Err(taken);
    }
    finish_bootstrap(root, &config, &receipt).await
}

/// The installation head exists, so the bucket is complete and any volume can
/// recover it. Only the marks of the conversion are left.
async fn finish_bootstrap(root: &Path, config: &StorageConfig, receipt: &Path) -> Result<()> {
    layout_conversion::release_claim(config).await?;
    for staged in [deleted_projects::volume(root), saved_sources::folder(root)] {
        crate::optional_file(fs::remove_dir_all(staged))?;
    }
    local_only::install(root)?;
    fs::remove_file(receipt)?;
    sync_path(root)?;
    println!("Synchronous storage enrolled. Unset bootstrap and verify from a clean volume.");
    Ok(())
}

fn refuse_other_stages(root: &Path, expected: &str) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let name = entry?.file_name();
        ensure!(
            !name.to_string_lossy().starts_with(".restore-") || name == expected,
            "Incomplete migration. Stage into a new volume."
        );
    }
    Ok(())
}

async fn extract(installation: &Installation, id: &str, point: &str, folder: &Path) -> Result<()> {
    let c = Config::read()?;
    let source = c.source(id)?;
    let repo = Repository::new(&source, id, &c.remote.key)?;
    ensure!(!folder.try_exists()?, "Use a new extraction directory.");
    let scope = Scope(installation, &c.scope);
    let point = repo.open(point, &scope).await?;
    let stage = Staging(folder.with_file_name(format!(".restore-{}", uuid::Uuid::new_v4())));
    let result = repo.restore(&point, &stage.0).await;
    let inventory = point.inventory();
    point.close().await?;
    result?;
    validation::check_materialized(&stage.0, &inventory.files)?;
    fs::write(
        stage.0.join(".restore-extracted-files"),
        b"Offline extraction only. Use storage-migrate restore for service.",
    )?;
    sync_tree(&stage.0)?;
    fs::rename(&stage.0, folder)?;
    Ok(())
}

const PENDING: &str = ".restore-disk-pending";

async fn activate_disk(root: &Path, installation: &Installation) -> Result<()> {
    let _volume = file_store::hold_while_stopped(root, "storage-migrate activate")?;
    let c = Config::read()?;
    let id = c.check(root)?;
    let pending = root.join(PENDING);
    refuse_other_stages(root, PENDING)?;
    let mut manifest: Manifest =
        serde_json::from_slice(&fs::read(&pending).context("Expected a staged disk migration.")?)?;
    validation::check_materialized(root, &manifest.files)?;
    validate(root, installation)?;
    let scope = Scope(installation, &c.scope);
    manifest.files.retain(|file| scope.allows(&file.path));
    let source = c.source(&id)?;
    let repo = Repository::new(&source, &id, &c.remote.key)?;
    let stats = repo
        .publish(root, &manifest, &scope, DEFAULT_PAGES, &HashMap::new())
        .await?;
    let point = repo.open(&manifest.copy_id, &scope).await?;
    clean_staging(root)?;
    crate::private_dir_builder()
        .recursive(true)
        .create(root.join(".disk-staging"))?;
    let check = Staging(
        root.join(".disk-staging")
            .join(uuid::Uuid::new_v4().to_string()),
    );
    let result = repo.restore(&point, &check.0).await;
    point.close().await?;
    result?;
    validation::check_materialized(&check.0, &manifest.files)?;
    if c.scope == "all" {
        validate(&check.0, installation)?;
    }
    let report = json!({"state":"confirmed","scope":c.scope,"repository":id,"confirmedAt":now_ms(),
        "point":{"id":manifest.copy_id,"cutAt":manifest.created_at,"files":manifest.files.len(),"stats":stats}});
    crate::write_atomic(&root.join(STATUS), &serde_json::to_vec(&report)?).await?;
    fs::remove_file(pending)?;
    if c.scope == "all" {
        fs::remove_file(root.join(authority::POSITION))?;
    }
    sync_path(root)?;
    println!("{report}");
    Ok(())
}
