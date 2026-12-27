use super::{AppState, CopyKey, Installation, Manifest, Source, StagedCopy, Target};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream};
use konae_backup::{
    ManifestFile, PathScope,
    blocks::{DEFAULT_PAGES, Repository, VerifiedPoint, valid_repository},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};

#[cfg(test)]
static INTERRUPT_BEFORE_INSTALLATION_POINT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(super) fn interrupt_before_installation_point_once() {
    INTERRUPT_BEFORE_INSTALLATION_POINT.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub(super) const APP_POINTS_FILE: &str = ".konae/copy-v3-app-points.json";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AppPoints {
    pub(super) version: u8,
    pub(super) installation_copy: String,
    pub(super) apps: BTreeMap<String, String>,
    #[serde(default)]
    sources: BTreeMap<String, AppSources>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AppSources {
    pub(super) draft: String,
    pub(super) released: String,
}

pub(super) fn source_references_for_app(root: &Path, app: &str) -> Result<Option<AppSources>> {
    ensure!(crate::runtime::valid_app_id(app), "Invalid app source reference identity.");
    let path = crate::installation::database::path(root);
    if !path.is_file() {
        return Ok(None);
    }
    let database = crate::installation::database::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let references = if crate::table_exists(&database, "source_versions")? {
        let draft: Option<String> = database.query_row(
            "SELECT reference FROM source_versions WHERE project=?1 AND kind='draft'",
            [app],
            |row| row.get(0),
        ).optional()?;
        let released: Option<String> = database.query_row(
            "SELECT reference FROM source_versions WHERE project=?1 AND kind='released'",
            [app],
            |row| row.get(0),
        ).optional()?;
        if let (Some(draft), Some(released)) = (draft, released) {
            ensure!(
                crate::is_lower_sha256(&draft) && crate::is_lower_sha256(&released),
                "App {app} has invalid saved source references."
            );
            Some(AppSources { draft, released })
        } else {
            None
        }
    } else {
        None
    };
    database.verified_read(references)
}

pub(super) struct AppRestoreReference {
    pub(super) point: String,
    pub(super) source_draft: String,
    pub(super) source_released: String,
}

pub(crate) fn identity(path: &Path) -> Option<&str> {
    if path.parent()?.file_name()? != "copies-v3" {
        return None;
    }
    path.file_name()?.to_str().filter(|id| valid_repository(id))
}

pub(crate) fn source_identity(source: &Source) -> Option<&str> {
    match source {
        Source::Directory(path) => identity(path),
        Source::S3 { prefix, .. } => identity(Path::new(prefix)),
    }
}

pub(super) struct InstallationScope<'a>(pub(super) &'a Installation);

impl PathScope for InstallationScope<'_> {
    fn allows(&self, path: &str) -> bool {
        self.0.holds(path) || path == APP_POINTS_FILE || super::portable::is_draft(path)
    }

    fn sqlite_image(&self, path: &str) -> bool {
        self.0.holds(path)
    }
}

pub(super) struct AppScope<'a>(pub(super) &'a str);

impl AppScope<'_> {
    fn prefix(&self) -> String {
        format!("apps/{}/", self.0)
    }

    fn is_database(&self, path: &str) -> bool {
        let Some(relative) = path.strip_prefix(&self.prefix()) else {
            return false;
        };
        let Some(name) = relative.strip_prefix("data/") else {
            return false;
        };
        crate::layout::DEPLOYMENT_DATABASES.contains(&name)
    }
}

impl PathScope for AppScope<'_> {
    fn allows(&self, path: &str) -> bool {
        let Some(relative) = path.strip_prefix(&self.prefix()) else {
            return false;
        };
        if relative == "konae.json"
            || ["app/", "assets/", "dist/", "server/", ".konae/"]
                .iter()
                .any(|prefix| relative.starts_with(prefix))
            || self.is_database(path)
        {
            return true;
        }
        if relative == "data/files/index.json" {
            return true;
        }
        relative
            .strip_prefix("data/files/")
            .and_then(|name| name.strip_suffix(".blob"))
            .is_some_and(crate::files::valid_file_id)
    }

    fn sqlite_image(&self, path: &str) -> bool {
        self.is_database(path)
    }
}

