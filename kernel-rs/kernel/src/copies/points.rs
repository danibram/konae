//! Restore points for storage layout 2. A point keeps the confirmed heads of one
//! app or the installation. A changed app saves its captured WAL tail under
//! its immutable key. The sweep keeps the history of the live and retained heads.

use super::{CopyKey, Staging, blocks::AppJobFailures, blocks::AppSources, cut, portable};
use crate::{
    AppState,
    app_recovery::{
        StorageConfig, build,
        storage::{INSTALLATION_ID, Store, confirmed_apps_on},
    },
    import,
    installation::{self, app_catalog::published_build_in},
    layout, now_ms,
};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, TryStreamExt, future::BoxFuture, stream};
use konae_backup::{
    MANIFEST, Manifest, Source, copy_id,
    database_log::{ConfirmedHead, PreparedAppCut, Repository, Roots, StillOwner},
    encode_manifest, parse_copy_id,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

/// The revocation record of a points target lives beside the installation's objects.
pub(crate) const LEDGER_PREFIX: &str = "installation/";
const VERSION: u8 = 1;
const APPS_AT_ONCE: usize = 8;
const BUSY_PAUSE: Duration = Duration::from_secs(2);
const HOUR_MS: u64 = 60 * 60 * 1000;
const DAY_MS: u64 = 24 * HOUR_MS;
const EVERY_POINT_MS: u64 = 48 * HOUR_MS;
const DAILY_POINT_MS: u64 = 30 * DAY_MS;
const APP_SPARE_MS: u64 = DAY_MS;
/// The binding of a ledger entry once the project's deletion is known.
const DELETED: &str = "deleted";

/// The rows of the installation that decide which objects of an app are in use.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Binding {
    /// Source references by kind, `draft` and `released`.
    sources: BTreeMap<String, String>,
    publication: Option<String>,
}

impl Binding {
    fn sources(&self) -> Option<AppSources> {
        Some(AppSources { draft: self.sources.get("draft")?.clone(), released: self.sources.get("released")?.clone() })
    }
}

#[derive(Deserialize, Serialize)]
struct AppPoint {
    version: u8,
    app: String,
    /// Confirmed heads by database identity. A draft project has none.
    databases: BTreeMap<String, ConfirmedHead>,
    binding: Binding,
}

#[derive(Deserialize, Serialize)]
struct InstallationPoint {
    version: u8,
    database: ConfirmedHead,
    keeps: InstallationKeeps,
    /// Apps that the round could not save. Their newest point is older than this one.
    #[serde(default)]
    behind: BTreeSet<String>,
}

/// Objects in the installation's folder that its rows name.
#[derive(Clone, Default, Deserialize, Serialize)]
struct InstallationKeeps {
    configuration: Option<String>,
    backups: Vec<String>,
}

#[derive(Clone, Default)]
struct Project {
    published: bool,
    /// An import, a publication or an enrollment that has not finished.
    busy: bool,
    binding: Binding,
}

#[derive(Clone, Default)]
struct Catalog {
    projects: BTreeMap<String, Project>,
    /// Deleted projects and when. Their folders keep the last state and no points.
    deleted: BTreeMap<String, (u64, Project)>,
    keeps: InstallationKeeps,
    restoring: bool,
}

