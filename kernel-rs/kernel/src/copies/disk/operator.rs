use super::*;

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
    let _lock = file_store::hold_kernel_lock(root)?;
    match words.as_slice() {
        ["to-disk", dir, scope] => {
            migrate(&startup, installation, Path::new(dir), Some(scope)).await?
        }
        ["stage-s3", dir] => migrate(&startup, installation, Path::new(dir), None).await?,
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
            "storage-migrate init | status | sync | points REPOSITORY | inspect REPOSITORY POINT | extract REPOSITORY POINT DIR | to-disk DIR SCOPE | activate | stage-s3 DIR | to-s3 | restore REPOSITORY POINT"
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

fn clear_remote_bindings(stage: &Path) -> Result<()> {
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
        "source_versions",
    ] {
        if crate::exact_table_exists(&tx, table)? {
            tx.execute(&format!("DELETE FROM {table}"), [])?;
        }
    }
    tx.commit()?;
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
    let resolved = blocks::resolve_existing_ancestors(&std::path::absolute(destination)?)?;
    let origin = root.canonicalize()?;
    ensure!(
        !resolved.starts_with(&origin) && !origin.starts_with(&resolved),
        "Use a separate destination."
    );
    let _target = file_store::hold_while_stopped(destination, "storage-migrate")?;
    ensure_empty(destination)?;
    let dest = destination.canonicalize()?;
    ensure!(
        !dest.starts_with(&origin) && !origin.starts_with(&dest),
        "Use a separate destination."
    );
    let stage = Staging(dest.join(format!(".restore-{}", uuid::Uuid::new_v4())));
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
        let mut identities = vec![crate::app_recovery::storage::INSTALLATION_ID.to_owned()];
        for app in &apps {
            use crate::app_recovery::auxiliary::{Kind, identity};
            identities.push(app.clone());
            for kind in [Kind::Identity, Kind::Usage, Kind::Secrets] {
                identities.push(identity(app, kind)?);
            }
        }
        for identity in identities {
            let repo = remote.repository(&identity)?;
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
                    &remote.repository(&app)?,
                    &stage.0,
                    &app,
                    &record,
                )
                .await?;
            }
            crate::installation::source_objects::stage_release(root, &stage.0, &app).await?;
        }
        clear_remote_bindings(&stage.0)?;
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

async fn bootstrap(startup: &crate::Startup, installation: &Installation) -> Result<()> {
    let root = &startup.data_root;
    let _lock = file_store::hold_while_stopped(root, "storage-migrate to-s3")?;
    let config =
        StorageConfig::from_env()?.context("Set the new synchronous storage configuration.")?;
    ensure!(
        config.bootstrap && crate::env("KONAE_STORAGE_PUBLISHED_BUILDS", "") == "*",
        "Use KONAE_STORAGE_BOOTSTRAP=1 and KONAE_STORAGE_PUBLISHED_BUILDS=* to include every published build."
    );
    let receipt = root.join(RETURN);
    let manifest: Manifest = serde_json::from_slice(
        &fs::read(&receipt).context("Use a new storage-migrate stage-s3 destination.")?,
    )?;
    ensure!(
        !root.join(MARKER).try_exists()? && !root.join(".s3-storage-enrollment").try_exists()?,
        "Use an unmodified staging directory."
    );
    validation::check_materialized(root, &manifest.files)?;
    validate(root, installation)?;
    let client = file_store::s3_client(&config.s3);
    ensure!(
        list_s3_keys(&client, &config.s3.bucket, "")
            .await?
            .is_empty(),
        "Use an empty bucket. The source must stay intact."
    );
    file_store::convert_files(root, &file_store::LocalFolder::new(root), &config.s3).await?;
    let state = crate::state_from_env(
        startup,
        installation.clone(),
        &crate::operator::mail_key(root)?,
        Vec::new(),
        None,
    )
    .await?
    .0;
    for app in crate::app_recovery::storage::confirmed_apps_for_copy(root)? {
        state.app_recovery.verify_available(&app).await?;
        ensure!(
            crate::installation::app_catalog::has_recoverable_build(root, &app)?,
            "Missing remote build for {app}."
        );
    }
    fs::remove_file(receipt)?;
    sync_path(root)?;
    println!("Synchronous storage enrolled. Unset bootstrap and verify from a clean volume.");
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
    for entry in fs::read_dir(root)? {
        let name = entry?.file_name();
        ensure!(
            !name.to_string_lossy().starts_with(".restore-") || name == PENDING,
            "Incomplete migration. Stage into a new volume."
        );
    }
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