pub(super) fn child_source(source: &Source, namespace: &str) -> Source {
    match source {
        Source::Directory(root) => Source::Directory(root.join(namespace)),
        Source::S3 {
            client,
            bucket,
            prefix,
        } => Source::S3 {
            client: client.clone(),
            bucket: bucket.clone(),
            prefix: format!("{}/{}/", prefix.trim_end_matches('/'), namespace),
        },
    }
}

fn scoped_manifest(manifest: &Manifest, files: Vec<ManifestFile>) -> Manifest {
    Manifest {
        version: manifest.version,
        copy_id: manifest.copy_id.clone(),
        created_at: manifest.created_at,
        files,
        encryption: None,
        mac: None,
    }
}

fn same_files(left: &[ManifestFile], right: &[ManifestFile]) -> bool {
    let mut left = left
        .iter()
        .map(|file| (&file.path, file.size, &file.sha256))
        .collect::<Vec<_>>();
    let mut right = right
        .iter()
        .map(|file| (&file.path, file.size, &file.sha256))
        .collect::<Vec<_>>();
    left.sort();
    right.sort();
    left == right
}

async fn publish_child<'a>(
    source: &'a Source,
    identity: &'a str,
    key: &CopyKey,
    staging: &Path,
    manifest: &Manifest,
    scope: &dyn PathScope,
    reuse: bool,
) -> Result<VerifiedPoint<'a>> {
    ensure!(!manifest.files.is_empty(), "A split copy cannot publish an empty point.");
    let (active, previous) = key.block_keys();
    let repository = Repository::new(source, identity, active)?.with_previous(previous);
    if reuse
        && let Some(previous) = repository.points().await?.pop()
        && previous <= manifest.copy_id
    {
        let point = repository.open(&previous, scope).await?;
        if same_files(&point.inventory().files, &manifest.files) {
            let verification =
                staging.with_file_name(format!(".copy-reuse-check-{}", uuid::Uuid::new_v4()));
            let _scratch = super::Staging(verification.clone());
            let result = repository.restore(&point, &verification).await;
            if let Err(error) = result {
                point.close().await?;
                return Err(error.context(format!("Could not verify existing copy {previous} before reuse.")));
            }
            return Ok(point);
        }
        point.close().await?;
    }
    repository
        .publish(
            staging,
            manifest,
            scope,
            DEFAULT_PAGES,
            &std::collections::HashMap::new(),
        )
        .await?;
    let point = repository.open(&manifest.copy_id, scope).await?;
    ensure!(
        same_files(&point.inventory().files, &manifest.files),
        "Published copy {} has different files from its staged manifest.",
        manifest.copy_id
    );
    Ok(point)
}

fn app_id_from_path(path: &str) -> Option<&str> {
    Some(path.strip_prefix("apps/")?.split_once('/')?.0)
}

fn split_manifest(
    manifest: &Manifest,
    installation: &Installation,
) -> Result<(Manifest, Vec<(String, Manifest)>)> {
    let mut installation_files = Vec::new();
    let mut apps: BTreeMap<String, Vec<ManifestFile>> = BTreeMap::new();
    for file in &manifest.files {
        if let Some(app) = app_id_from_path(&file.path) {
            ensure!(
                crate::runtime::valid_app_id(app),
                "Invalid app ID in staged copy path {}.",
                file.path
            );
            apps.entry(app.to_owned()).or_default().push(file.clone());
        } else {
            ensure!(
                installation.holds(&file.path) || super::portable::is_draft(&file.path),
                "Unexpected installation copy path {}.",
                file.path
            );
            installation_files.push(file.clone());
        }
    }
    Ok((
        scoped_manifest(manifest, installation_files),
        apps.into_iter()
            .map(|(app, files)| (app, scoped_manifest(manifest, files)))
            .collect(),
    ))
}

#[derive(Debug)]
pub(super) struct AppJobFailures(pub(super) Vec<(String, anyhow::Error)>);

impl std::fmt::Display for AppJobFailures {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, (app, error)) in self.0.iter().enumerate() {
            if index != 0 {
                writeln!(formatter)?;
            }
            write!(formatter, "Could not publish copy for app {app}: {error:#}")?;
        }
        Ok(())
    }
}

impl std::error::Error for AppJobFailures {}