impl Catalog {
    fn read(root: &Path) -> Result<Self> {
        let db = installation::database::open_with_flags(
            installation::database::path(root),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let catalog = Self::on(&db)?;
        db.verified_read(catalog)
    }

    fn on(db: &Connection) -> Result<Self> {
        let names = |sql: &str, table: &str| -> Result<Vec<String>> {
            if !crate::exact_table_exists(db, table)? {
                return Ok(Vec::new());
            }
            Ok(crate::query_rows(db, sql, [], |row| row.get(0))?)
        };
        let mut projects = BTreeMap::<String, Project>::new();
        for app in names("SELECT app_id FROM installation_storage_apps", "installation_storage_apps")? {
            projects.entry(app).or_default().published = true;
        }
        if crate::exact_table_exists(db, "source_versions")? {
            for (project, kind, reference) in
                crate::query_rows(db, "SELECT project,kind,reference FROM source_versions", [], |row| {
                    Ok((row.get::<_, String>(0)?, row.get(1)?, row.get::<_, String>(2)?))
                })?
            {
                ensure!(crate::is_lower_sha256(&reference), "Project {project} has an invalid source reference.");
                projects.entry(project).or_default().binding.sources.insert(kind, reference);
            }
        }
        if crate::exact_table_exists(db, "installation_app_catalog")? {
            for (app, publication, pending, deleted) in crate::query_rows(
                db,
                "SELECT app_id,publication_cut,pending_cut IS NOT NULL,deleted_at_ms IS NOT NULL
                 FROM installation_app_catalog",
                [],
                |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get::<_, bool>(2)?, row.get::<_, bool>(3)?)),
            )? {
                if deleted {
                    projects.remove(&app);
                } else if let Some(project) = projects.get_mut(&app) {
                    project.busy |= pending;
                    project.binding.publication = publication;
                }
            }
        }
        for table in ["installation_app_imports", "installation_app_publications", "installation_storage_pending_apps"]
        {
            for app in names(&format!("SELECT app_id FROM {table}"), table)? {
                projects.entry(app).or_default().busy = true;
            }
        }
        let mut deleted = BTreeMap::new();
        if crate::exact_table_exists(db, "installation_deleted_projects")? {
            for (app, draft, released, at) in crate::query_rows(
                db,
                "SELECT app,draft_source,released_source,deleted_at_ms FROM installation_deleted_projects",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )? {
                let published = released.is_some();
                let sources = [("draft", draft), ("released", released)]
                    .into_iter()
                    .filter_map(|(kind, reference)| Some((kind.to_owned(), reference?)))
                    .collect();
                let binding = Binding { sources, publication: None };
                deleted.insert(app, (at.try_into()?, Project { published, busy: false, binding }));
            }
        }
        let configuration =
            names("SELECT reference FROM installation_configuration", "installation_configuration")?.pop();
        let backups = names(
            "SELECT package FROM installation_app_import_backups ORDER BY app_id,backup_id",
            "installation_app_import_backups",
        )?;
        let restoring =
            !names("SELECT phase FROM installation_historical_restore", "installation_historical_restore")?.is_empty();
        Ok(Self { projects, deleted, keeps: InstallationKeeps { configuration, backups }, restoring })
    }

    fn bindings(&self) -> impl Iterator<Item = (&String, bool, &Binding)> {
        self.projects.iter().map(|(app, project)| (app, project.busy, &project.binding))
    }

    fn same_bindings(&self, other: &Self) -> bool {
        self.bindings().eq(other.bindings())
    }
}

/// What this volume remembers about the points it wrote. It can be lost: the next
/// round then visits every app once.
#[derive(Default, Deserialize, Serialize)]
struct Ledger(BTreeMap<String, Entry>);

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    point: String,
    contents: String,
    binding: String,
    /// When the sweep has something to do in this folder.
    sweep_at: Option<u64>,
}

fn folder(root: &Path) -> PathBuf {
    root.join(".points")
}

fn read_json<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    Ok(crate::optional_file(std::fs::read(path))?
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default())
}

async fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("The restore point record has no folder.")?;
    crate::private_dir_builder().recursive(true).create(parent)?;
    Ok(crate::write_atomic(path, &serde_json::to_vec(value)?).await?)
}

fn digest_of(value: &impl Serialize) -> Result<String> {
    Ok(crate::digest(&serde_json::to_vec(value)?))
}

/// An app that opened may have written, even if it sleeps again before the next
/// round or the Kernel stops. Its mark stays until a point holds its state.
struct Opened(PathBuf);

static MARKS: Mutex<()> = Mutex::new(());

impl Opened {
    fn new(root: &Path) -> Self {
        Self(folder(root).join("opened"))
    }

    fn mark(&self, app: &str) -> Result<()> {
        let _marks = MARKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::private_dir_builder().recursive(true).create(&self.0)?;
        let path = self.0.join(app);
        let known = path.try_exists()?;
        let mut file = std::fs::File::create(path)?;
        file.write_all(uuid::Uuid::new_v4().to_string().as_bytes())?;
        // A power loss must not hide the writes that follow from the next round.
        if !known {
            file.sync_all()?;
            std::fs::File::open(&self.0)?.sync_all()?;
        }
        Ok(())
    }

    fn read(&self) -> Result<BTreeMap<String, String>> {
        let Some(entries) = crate::optional_file(std::fs::read_dir(&self.0))? else {
            return Ok(BTreeMap::new());
        };
        entries
            .map(|entry| {
                let entry = entry?;
                let app = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("Invalid app name in {}.", self.0.display()))?;
                Ok((app, std::fs::read_to_string(entry.path())?))
            })
            .collect()
    }

    /// Forgets a mark that was read before the capture, unless the app opened again.
    fn forget(&self, app: &str, seen: &str) -> Result<()> {
        let _marks = MARKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = self.0.join(app);
        if crate::optional_file(std::fs::read_to_string(&path))?.is_some_and(|mark| mark == seen) {
            std::fs::remove_file(path)?;
        }
        Ok(())
    }
}

pub(crate) fn mark_opened(root: &Path, app: &str) -> Result<()> {
    Opened::new(root).mark(app).with_context(|| format!("Could not record that app {app} opened."))
}

fn installation_point_contents(head: &ConfirmedHead, keeps: &InstallationKeeps) -> Result<String> {
    digest_of(&(head.contents()?, keeps))
}