async fn publish_split(
    source: &Source,
    identity: &str,
    key: &CopyKey,
    staging: &Path,
    manifest: &Manifest,
    installation: &Installation,
) -> Result<()> {
    let (mut installation_manifest, apps) = split_manifest(manifest, installation)?;
    ensure!(
        !installation_manifest.files.is_empty(),
        "The split copy is missing its installation catalog."
    );
    let apps = apps.into_iter().map(|(app, manifest)| {
        let source = child_source(source, &format!("apps/{app}"));
        (app, manifest, source)
    }).collect::<Vec<_>>();
    let jobs = apps.iter().map(|(app, manifest, source)| async move {
        let outcome =
            publish_child(source, identity, key, staging, manifest, &AppScope(app), true).await;
        (app, outcome)
    }).collect::<Vec<_>>();
    let app_jobs = stream::iter(jobs)
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;

    let mut failures = Vec::new();
    let mut app_points = Vec::new();
    for (app, outcome) in app_jobs {
        match outcome {
            Ok(point) => app_points.push((app, point)),
            Err(error) => failures.push((app.to_owned(), error)),
        }
    }
    failures.sort_by(|(left, _), (right, _)| left.cmp(right));
    let installation_source = child_source(source, "installation");
    let publication = async {
        if !failures.is_empty() {
            return Err(AppJobFailures(failures).into());
        }
        let points = AppPoints {
            version: 1,
            installation_copy: manifest.copy_id.clone(),
            apps: app_points.iter().map(|(app, point)| {
                (app.to_string(), point.inventory().copy_id)
            }).collect(),
            sources: source_references(
                staging,
                &apps.iter().map(|(app, _, _)| app.clone()).collect::<Vec<_>>(),
            )?,
        };
        for (app, point) in &points.apps {
            ensure!(point <= &points.installation_copy, "App point {point} for {app} is newer than installation point {}.", points.installation_copy);
        }
        let bytes = serde_json::to_vec(&points)?;
        let path = staging.join(APP_POINTS_FILE);
        fs::create_dir_all(
            path.parent()
                .context("App point manifest has no parent directory.")?,
        )?;
        fs::write(&path, &bytes)?;
        installation_manifest.files.push(ManifestFile {
            path: APP_POINTS_FILE.to_owned(),
            size: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(&bytes)),
            home_copy: None,
        });

        // The child read reservations prevent collection until the signed
        // parent manifest records every exact point.
        #[cfg(test)]
        if INTERRUPT_BEFORE_INSTALLATION_POINT.swap(false, std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("Injected split publication interruption before installation point.");
        }
        publish_child(
            &installation_source,
            identity,
            key,
            staging,
            &installation_manifest,
            &InstallationScope(installation),
            false,
        ).await?.close().await?;
        Ok(())
    }.await;
    let mut releases = Vec::with_capacity(app_points.len());
    for (_, point) in app_points {
        releases.push(point.close());
    }
    let releases = stream::iter(releases)
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    publication?;
    for release in releases {
        release?;
    }
    Ok(())
}

fn source_references(staging: &Path, apps: &[String]) -> Result<BTreeMap<String, AppSources>> {
    let database = staging.join("konae.sqlite");
    let db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    if !crate::table_exists(&db, "source_versions")? {
        return Ok(BTreeMap::new());
    }
    let mut references = BTreeMap::new();
    for app in apps {
        let draft: Option<String> = db
            .query_row(
                "SELECT reference FROM source_versions WHERE project=?1 AND kind='draft'",
                [app],
                |row| row.get(0),
            )
            .optional()?;
        let released: Option<String> = db
            .query_row(
                "SELECT reference FROM source_versions WHERE project=?1 AND kind='released'",
                [app],
                |row| row.get(0),
            )
            .optional()?;
        if let (Some(draft), Some(released)) = (draft, released) {
            ensure!(
                crate::is_lower_sha256(&draft) && crate::is_lower_sha256(&released),
                "App {app} has invalid saved source references."
            );
            references.insert(app.clone(), AppSources { draft, released });
        }
    }
    Ok(references)
}