fn app_point_contents(point: &AppPoint) -> Result<String> {
    let databases = point
        .databases
        .iter()
        .map(|(identity, head)| Ok((identity, head.contents()?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    digest_of(&(databases, &point.binding))
}

async fn capture(state: &AppState, storage: &StorageConfig, app: &str, project: &Project) -> Result<AppPoint> {
    ensure!(!project.busy, "App {app} has an operation in progress. The next round retries it.");
    let databases = if project.published {
        cut::capture_heads(state, app, storage, None)
            .await?
            .heads
            .into_iter()
            .map(|(identity, _, head)| (identity, head))
            .collect()
    } else {
        BTreeMap::new()
    };
    Ok(AppPoint { version: VERSION, app: app.to_owned(), databases, binding: project.binding.clone() })
}

/// Writes a point for each app that changed since its last one, and one for the
/// installation. An app that nobody opened costs no request.
pub(super) async fn publish(state: &AppState, name: &str) -> Result<()> {
    let storage = StorageConfig::from_env()?.context("Restore points need installation storage.")?;
    let root = &state.data_root;
    let record = folder(root).join("state.json");
    let mut ledger: Ledger = read_json(&record)?;
    let opened = Opened::new(root);
    let marks = opened.read()?;
    let resident = state.app_recovery.resident_apps().into_iter().collect::<BTreeSet<_>>();
    let repository = storage.repository(Store::Installation)?;

    let mut points = BTreeMap::<String, AppPoint>::new();
    let mut failures = BTreeMap::<String, anyhow::Error>::new();
    let mut attempts = 0;
    let (catalog, head) = loop {
        let catalog = Catalog::read(root)?;
        ensure!(!catalog.restoring, "A restore is in progress.");
        let mut due = Vec::new();
        for (app, project) in &catalog.projects {
            let changed = match points.get(app) {
                Some(point) => point.binding != project.binding,
                None => {
                    resident.contains(app)
                        || marks.contains_key(app)
                        || ledger.0.get(app).map(|entry| &entry.binding) != Some(&digest_of(&project.binding)?)
                }
            };
            if changed {
                due.push((app.clone(), project.clone()));
            }
        }
        let captured = stream::iter(due)
            .map(|(app, project)| {
                let storage = &storage;
                async move {
                    let outcome = capture(state, storage, &app, &project).await;
                    (app, outcome)
                }
            })
            .buffer_unordered(APPS_AT_ONCE)
            .collect::<Vec<_>>()
            .await;
        for (app, outcome) in captured {
            match outcome {
                Ok(point) => {
                    failures.remove(&app);
                    points.insert(app, point);
                }
                Err(error) => {
                    points.remove(&app);
                    failures.insert(app, error);
                }
            }
        }
        let head = repository.capture_confirmed_head().await?;
        attempts += 1;
        // The installation's head must name the same publications as the points.
        if Catalog::read(root)?.same_bindings(&catalog) {
            if attempts >= 5 || !catalog.projects.values().any(|project| project.busy) {
                break (catalog, head);
            }
            // A publication usually ends within seconds, and a point taken in the
            // middle of one cannot be restored.
            tokio::time::sleep(BUSY_PAUSE).await;
        }
        ensure!(attempts < 5, "The installation kept changing while its restore point was prepared.");
    };
    points.retain(|app, _| catalog.projects.contains_key(app));
    failures.retain(|app, _| catalog.projects.contains_key(app));
    ledger.0.retain(|app, _| {
        app == INSTALLATION_ID || catalog.projects.contains_key(app) || catalog.deleted.contains_key(app)
    });

    let sweep_at = now_ms().saturating_add(quiet(&storage)?.map_or(DAY_MS, |quiet| quiet.as_millis() as u64));
    let remember = |ledger: &mut Ledger, key: &str, contents: String, binding: String| {
        let pending = ledger.0.get(key).and_then(|entry| entry.sweep_at);
        ledger.0.insert(
            key.to_owned(),
            Entry {
                point: name.to_owned(),
                contents,
                binding,
                sweep_at: Some(pending.map_or(sweep_at, |at| at.min(sweep_at))),
            },
        );
    };
    let written = stream::iter(points)
        .map(|(app, mut point)| {
            let (storage, ledger) = (&storage, &ledger);
            async move {
                let outcome = async {
                    let contents = app_point_contents(&point)?;
                    let unchanged = ledger.0.get(&app).is_some_and(|entry| entry.contents == contents);
                    if !unchanged {
                        let repository = storage.repository(Store::App(&app))?;
                        if let Some(head) = point.databases.get_mut(&app) {
                            repository.materialize_for_copy(head).await?;
                        }
                        repository.put_point(name, serde_json::to_vec(&point)?).await?;
                    }
                    Ok::<_, anyhow::Error>((!unchanged).then_some((contents, digest_of(&point.binding)?)))
                }
                .await;
                (app, outcome)
            }
        })
        .buffer_unordered(APPS_AT_ONCE)
        .collect::<Vec<_>>()
        .await;
    let mut changed = false;
    let mut saved = Vec::new();
    for (app, outcome) in written {
        match outcome {
            Ok(point) => {
                if let Some((contents, binding)) = point {
                    changed = true;
                    remember(&mut ledger, &app, contents, binding);
                }
                saved.push(app);
            }
            Err(error) => {
                failures.insert(app, error);
            }
        }
    }
    for app in catalog.deleted.keys() {
        if ledger.0.get(app).is_none_or(|entry| entry.binding != DELETED) {
            remember(&mut ledger, app, String::new(), DELETED.to_owned());
        }
    }
    let contents = installation_point_contents(&head, &catalog.keeps)?;
    if changed || ledger.0.get(INSTALLATION_ID).is_none_or(|entry| entry.contents != contents) {
        let behind = failures.keys().cloned().collect();
        let point = InstallationPoint { version: VERSION, database: head, keeps: catalog.keeps, behind };
        repository.put_point(name, serde_json::to_vec(&point)?).await?;
        remember(&mut ledger, INSTALLATION_ID, contents, String::new());
    }
    write_json(&record, &ledger).await?;
    for app in saved {
        if let Some(seen) = marks.get(&app).filter(|_| !resident.contains(&app)) {
            opened.forget(&app, seen)?;
        }
    }
    if failures.is_empty() { Ok(()) } else { Err(AppJobFailures(failures.into_iter().collect()).into()) }
}

/// Writes the points that keep the state a restore is about to replace. When it
/// restores one app, a failure in another one does not hold it back.
pub(super) async fn keep_current(state: &AppState, app: Option<&str>) -> Result<String> {
    let name = copy_id(now_ms());
    match publish(state, &name).await {
        Ok(()) => Ok(name),
        Err(error) => match (app, error.downcast::<AppJobFailures>()) {
            (Some(app), Ok(failures)) if failures.0.iter().all(|(failed, _)| failed != app) => {
                eprintln!("{failures}");
                Ok(name)
            }
            (_, Ok(failures)) => Err(failures.into()),
            (_, Err(error)) => Err(error),
        },
    }
}

/// How long an unreachable object stays, and how often a folder is swept. Zero
/// turns the sweep off.
fn quiet(storage: &StorageConfig) -> Result<Option<Duration>> {
    let seconds = match crate::optional_env("KONAE_STORAGE_SWEEP_SECONDS")? {
        Some(value) => value
            .trim()
            .parse()
            .context("KONAE_STORAGE_SWEEP_SECONDS must be a whole number of seconds, or 0 to keep every object.")?,
        None => 24 * 60 * 60,
    };
    let laboratory = url::Url::parse(&storage.s3.endpoint)?.host_str() == Some("127.0.0.1");
    ensure!(
        seconds == 0 || seconds >= 60 * 60 || laboratory,
        "KONAE_STORAGE_SWEEP_SECONDS must be 0 or at least 3600, so the sweep never meets a write in progress."
    );
    Ok((seconds > 0).then(|| Duration::from_secs(seconds)))
}

/// The points to keep, and when each one that a newer point replaced expires.
/// Every point stays for 48 hours after the next one replaces it, and the last
/// point of each day for 30 days.
///
/// The same rule applies to apps and to the installation. A round writes an
/// installation point whenever it writes an app point, so an app's point is never
/// replaced before the installation points that need it. `spare` keeps app points
/// one day longer, in case the round stopped between the two. `kept_of_app` has the
/// case of a deleted project.
fn kept(names: &[String], now: u64, spare: u64) -> Result<(Vec<String>, Vec<u64>)> {
    let times = names
        .iter()
        .map(|name| parse_copy_id(name).with_context(|| format!("Invalid restore point {name}.")))
        .collect::<Result<Vec<_>>>()?;
    let mut kept = Vec::new();
    let mut expiries = Vec::new();
    for (index, (name, at)) in names.iter().zip(&times).enumerate() {
        let Some(replaced) = times.get(index + 1) else {
            kept.push(name.clone());
            continue;
        };
        let last_of_day = at / DAY_MS != replaced / DAY_MS;
        let expiry = replaced + spare + if last_of_day { DAILY_POINT_MS } else { EVERY_POINT_MS };
        if expiry > now {
            kept.push(name.clone());
            expiries.push(expiry);
        }
    }
    Ok((kept, expiries))
}

/// When to visit a folder again if nobody changes it. A new point brings the visit
/// forward, so these can be far apart and cover several points at a time.
fn next_visit(condemned: bool, expiries: &[u64], now: u64, quiet: Duration) -> Option<u64> {
    let pause = now + 5 * quiet.as_millis() as u64;
    if condemned { Some(pause) } else { expiries.iter().min().map(|at| pause.max(*at)) }
}

/// The points of an app to keep. No later point replaces the last one of a deleted
/// project, so the day after its deletion does. The last installation point of the
/// day it was deleted can still need it. Only its last state stays for good.
fn kept_of_app(mut names: Vec<String>, deleted: Option<u64>, now: u64) -> Result<(Vec<String>, Vec<u64>)> {
    let end =
        deleted.map(|at| copy_id((at / DAY_MS + 1) * DAY_MS)).filter(|end| names.last().is_none_or(|last| last < end));
    names.extend(end.clone());
    let (mut names, expiries) = kept(&names, now, APP_SPARE_MS)?;
    names.retain(|name| Some(name) != end.as_ref());
    Ok((names, expiries))
}

/// Unreachable keys by database identity, and when a sweep first saw them.
#[derive(Default, Deserialize, Serialize)]
struct Condemned {
    at: u64,
    keys: BTreeMap<String, BTreeSet<String>>,
}

/// One visit of the sweep to a folder.
struct Turn<'a> {
    before: Condemned,
    now: u64,
    quiet: Duration,
    still_owner: StillOwner<'a>,
}

#[derive(Default)]
struct Visit {
    condemned: Condemned,
    removed: usize,
    removed_bytes: u64,
    kept_bytes: u64,
}

impl Visit {
    async fn store(&mut self, identity: &str, repository: &Repository, roots: &Roots, turn: &Turn<'_>) -> Result<()> {
        let nothing = BTreeSet::new();
        let condemned = turn.before.keys.get(identity).unwrap_or(&nothing);
        let swept = repository.sweep(roots, condemned, turn.quiet, turn.still_owner).await?;
        self.removed += swept.removed;
        self.removed_bytes += swept.removed_bytes;
        self.kept_bytes += swept.kept_bytes;
        if !swept.condemned.is_empty() {
            self.condemned.keys.insert(identity.to_owned(), swept.condemned);
        }
        Ok(())
    }
}

async fn read_points<T: DeserializeOwned>(repository: &Repository, names: &[String]) -> Result<Vec<T>> {
    stream::iter(names.to_vec())
        .map(|name| async move {
            let bytes =
                repository.read_point(&name).await?.with_context(|| format!("Restore point {name} is missing."))?;
            serde_json::from_slice(&bytes).with_context(|| format!("Restore point {name} has an unsupported shape."))
        })
        .buffered(APPS_AT_ONCE)
        .try_collect()
        .await
}

/// Removes unreachable objects from the folders whose turn has come. The apps that
/// nobody opened since their last visit have none.
pub(super) async fn sweep(state: &AppState) -> Result<usize> {
    let storage = StorageConfig::from_env()?.context("Restore points need installation storage.")?;
    let Some(quiet) = quiet(&storage)? else { return Ok(0) };
    let still_owner = {
        let state = state.clone();
        move || -> BoxFuture<'static, Result<()>> {
            let state = state.clone();
            Box::pin(async move { state.app_recovery.verify_available(INSTALLATION_ID).await })
        }
    };
    let record = folder(&state.data_root).join("state.json");
    let mut ledger: Ledger = read_json(&record)?;
    let now = now_ms();
    let due = ledger
        .0
        .iter()
        .filter(|(_, entry)| entry.sweep_at.is_some_and(|at| at <= now))
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    let mut removed = 0;
    let mut failures = Vec::new();
    for key in due {
        let catalog = Catalog::read(&state.data_root)?;
        let path = folder(&state.data_root).join("condemned").join(format!("{key}.json"));
        let mut before: Condemned = read_json(&path)?;
        if before.at.saturating_add(quiet.as_millis() as u64) > now {
            before = Condemned::default();
        }
        let turn = Turn { before, now, quiet, still_owner: &still_owner };
        let visit = async {
            if key == INSTALLATION_ID {
                if catalog.restoring || catalog.projects.values().any(|project| project.busy) {
                    return Ok(None);
                }
                return sweep_installation(&storage, &catalog.keeps, &turn).await.map(Some);
            }
            if catalog.restoring {
                return Ok(None);
            }
            match (catalog.projects.get(&key), catalog.deleted.get(&key)) {
                (Some(project), _) if !project.busy => sweep_app(&storage, &key, project, None, &turn).await.map(Some),
                (None, Some((at, project))) => sweep_app(&storage, &key, project, Some(*at), &turn).await.map(Some),
                _ => Ok(None),
            }
        }
        .await;
        match visit {
            Ok(None) => {}
            Ok(Some((mut visit, expiries))) => {
                removed += visit.removed;
                visit.condemned.at = now;
                let condemned = visit.condemned.keys.values().map(BTreeSet::len).sum::<usize>();
                println!(
                    "Swept {key}: removed {} objects ({} bytes), kept {} bytes, {condemned} objects wait for the next sweep.",
                    visit.removed, visit.removed_bytes, visit.kept_bytes
                );
                write_json(&path, &visit.condemned).await?;
                if let Some(entry) = ledger.0.get_mut(&key) {
                    entry.sweep_at = next_visit(condemned > 0, &expiries, now, quiet);
                }
                write_json(&record, &ledger).await?;
            }
            Err(error) => failures.push(format!("{key}: {error:#}")),
        }
    }
    ensure!(failures.is_empty(), "Could not sweep {}", failures.join("; "));
    Ok(removed)
}

async fn sweep_app(
    storage: &StorageConfig,
    app: &str,
    project: &Project,
    deleted: Option<u64>,
    turn: &Turn<'_>,
) -> Result<(Visit, Vec<u64>)> {
    let data = storage.repository(Store::App(app))?;
    let (names, expiries) = kept_of_app(data.points().await?, deleted, turn.now)?;
    let points = read_points::<AppPoint>(&data, &names).await?;
    ensure!(
        points.iter().all(|point| point.version == VERSION && point.app == app),
        "The folder of app {app} holds a restore point this version cannot read."
    );
    // The heads outlive the publication when somebody deletes the project or restores a
    // time before its first publication. They keep what the app last was.
    let published = project.published || data.has_head().await?;
    let mut visit = Visit::default();
    for store in Store::of_app(app) {
        let identity = store.identity()?;
        let is_data = store == Store::App(app);
        if !published && !is_data {
            continue;
        }
        let repository = storage.repository(store)?;
        if !project.published && !is_data && !repository.has_head().await? {
            continue;
        }
        let mut roots = if published {
            let heads = points.iter().filter_map(|point| point.databases.get(&identity).cloned()).collect::<Vec<_>>();
            repository.roots(&heads).await?
        } else {
            Roots::none()?
        };
        if is_data {
            let bindings = points.iter().map(|point| &point.binding).chain([&project.binding]);
            for binding in bindings {
                binding.sources.values().for_each(|reference| roots.keep_source(reference));
            }
            let builds = roots
                .cut_metadata()
                .iter()
                .filter_map(|cut| published_build_in(cut).transpose())
                .collect::<Result<BTreeSet<_>>>()?;
            for record in builds {
                for source in build::objects(&repository, app, &record).await? {
                    roots.keep_source(&source);
                }
            }
            names.iter().for_each(|name| roots.keep_point(name));
        }
        visit.store(&identity, &repository, &roots, turn).await?;
    }
    Ok((visit, expiries))
}

async fn sweep_installation(
    storage: &StorageConfig,
    current: &InstallationKeeps,
    turn: &Turn<'_>,
) -> Result<(Visit, Vec<u64>)> {
    let repository = storage.repository(Store::Installation)?;
    let (names, expiries) = kept(&repository.points().await?, turn.now, 0)?;
    let points = read_points::<InstallationPoint>(&repository, &names).await?;
    ensure!(
        points.iter().all(|point| point.version == VERSION),
        "The installation has a restore point this version cannot read."
    );
    let mut roots = repository.roots(&points.iter().map(|point| point.database.clone()).collect::<Vec<_>>()).await?;
    let keeps = points.iter().map(|point| &point.keeps).chain([current]).collect::<Vec<_>>();
    for reference in keeps.iter().filter_map(|keeps| keeps.configuration.as_deref()) {
        roots.keep_source(reference);
    }
    for package in keeps.iter().flat_map(|keeps| &keeps.backups).collect::<BTreeSet<_>>() {
        repository.keep_package(&mut roots, &serde_json::from_str::<PreparedAppCut>(package)?).await?;
    }
    names.iter().for_each(|name| roots.keep_point(name));
    let mut visit = Visit::default();
    visit.store(INSTALLATION_ID, &repository, &roots, turn).await?;
    Ok((visit, expiries))
}

/// The restore points of the installation, from oldest to newest. An expired one
/// that waits for the sweep may lack an app, so it is not offered.
pub(super) async fn names(storage: &StorageConfig) -> Result<Vec<String>> {
    Ok(kept(&storage.repository(Store::Installation)?.points().await?, now_ms(), 0)?.0)
}

/// The point that holds the state at a time. A round that found nothing new wrote
/// none, so the state then is the one of the point before it.
fn select(names: Vec<String>, at: Option<&str>) -> Result<String> {
    let Some(at) = at else {
        return names.into_iter().next_back().context("The bucket has no restore point yet.");
    };
    ensure!(parse_copy_id(at).is_some(), "Invalid restore point {at}.");
    names
        .into_iter()
        .rfind(|name| name.as_str() <= at)
        .with_context(|| format!("The bucket has no restore point from {at} or before."))
}

/// The newest restore point, if it holds the installation and all of these apps.
pub(super) async fn newest_with(storage: &StorageConfig, apps: impl IntoIterator<Item = &str>) -> Result<String> {
    let name = select(names(storage).await?, None)?;
    for app in apps {
        point_of(storage, &name, app).await?;
    }
    Ok(name)
}

/// Writes the files of one app as they were at an installation point.
pub(super) async fn stage_app(
    storage: &StorageConfig,
    at: &str,
    app: &str,
    staging: &Path,
) -> Result<(String, AppSources)> {
    let (name, point) = point_of(storage, at, app).await?;
    let sources = stage_point(storage, app, &point, staging).await?;
    Ok((name, sources))
}

async fn point_of(storage: &StorageConfig, at: &str, app: &str) -> Result<(String, AppPoint)> {
    let repository = storage.repository(Store::App(app))?;
    let (names, _) = kept(&repository.points().await?, now_ms(), APP_SPARE_MS)?;
    let name = select(names, Some(at)).with_context(|| format!("Could not choose a point for app {app}."))?;
    let point = read_points::<AppPoint>(&repository, std::slice::from_ref(&name)).await?.remove(0);
    ensure!(
        point.version == VERSION && point.app == app,
        "Restore point {name} of app {app} is not readable by this version."
    );
    Ok((name, point))
}

async fn stage_point(storage: &StorageConfig, app: &str, point: &AppPoint, staging: &Path) -> Result<AppSources> {
    let sources = point.binding.sources().with_context(|| format!("App {app} was not published at this point."))?;
    let mut heads = Vec::new();
    for store in Store::of_app(app) {
        let identity = store.identity()?;
        let head = point
            .databases
            .get(&identity)
            .with_context(|| format!("The restore point of app {app} lacks {identity}."))?;
        heads.push((identity, storage.repository(store)?, head.clone()));
    }
    let data = storage.repository(Store::App(app))?;
    let metadata = data.confirmed_cut_metadata(&point.databases[app]).await?;
    let captured = cut::CapturedHeads { sources: Some(sources.clone()), heads };
    let mut space = crate::package::free_bytes(staging)?;
    captured
        .inventory(storage, app)
        .await?
        .persist(staging, app, &mut space)
        .await
        .with_context(|| format!("Could not read app {app} at this point."))?;
    if let Some(record) = published_build_in(&metadata)?
        && !layout::dist(staging, app).try_exists()?
    {
        build::materialize(&data, staging, app, &record).await?;
    }
    Ok(sources)
}

/// Writes an installation point as a directory copy, the same shape that
/// `KONAE_COPY_DIR` receives, so every restore path can read it.
pub(super) async fn export(
    storage: &StorageConfig,
    installation: &installation::Installation,
    requested: Option<&str>,
    directory: &Path,
    key: Option<&CopyKey>,
) -> Result<String> {
    let name = select(names(storage).await?, requested)?;
    let created_at = parse_copy_id(&name).context("Invalid restore point.")?;
    let repository = storage.repository(Store::Installation)?;
    let point = read_points::<InstallationPoint>(&repository, std::slice::from_ref(&name)).await?.remove(0);
    ensure!(point.version == VERSION, "Restore point {name} needs a newer version of Konae.");
    let target = directory.join(&name);
    ensure!(!target.try_exists()?, "{} already exists.", target.display());
    crate::private_dir_builder().recursive(true).create(directory)?;
    let staging = Staging(directory.join(format!(".partial-{name}")));
    crate::optional_file(std::fs::remove_dir_all(&staging.0))?;
    crate::private_dir_builder().recursive(true).create(layout::apps(&staging.0))?;

    let history = repository.inventory_confirmed_head(&point.database).await?;
    let database = installation::database::path(&staging.0);
    repository.recover_confirmed_history(&history, &database).await?;
    let (catalog, drafts) = {
        let db = Connection::open(&database)?;
        // A copy holds closed images, without the files that WAL keeps beside them.
        db.pragma_update(None, "journal_mode", "DELETE")?;
        confirmed_apps_on(&db)
            .with_context(|| format!("Restore point {name} was taken during a change. Choose another point."))?;
        (Catalog::on(&db)?, portable::drafts(&db)?)
    };
    for (id, reference) in &drafts {
        let bytes = storage.sources(id)?.read_source_object(reference).await?;
        portable::check_draft(id, reference, &bytes)?;
        let path = staging.0.join(portable::draft_path(reference));
        std::fs::create_dir_all(path.parent().context("Draft path has no parent.")?)?;
        std::fs::write(path, bytes)?;
    }
    for (app, project) in catalog.projects.iter().filter(|(_, project)| project.published) {
        let (found, saved) = point_of(storage, &name, app).await?;
        ensure!(
            saved.binding == project.binding,
            "App {app} was changing at {name} and its point {found} holds an earlier version. Choose another point."
        );
        if point.behind.contains(app) {
            eprintln!("Point {name} could not save app {app}. The app comes from its earlier point {found}.");
        }
        stage_point(storage, app, &saved, &staging.0).await?;
    }
    let backups = import::backup_catalogue(&staging.0)?
        .into_iter()
        .filter(|entry| catalog.projects.get(&entry.app).is_some_and(|project| project.published))
        .collect::<Vec<_>>();
    import::materialize_backups(&repository, &backups, &staging.0, |_| Ok(())).await?;

    let root = staging.0.clone();
    let manifest = tokio::task::spawn_blocking(move || Manifest::capture(&root, created_at)).await??;
    std::fs::write(staging.0.join(MANIFEST), encode_manifest(installation, &name, &manifest)?)?;
    std::fs::rename(&staging.0, &target)?;
    write_revocations(storage, directory, key).await?;
    Ok(name)
}

fn ledger_source(storage: &StorageConfig) -> Source {
    Source::S3 {
        client: crate::file_store::s3_client(&storage.s3),
        bucket: storage.s3.bucket.clone(),
        prefix: LEDGER_PREFIX.into(),
    }
}

/// The verified entries of the revocation record that belongs to the points.
pub(super) async fn revocations(storage: &StorageConfig, key: Option<&CopyKey>) -> Result<Option<Vec<Vec<u8>>>> {
    super::read_source_record(&ledger_source(storage), key).await
}

async fn write_revocations(storage: &StorageConfig, directory: &Path, key: Option<&CopyKey>) -> Result<()> {
    let entries = revocations(storage, key)
        .await?
        .context("The revocation record is missing, so a restore could bring back a revoked access.")?;
    let folder = directory.join(crate::recovery::LEDGER_DIR);
    crate::private_dir_builder().recursive(true).create(&folder)?;
    for bytes in entries {
        let entry = crate::recovery::parse(std::slice::from_ref(&bytes))?.remove(0);
        crate::write_atomic(&folder.join(entry.file_name()), &bytes).await?;
    }
    crate::write_atomic(&folder.join(crate::recovery::LEDGER_START), br#"{"version":1}"#).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: u64, hour: u64) -> u64 {
        (20_000 + day) * DAY_MS + hour * HOUR_MS
    }

    #[test]
    fn a_kept_installation_point_always_finds_the_app_points_it_needs() -> Result<()> {
        // An app that changes every seven hours for a month and then sleeps, in an
        // installation where something else changes every hour.
        let app = (0..24 * 30).step_by(7).map(|hour| copy_id(at(0, hour))).collect::<Vec<_>>();
        let installation = (0..24 * 60).map(|hour| copy_id(at(0, hour))).collect::<Vec<_>>();
        for day in 0..75 {
            let now = at(day, 5);
            let written = |names: &[String]| {
                names.iter().filter(|name| parse_copy_id(name).unwrap() <= now).cloned().collect::<Vec<_>>()
            };
            let (kept_app, _) = kept(&written(&app), now, APP_SPARE_MS)?;
            for point in kept(&written(&installation), now, 0)?.0 {
                let needed = app.iter().rfind(|name| **name <= point).unwrap();
                assert!(kept_app.contains(needed), "day {day}: {point} needs {needed}");
            }
        }
        Ok(())
    }

    #[test]
    fn points_thin_out_to_one_a_day_and_then_to_the_newest() -> Result<()> {
        let names = (0..24 * 10).map(|hour| copy_id(at(0, hour))).collect::<Vec<_>>();
        let (recent, _) = kept(&names, at(10, 0), 0)?;
        assert_eq!(recent.len(), 47 + 8 + 1);
        assert_eq!(kept(&names, at(12, 0), 0)?.0.len(), 10);
        assert_eq!(kept(&names, at(60, 0), 0)?, (vec![names.last().unwrap().clone()], vec![]));
        Ok(())
    }

    #[test]
    fn a_deleted_project_loses_its_points_in_the_end() -> Result<()> {
        let names = (0..24).map(|hour| copy_id(at(0, hour))).collect::<Vec<_>>();
        let deleted = Some(at(1, 0));
        assert_eq!(kept_of_app(names.clone(), deleted, at(2, 0))?.0, names);
        let (daily, expiries) = kept_of_app(names.clone(), deleted, at(10, 0))?;
        assert_eq!((daily, expiries.len()), (vec![names.last().unwrap().clone()], 1));
        assert_eq!(kept_of_app(names.clone(), deleted, at(60, 0))?, (vec![], vec![]));
        assert_eq!(kept_of_app(names.clone(), None, at(60, 0))?.0, vec![names.last().unwrap().clone()]);
        Ok(())
    }

    #[test]
    fn a_day_restores_the_project_that_somebody_deleted_in_its_last_hour() -> Result<()> {
        let names = (0..24).map(|hour| copy_id(at(3, hour))).collect::<Vec<_>>();
        let next_day = [names.clone(), vec![copy_id(at(4, 0))]].concat();
        for day in 4..33 {
            let (installation, _) = kept(&next_day, at(day, 0), 0)?;
            assert!(installation.contains(&names[23]), "day {day}");
            assert!(
                kept_of_app(names.clone(), Some(at(3, 23) + 60_000), at(day, 0))?.0.contains(&names[23]),
                "day {day}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_sleeping_app_gets_few_visits() -> Result<()> {
        let names = (0..24 * 30).map(|hour| copy_id(at(0, hour))).collect::<Vec<_>>();
        let quiet = Duration::from_secs(24 * 60 * 60);
        let (mut now, mut visits) = (at(30, 0), 0);
        let mut left = names;
        loop {
            let (kept, expiries) = kept(&left, now, APP_SPARE_MS)?;
            let condemned = kept.len() < left.len();
            left = kept;
            let Some(next) = next_visit(condemned, &expiries, now, quiet) else { break };
            visits += 1;
            now = next;
        }
        assert_eq!(left.len(), 1);
        assert!(visits <= 8, "{visits} visits");
        Ok(())
    }
}