async fn retained_app_points(
    source: &Source,
    identity: &str,
    key: &CopyKey,
    staging: &Path,
    installation: &Installation,
    current: &str,
) -> Result<Option<RetainedAppPoints>> {
    let install_source = child_source(source, "installation");
    let (active, previous) = key.block_keys();
    let repository = Repository::new(&install_source, identity, active)?.with_previous(previous);
    let points = repository.points().await?;
    let mut retained = RetainedAppPoints {
        installation_points: points,
        protected: BTreeMap::new(),
        current: BTreeMap::new(),
    };
    for install_id in &retained.installation_points {
        let point = repository
            .open(&install_id, &InstallationScope(installation))
            .await?;
        if point
            .inventory()
            .files
            .iter()
            .any(|file| file.path == APP_POINTS_FILE)
        {
            let restored_to =
                staging.with_file_name(format!(".copy-parent-points-{}", uuid::Uuid::new_v4()));
            let _scratch = super::Staging(restored_to.clone());
            let restored = repository.restore(&point, &restored_to).await;
            point.close().await?;
            restored.with_context(|| {
                format!(
                    "Could not read app references from retained installation point {install_id}."
                )
            })?;
            let points: AppPoints =
                serde_json::from_slice(&fs::read(restored_to.join(APP_POINTS_FILE))?)
                    .with_context(|| {
                        format!(
                            "Invalid app references in retained installation point {install_id}."
                        )
                    })?;
            let install_at = konae_backup::parse_copy_id(&install_id)
                .context("Invalid retained installation point ID.")?;
            ensure!(
                points.version == 1 && points.installation_copy == *install_id,
                "App references do not match retained installation point {install_id}."
            );
            for (app, app_id) in points.apps {
                ensure!(
                    crate::runtime::valid_app_id(&app),
                    "Invalid app ID in retained point references."
                );
                ensure!(
                    konae_backup::parse_copy_id(&app_id).is_some_and(|at| at <= install_at),
                    "Retained app point {app_id} is newer than installation point {install_id}."
                );
                if install_id == current {
                    retained.current.insert(app.clone(), app_id.clone());
                }
                retained.protected.entry(app).or_default().push(app_id);
            }
        } else {
            // Older parents resolve their children by time, with no exact
            // reference list to protect during collection.
            point.close().await?;
            return Ok(None);
        }
    }
    Ok(Some(retained))
}

struct RetainedAppPoints {
    installation_points: Vec<String>,
    protected: BTreeMap<String, Vec<String>>,
    current: BTreeMap<String, String>,
}

pub(super) fn resolve_existing_ancestors(path: &Path) -> Result<std::path::PathBuf> {
    let path = std::path::absolute(path)?;
    let mut resolved = std::path::PathBuf::new();
    for component in path.components() {
        if component == std::path::Component::ParentDir {
            resolved.pop();
            continue;
        }
        resolved.push(component);
        if crate::optional_file(resolved.symlink_metadata())?.is_some() {
            resolved = resolved.canonicalize()?;
        }
    }
    Ok(resolved)
}

pub(super) fn targets(data: &Path, s3: bool, keyed: bool) -> Result<Vec<Target>> {
    let mut targets = Vec::new();
    let directory = crate::file_store::env_var("KONAE_COPY_V3_DIR");
    let remote = crate::file_store::env_var("KONAE_COPY_V3_S3");
    if let Some(directory) = directory {
        let path = std::path::absolute(directory)?;
        let id = identity(&path)
            .context("KONAE_COPY_V3_DIR must end in copies-v3/<32 lowercase hex digits>.")?;
        ensure!(
            Some(id) != remote.as_deref(),
            "Give each v3 repository its own ID."
        );
        let data = resolve_existing_ancestors(data)?;
        let actual = resolve_existing_ancestors(&path)?;
        for component in actual.components() {
            if let Some(name) = component.as_os_str().to_str() {
                ensure!(
                    !name.starts_with(".partial-") && super::parse_copy_id(name).is_none(),
                    "A legacy cleaner can remove the ancestor {name} of this v3 directory."
                );
            }
        }
        ensure!(
            identity(&actual) == Some(id),
            "The resolved v3 directory must retain its repository ID."
        );
        ensure!(
            !actual.starts_with(&data)
                && !data.starts_with(&actual)
                && !path
                    .components()
                    .any(|part| part == std::path::Component::ParentDir),
            "Choose a v3 repository outside the data directory."
        );
        targets.push(Target::BlocksDirectory(actual));
    }
    if let Some(id) = remote {
        ensure!(
            s3 && valid_repository(&id),
            "KONAE_COPY_V3_S3 requires a configured copy bucket and a 32-digit lowercase hex repository ID."
        );
        targets.push(Target::BlocksS3 {
            prefix: format!("copies-v3/{id}/"),
        });
    }
    ensure!(
        targets.is_empty() || keyed,
        "Set KONAE_COPY_SECRET for v3 copies."
    );
    Ok(targets)
}

pub(crate) fn source(
    target: &Target,
    client: Option<&aws_sdk_s3::Client>,
    bucket: &str,
) -> Result<Source> {
    Ok(match target {
        Target::BlocksDirectory(path) => Source::Directory(path.clone()),
        Target::BlocksS3 { prefix } => Source::S3 {
            client: client.cloned().context("S3 is not configured.")?,
            bucket: bucket.into(),
            prefix: prefix.clone(),
        },
        _ => anyhow::bail!("Expected a v3 target."),
    })
}

fn repository<'a>(state: &AppState, source: &'a Source) -> Result<Repository<'a>> {
    let key = state
        .copies
        .key()
        .context("Set KONAE_COPY_SECRET for v3 copies.")?;
    let (active, previous) = key.block_keys();
    Ok(Repository::new(
        source,
        source_identity(source).context("Invalid v3 repository path.")?,
        active,
    )?
    .with_previous(previous))
}

pub(super) async fn prune(state: &AppState, target: &Target, current: &str) -> Result<usize> {
    let source = source(target, state.copy_client(), state.copy_bucket())?;
    let mut pruned = repository(state, &source)?
        .prune(state.installation.as_ref(), crate::now_ms(), current)
        .await?;
    let identity = source_identity(&source).context("Invalid v3 repository path.")?;
    let key = state.copies.key().context("Set KONAE_COPY_SECRET for v3 copies.")?;
    let (active, previous) = key.block_keys();
    let installation_source = child_source(&source, "installation");
    let repository = Repository::new(&installation_source, identity, active)?.with_previous(previous);
    let scope = InstallationScope(state.installation.as_ref());
    pruned += repository.prune(&scope, crate::now_ms(), current).await?;
    let staging = state.data_root.join(".copy-staging").join(current);
    let Some(retained) =
        retained_app_points(&source, identity, key, &staging, scope.0, current).await?
    else {
        return Ok(pruned);
    };
    let mut failures = Vec::new();
    for (app, point) in &retained.current {
        let app_source = child_source(&source, &format!("apps/{app}"));
        let app_repository = Repository::new(&app_source, identity, active)?.with_previous(previous);
        let protected = retained.protected.get(app).map_or(&[][..], Vec::as_slice);
        let result = app_repository
            .prune_if(&AppScope(app), crate::now_ms(), point, protected, async {
                Ok(repository.points().await? == retained.installation_points)
            })
            .await;
        match result {
            Ok(count) => pruned += count,
            Err(error) => {
                eprintln!("Could not prune copy points for app {app}: {error:#}");
                failures.push(app);
            }
        }
    }
    ensure!(failures.is_empty(), "Could not prune copy points for {} apps. See the Kernel log for details.", failures.len());
    Ok(pruned)
}

pub(super) async fn publish(
    state: &AppState,
    target: &Target,
    staging: &Path,
    cut: &StagedCopy,
) -> Result<()> {
    let source = source(target, state.copy_client(), state.copy_bucket())?;
    let repo = repository(state, &source)?;
    repo.publish(
        staging,
        &cut.manifest,
        state.installation.as_ref(),
        DEFAULT_PAGES,
        &cut.legacy_blobs,
    )
    .await?;
    let identity = source_identity(&source).context("Invalid v3 repository path.")?;
    let key = state
        .copies
        .key()
        .context("Set KONAE_COPY_SECRET for v3 copies.")?;
    publish_split(
        &source,
        identity,
        key,
        staging,
        &cut.manifest,
        state.installation.as_ref(),
    )
    .await?;
    Ok(())
}

pub(super) async fn restore(
    source: &Source,
    identity: &str,
    key: Option<&CopyKey>,
    selected: Option<&str>,
    installation: &Installation,
    staging: &Path,
) -> Result<Manifest> {
    let (active, previous) = key
        .context("Set KONAE_COPY_SECRET to open a v3 point.")?
        .block_keys();
    let repo = Repository::new(source, identity, active)?.with_previous(previous);
    let combined = repo.points().await?;
    let has_combined_point = match selected {
        Some(id) => combined.iter().any(|point| point == id),
        None => !combined.is_empty(),
    };
    if !has_combined_point {
        return restore_split(
            source,
            identity,
            key.context("Set KONAE_COPY_SECRET to open a v3 point.")?,
            selected,
            installation,
            staging,
        )
        .await;
    }
    let point = repo.open_selected(selected, installation).await?;
    let result = repo.restore(&point, staging).await;
    let inventory = point.inventory();
    point.close().await?;
    result.map(|()| inventory)
}

async fn restore_split(
    source: &Source,
    identity: &str,
    key: &CopyKey,
    selected: Option<&str>,
    installation: &Installation,
    staging: &Path,
) -> Result<Manifest> {
    let database = installation
        .databases
        .iter()
        .find(|database| database.file == "konae.sqlite")
        .context("Split v3 restore needs the durable installation catalog.")?;
    let install_source = child_source(source, "installation");
    let (active, previous) = key.block_keys();
    let install_repository =
        Repository::new(&install_source, identity, active)?.with_previous(previous);
    let install_point = install_repository
        .open_selected(selected, &InstallationScope(installation))
        .await
        .context("Could not open the selected split installation point.")?;
    let mut install_inventory = install_point.inventory();
    let install_id = install_inventory.copy_id.clone();
    let restore_installation = install_repository.restore(&install_point, staging).await;
    restore_installation?;

    let install_at =
        konae_backup::parse_copy_id(&install_id).context("Invalid split installation point ID.")?;
    let point_file = staging.join(APP_POINTS_FILE);
    let app_points = if point_file.is_file() {
        let points: AppPoints = serde_json::from_slice(&fs::read(&point_file)?)
            .context("Split installation app point references are invalid.")?;
        ensure!(
            points.version == 1 && points.installation_copy == install_id,
            "Split installation app point references do not match installation point {install_id}."
        );
        for (app, point) in &points.apps {
            ensure!(
                crate::runtime::valid_app_id(app),
                "Invalid app ID in split point references."
            );
            ensure!(
                konae_backup::parse_copy_id(point).is_some_and(|at| at <= install_at),
                "App point {point} for {app} is newer than installation point {install_id}."
            );
        }
        fs::remove_file(point_file)?;
        install_inventory
            .files
            .retain(|file| file.path != APP_POINTS_FILE);
        Some(points.apps)
    } else {
        None
    };
    let required_apps = required_apps(staging.join(database.file))?;
    // The installation point defines the full-restore cut. An app stream may
    // contain a newer point when publication of the split streams was
    // interrupted; never combine it with an older installation catalog.
    let mut files = install_inventory.files;
    if let Some(points) = &app_points {
        let required = required_apps
            .iter()
            .collect::<std::collections::BTreeSet<_>>();
        let recorded = points.keys().collect::<std::collections::BTreeSet<_>>();
        ensure!(
            required == recorded,
            "Split installation point {install_id} app references do not match its catalog."
        );
    }
    for app in required_apps {
        let app_source = child_source(source, &format!("apps/{app}"));
        let repository = Repository::new(&app_source, identity, active)?.with_previous(previous);
        let app_id = if let Some(points) = &app_points {
            points.get(&app).cloned().with_context(|| {
                format!("Required app {app} has no exact point in installation point {install_id}.")
            })?
        } else {
            repository.points().await?.into_iter()
            .filter(|id| konae_backup::parse_copy_id(id).is_some_and(|at| at <= install_at))
            .max()
            .with_context(|| format!("Required app {app} has no complete copy at or before installation point {install_id}."))?
        };
        let app_stage = staging.with_file_name(format!(".app-restore-{}", uuid::Uuid::new_v4()));
        let _scratch = super::Staging(app_stage.clone());
        let inventory = restore_app_point(&app_source, identity, key, &app, &app_id, &app_stage)
            .await
            .with_context(|| {
                format!("Could not restore required app {app} from copy {app_id}.")
            })?;
        let source_folder = app_stage.join("apps").join(&app);
        ensure!(
            source_folder.is_dir(),
            "App copy {app_id} has no folder for {app}."
        );
        let target_folder = staging.join("apps").join(&app);
        if let Some(parent) = target_folder.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(source_folder, &target_folder)?;
        fs::remove_dir_all(app_stage)?;
        files.extend(inventory.files);
    }
    let mut paths = std::collections::HashSet::new();
    ensure!(
        files.iter().all(|file| paths.insert(file.path.as_str())),
        "Split copy streams contain a duplicate path."
    );
    install_point.close().await?;
    Ok(Manifest {
        version: 3,
        copy_id: install_id,
        created_at: install_at,
        files,
        encryption: None,
        mac: None,
    })
}

pub(super) async fn restore_app_point(
    source: &Source,
    identity: &str,
    key: &CopyKey,
    app: &str,
    point_id: &str,
    staging: &Path,
) -> Result<Manifest> {
    ensure!(crate::runtime::valid_app_id(app), "Invalid app ID for split restore.");
    let (active, previous) = key.block_keys();
    let repository = Repository::new(source, identity, active)?.with_previous(previous);
    let scope = AppScope(app);
    let point = repository.open(point_id, &scope).await.with_context(|| {
        format!("App {app} copy point {point_id} is unavailable.")
    })?;
    let inventory = point.inventory();
    ensure!(
        inventory.files.iter().all(|file| scope.allows(&file.path)),
        "App copy {point_id} contains a path outside app {app}."
    );
    let restored = repository.restore(&point, staging).await;
    point.close().await?;
    restored.with_context(|| format!("Could not restore app {app} from copy point {point_id}."))?;
    ensure!(
        staging.join("apps").join(app).is_dir(),
        "App copy {point_id} has no folder for {app}."
    );
    Ok(inventory)
}

pub(super) async fn app_point_for_installation(
    source: &Source,
    identity: &str,
    key: &CopyKey,
    installation_id: &str,
    installation: &Installation,
    app: &str,
) -> Result<AppRestoreReference> {
    ensure!(crate::runtime::valid_app_id(app), "Invalid app ID for split restore.");
    let install_source = child_source(source, "installation");
    let (active, previous) = key.block_keys();
    let repository = Repository::new(&install_source, identity, active)?.with_previous(previous);
    let point = repository
        .open(installation_id, &InstallationScope(installation))
        .await
        .with_context(|| format!("Installation point {installation_id} is unavailable."))?;
    ensure!(
        point.inventory().files.iter().any(|file| file.path == APP_POINTS_FILE),
        "Installation point {installation_id} has no exact app point references."
    );
    let staging = std::env::temp_dir().join(format!(
        ".konae-app-point-{}",
        uuid::Uuid::new_v4()
    ));
    let _scratch = super::Staging(staging.clone());
    let restored = repository.restore(&point, &staging).await;
    point.close().await?;
    restored.with_context(|| {
        format!("Could not verify app references in installation point {installation_id}.")
    })?;
    let points: AppPoints = serde_json::from_slice(&fs::read(staging.join(APP_POINTS_FILE))?)
        .context("Split installation app point references are invalid.")?;
    let install_at = konae_backup::parse_copy_id(installation_id)
        .context("Invalid installation point ID.")?;
    ensure!(
        points.version == 1 && points.installation_copy == installation_id,
        "App point references do not match installation point {installation_id}."
    );
    let app_point = points
        .apps
        .get(app)
        .cloned()
        .with_context(|| format!("Installation point {installation_id} has no exact point for app {app}."))?;
    ensure!(
        konae_backup::parse_copy_id(&app_point).is_some_and(|at| at <= install_at),
        "App point {app_point} for {app} is newer than installation point {installation_id}."
    );
    let sources = points
        .sources
        .get(app)
        .with_context(|| format!("Installation point {installation_id} has no exact source references for app {app}."))?;
    ensure!(
        crate::is_lower_sha256(&sources.draft) && crate::is_lower_sha256(&sources.released),
        "Installation point {installation_id} has invalid source references for app {app}."
    );
    Ok(AppRestoreReference {
        point: app_point,
        source_draft: sources.draft.clone(),
        source_released: sources.released.clone(),
    })
}

fn required_apps(database: std::path::PathBuf) -> Result<Vec<String>> {
    ensure!(
        database.is_file(),
        "Split installation point has no konae.sqlite catalog."
    );
    let db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let has_table = |name: &str| -> Result<bool> {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
            [name],
            |row| row.get(0),
        )?)
    };
    ensure!(
        has_table("installation_storage_apps")?,
        "Split installation catalog has no app inventory."
    );
    ensure!(
        has_table("installation_storage_pending_apps")?,
        "Split installation catalog has no pending-app inventory."
    );
    let pending: Option<String> = db
        .query_row(
            "SELECT app_id FROM installation_storage_pending_apps ORDER BY app_id LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    ensure!(
        pending.is_none(),
        "Split restore refuses while app {app} has unfinished enrollment.",
        app = pending.unwrap_or_default()
    );
    let mut statement =
        db.prepare("SELECT app_id FROM installation_storage_apps ORDER BY app_id")?;
    let apps = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        apps.iter().all(|app| crate::runtime::valid_app_id(app)),
        "Split installation catalog contains an invalid app ID."
    );
    Ok(apps)
}
