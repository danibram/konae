//! Installation-owned projection of the published app cut.
use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, ensure};
use konae_backup::database_log::{AppCutRef, PreparedAppCut};
use rusqlite::{Connection, OptionalExtension, params};

use super::database;
use crate::{AppState, Installed, Settings, layout};

struct Publication {
    hostname: String,
    has_sql_schedule: bool,
    has_cron: bool,
    schedules: String,
    routes: BTreeMap<(String, String), bool>,
}

fn read_record<T: serde::de::DeserializeOwned>(root: &Path, app: &str, file: &str) -> Result<Option<T>> {
    let path = layout::private(root, app).join(file);
    match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).with_context(|| format!("Invalid address record for {app}: {file}."))?,
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl Publication {
    fn read(root: &Path, app: &str) -> Result<Self> {
        let installed: Installed = serde_json::from_slice(&std::fs::read(layout::record(root, app))?)?;
        let mut routes = BTreeMap::new();
        let mut route = |kind: &str, address: String, serves: bool| {
            routes.insert((kind.to_owned(), address.trim_end_matches('.').to_ascii_lowercase()), serves);
        };
        route("host", installed.hostname.clone(), true);
        if let Some(record) = read_record::<crate::hostname::Record>(root, app, crate::hostname::RECORD_FILE)? {
            for host in record.previous {
                // A retired hostname still belongs to the app for redirects.
                routes.entry(("host".into(), host.trim_end_matches('.').to_ascii_lowercase())).or_insert(false);
            }
        }
        if let Some(record) = read_record::<crate::domain::Record>(root, app, crate::domain::RECORD_FILE)? {
            route_domain(&mut routes, record);
        }
        if let Some(record) =
            read_record::<crate::path::Record>(root, app, crate::path::RECORD_FILE)?.filter(|record| record.enabled)
        {
            routes.insert(("path".into(), app.to_owned()), true);
            if let Some(name) = record.name {
                routes.insert(("path".into(), name), true);
            }
        }
        let settings = Settings::read(root, app)?;
        let deployment = settings.deployment(installed, "http://localhost");
        let mut declarations = crate::schedule::paused_schedules(&deployment);
        for declaration in &mut declarations {
            if let Some(declaration) = declaration.as_object_mut() {
                declaration.remove("paused");
            }
        }
        Ok(Self {
            hostname: deployment.hostname,
            has_sql_schedule: declarations.iter().any(|job| job["cron"].is_null()),
            has_cron: declarations.iter().any(|job| !job["cron"].is_null()),
            schedules: serde_json::to_string(&declarations)?,
            routes,
        })
    }
}

fn route_domain(routes: &mut BTreeMap<(String, String), bool>, record: crate::domain::Record) {
    let host = record.hostname.trim_end_matches('.').to_ascii_lowercase();
    routes.entry(("host".into(), host)).and_modify(|serves| *serves |= record.verified).or_insert(record.verified);
}

fn install(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS installation_app_catalog(
            app_id TEXT PRIMARY KEY NOT NULL,
            publication_revision INTEGER,
            publication_cut TEXT,
            schedules TEXT,
            hostname TEXT,
            next_schedule_ms INTEGER,
            next_cron_ms INTEGER,
            pending_cut TEXT,
            deleted_at_ms INTEGER
        );
        CREATE TABLE IF NOT EXISTS installation_app_routes(
            kind TEXT NOT NULL CHECK(kind IN ('host','path')),
            address TEXT NOT NULL,
            app_id TEXT NOT NULL,
            pending INTEGER NOT NULL CHECK(pending IN (0,1)),
            serves INTEGER NOT NULL CHECK(serves IN (0,1)),
            PRIMARY KEY(kind,address,pending)
        );
        CREATE INDEX IF NOT EXISTS installation_app_schedule_due
            ON installation_app_catalog(next_schedule_ms) WHERE next_schedule_ms IS NOT NULL;
        CREATE INDEX IF NOT EXISTS installation_app_cron_due
            ON installation_app_catalog(next_cron_ms) WHERE next_cron_ms IS NOT NULL;
        CREATE INDEX IF NOT EXISTS installation_app_routes_by_app
            ON installation_app_routes(app_id,pending);",
    )?;
    crate::ensure_table_columns(
        db,
        "installation_app_catalog",
        &[("build_cut", "TEXT"), ("build_reference", "TEXT"), ("pending_build", "TEXT"), ("deleted_at_ms", "INTEGER")],
    )?;
    Ok(())
}

const ROUTE_HOLDER: &str = "SELECT app_id FROM installation_app_routes
    WHERE kind=?1 AND address=?2 AND app_id<>?3 LIMIT 1";

fn check_reservation(query: &mut rusqlite::Statement<'_>, kind: &str, address: &str, app: &str) -> Result<()> {
    let holder: Option<String> = query.query_row(params![kind, address, app], |row| row.get(0)).optional()?;
    if let Some(holder) = holder {
        anyhow::bail!("Address {address} is already reserved by app {holder}.");
    }
    Ok(())
}

fn write_routes(db: &Connection, app: &str, publication: &Publication, pending: bool) -> Result<()> {
    db.execute("DELETE FROM installation_app_routes WHERE app_id=?1 AND pending=?2", params![app, pending])?;
    if publication.routes.is_empty() {
        return Ok(());
    }
    let mut reservation = db.prepare(ROUTE_HOLDER)?;
    let mut insert = None;
    for ((kind, address), serves) in &publication.routes {
        check_reservation(&mut reservation, kind, address, app)?;
        let writer = match &mut insert {
            Some(statement) => statement,
            None => insert.insert(db.prepare(
                "INSERT INTO installation_app_routes(kind,address,app_id,pending,serves) VALUES(?1,?2,?3,?4,?5)",
            )?),
        };
        writer.execute(params![kind, address, app, pending, serves])?;
    }
    Ok(())
}

pub(crate) async fn prepare(state: &AppState, app: &str, cut: &PreparedAppCut) -> Result<()> {
    let publication = Publication::read(&state.data_root, app)?;
    let digest = cut.sha256().to_owned();
    let app = app.to_owned();
    let build = build_reference(cut)?;
    database::transaction(state, move |tx| {
        stage(tx, &app, &publication, &digest)?;
        stage_build(tx, &app, &digest, build)
    })
    .await
}

pub(crate) fn stage_import(tx: &Connection, root: &Path, app: &str, cut: &PreparedAppCut) -> Result<()> {
    stage(tx, app, &Publication::read(root, app)?, cut.sha256())?;
    stage_build(tx, app, cut.sha256(), build_reference(cut)?)
}

fn build_reference(cut: &PreparedAppCut) -> Result<Option<String>> {
    published_build_in(cut.metadata())
}

/// The build that the metadata of an app cut names.
pub(crate) fn published_build_in(metadata: &serde_json::Value) -> Result<Option<String>> {
    Ok(metadata.get("publishedBuild").filter(|build| !build.is_null()).map(serde_json::to_string).transpose()?)
}

fn stage_build(db: &Connection, app: &str, digest: &str, build: Option<String>) -> Result<()> {
    ensure!(
        db.execute(
            "UPDATE installation_app_catalog SET pending_build=?3
                        WHERE app_id=?1 AND pending_cut=?2",
            params![app, digest, build]
        )? == 1,
        "The build must belong to the staged cut."
    );
    Ok(())
}

pub(crate) fn confirmed_build(db: &Connection, app: &str, hostname: Option<&str>) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT build_reference FROM installation_app_catalog c
         WHERE app_id=?1 AND deleted_at_ms IS NULL AND pending_cut IS NULL
           AND build_reference IS NOT NULL AND build_cut=json_extract(publication_cut, '$.sha256')
           AND (?2 IS NULL OR (hostname=?2 AND EXISTS(
             SELECT 1 FROM installation_app_routes r WHERE r.app_id=c.app_id AND r.pending=0
               AND r.serves=1 AND r.kind='host' AND r.address=?2)))",
            params![app, hostname],
            |row| row.get(0),
        )
        .optional()?)
}

pub(crate) fn recoverable_builds(db: &Connection) -> Result<std::collections::HashSet<String>> {
    if !crate::table_exists(db, "installation_app_catalog")?
        || !crate::table_has_column(db, "installation_app_catalog", "build_cut")?
    {
        return Ok(Default::default());
    }
    let ids = crate::query_rows(
        db,
        "SELECT app_id FROM installation_app_catalog
         WHERE deleted_at_ms IS NULL AND pending_cut IS NULL AND build_reference IS NOT NULL
           AND build_cut=json_extract(publication_cut, '$.sha256')",
        [],
        |row| row.get::<_, String>(0),
    )?;
    Ok(ids.into_iter().collect())
}

pub(crate) fn has_recoverable_build(root: &Path, app: &str) -> Result<bool> {
    let db = database::open(root)?;
    Ok(confirmed_build(&db, app, None)?.is_some())
}

pub(crate) async fn published_build(state: &AppState, app: &str, host: &str) -> Result<Option<String>> {
    let (app, host) = (app.to_owned(), host.to_owned());
    database::read(state, move |db| confirmed_build(db, &app, Some(&host))).await
}

pub(crate) fn check_import(tx: &Connection, root: &Path, app: &str) -> Result<()> {
    install(tx)?;
    let publication = Publication::read(root, app)?;
    ensure!(!is_deleted_on(tx, app)?, "App {app} has a deletion tombstone and cannot be restored.");
    let pending: Option<String> = tx
        .query_row("SELECT app_id FROM installation_app_catalog WHERE pending_cut IS NOT NULL LIMIT 1", [], |row| {
            row.get(0)
        })
        .optional()?;
    ensure!(
        pending.is_none(),
        "App {app} cannot be restored while app {} has an unresolved catalog change.",
        pending.unwrap_or_default()
    );
    if !publication.routes.is_empty() {
        let mut reservation = tx.prepare(ROUTE_HOLDER)?;
        for (kind, address) in publication.routes.keys() {
            check_reservation(&mut reservation, kind, address, app)?;
        }
    }
    Ok(())
}

fn stage(tx: &Connection, app: &str, publication: &Publication, digest: &str) -> Result<()> {
    install(tx)?;
    ensure!(!is_deleted_on(tx, app)?, "App {app} has a deletion tombstone and cannot be published.");
    ensure!(
        tx.execute(
            "INSERT INTO installation_app_catalog(app_id,pending_cut) VALUES(?1,?2)
             ON CONFLICT(app_id) DO UPDATE SET pending_cut=excluded.pending_cut
             WHERE pending_cut IS NULL",
            params![app, digest],
        )? == 1,
        "App {app} has an unresolved catalog change."
    );
    write_routes(tx, app, publication, true)
}

fn reconcile(tx: &Connection, app: &str, publication: &Publication, cut: &AppCutRef) -> Result<()> {
    ensure!(!is_deleted_on(tx, app)?, "App {app} has a deletion tombstone and cannot be reconciled.");
    // The authenticated cut is authoritative on restart, including when the
    // prepared candidate never reached the remote head.
    tx.execute(
        "UPDATE installation_app_catalog SET
            build_reference=CASE WHEN pending_cut=?2 THEN pending_build ELSE build_reference END,
            build_cut=CASE WHEN pending_cut=?2 THEN pending_cut ELSE build_cut END,
            pending_build=NULL WHERE app_id=?1",
        params![app, cut.sha256],
    )?;
    write_routes(tx, app, publication, false)?;
    tx.execute("DELETE FROM installation_app_routes WHERE app_id=?1 AND pending=1", [app])?;
    tx.execute(
        "INSERT INTO installation_app_catalog(app_id,publication_revision,publication_cut,schedules,hostname,next_schedule_ms,next_cron_ms)
         VALUES(?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(app_id) DO UPDATE SET publication_revision=excluded.publication_revision,
         publication_cut=excluded.publication_cut,schedules=excluded.schedules,hostname=excluded.hostname,
         next_schedule_ms=excluded.next_schedule_ms,next_cron_ms=excluded.next_cron_ms,pending_cut=NULL",
        params![app, cut.published_revision, serde_json::to_string(cut)?, publication.schedules,
            publication.hostname, publication.has_sql_schedule.then_some(0), publication.has_cron.then_some(0)],
    )?;
    Ok(())
}

pub(crate) async fn confirm(state: &AppState, app: &str, cut: AppCutRef) -> Result<()> {
    let app = app.to_owned();
    let publication = Publication::read(&state.data_root, &app)?;
    database::transaction(state, move |tx| {
        let pending: String =
            tx.query_row("SELECT pending_cut FROM installation_app_catalog WHERE app_id=?1", [&app], |row| row.get(0))?;
        ensure!(pending == cut.sha256, "App {app} confirmed a different catalog change.");
        reconcile(tx, &app, &publication, &cut)
    })
    .await
}

// Used after verified resident recovery and after resuming imports. Bootstrap
// and legacy catalogs can be filled without reopening any app SQLite files.
pub(crate) async fn recover(state: &AppState, apps: &[String]) -> Result<()> {
    let mut publications = Vec::with_capacity(apps.len());
    for app in apps {
        if is_deleted(state, app).await? {
            continue;
        }
        let Some(db) = state.app_recovery.database(app) else {
            continue;
        };
        let cut = db.app_cut_ref().await?.context("Recovered app has no confirmed cut.")?;
        let id = app.clone();
        let digest = cut.sha256.clone();
        let expected = serde_json::to_string(&cut)?;
        let current = database::read(state, move |db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM installation_app_catalog
             WHERE app_id=?1 AND deleted_at_ms IS NULL AND pending_cut IS NULL
             AND publication_cut=?2 AND (build_reference IS NULL OR build_cut=?3))",
                params![id, expected, digest],
                |row| row.get::<_, bool>(0),
            )?)
        })
        .await?;
        if current {
            continue;
        }
        let publication = Publication::read(&state.data_root, app)?;
        let build = state.app_recovery.recovered_build(app, &cut).await?;
        publications.push((app.clone(), publication, cut, build));
    }
    if publications.is_empty() {
        return Ok(());
    }
    database::transaction(state, move |tx| {
        install(tx)?;
        // Clear the routes of all changed projections before installing any
        // replacement. Historical restore can swap addresses between apps.
        for (app, _, _, _) in &publications {
            tx.execute("DELETE FROM installation_app_routes WHERE app_id=?1", [app])?;
        }
        for (app, publication, cut, build) in publications {
            reconcile(tx, &app, &publication, &cut)?;
            set_build(tx, &app, &cut, build)?;
        }
        Ok(())
    })
    .await
}

fn set_build(tx: &Connection, app: &str, cut: &AppCutRef, build: Option<String>) -> Result<()> {
    tx.execute(
        "UPDATE installation_app_catalog SET build_reference=?2,build_cut=?3 WHERE app_id=?1",
        params![app, build, cut.sha256],
    )?;
    Ok(())
}

/// Records the publication that an import or a restore confirmed. A volume without
/// the build serves the app only when the catalog says where the bucket keeps it.
pub(crate) fn confirm_import(
    tx: &Connection,
    root: &Path,
    app: &str,
    cut: &AppCutRef,
    build: Option<String>,
) -> Result<()> {
    install(tx)?;
    let publication = Publication::read(root, app)?;
    reconcile(tx, app, &publication, cut)?;
    set_build(tx, app, cut, build)
}

pub(crate) async fn clear_unconfirmed(state: &AppState, app: &str) -> Result<()> {
    let app = app.to_owned();
    database::transaction(state, move |tx| {
        if crate::exact_table_exists(tx, "installation_app_catalog")? {
            tx.execute("DELETE FROM installation_app_routes WHERE app_id=?1 AND pending=1", [&app])?;
            tx.execute(
                "UPDATE installation_app_catalog SET pending_cut=NULL,pending_build=NULL WHERE app_id=?1",
                [&app],
            )?;
        }
        Ok(())
    })
    .await
}

pub(crate) fn enabled(state: &AppState) -> bool {
    state.app_recovery.protects(crate::app_recovery::storage::INSTALLATION_ID)
}

pub(crate) async fn initialize(state: &AppState) -> Result<()> {
    if enabled(state) {
        // The writer rotates overdue snapshots before admitting work. A schema
        // check on a current catalog should leave that to normal maintenance.
        let root = state.data_root.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut db = database::open(&root)?;
            let tx = db.transaction()?;
            install(&tx)?;
            tx.commit()?;
            db.verify_read()
        })
        .await??;
    }
    Ok(())
}

/// Rebuilds missing phase 2 projections from installed publication files.
/// This migration does not open app SQLite databases or contact app heads.
pub(crate) async fn backfill_legacy(state: &AppState, apps: &[String]) -> Result<()> {
    let mut existing = database::read(state, |db| {
        if !crate::exact_table_exists(db, "installation_app_catalog")? {
            return Ok(std::collections::HashSet::new());
        }
        let projected = crate::query_rows(
            db,
            "SELECT app_id FROM installation_app_catalog
             WHERE publication_cut IS NOT NULL OR pending_cut IS NOT NULL
                 OR deleted_at_ms IS NOT NULL OR hostname IS NOT NULL",
            [],
            |row| row.get::<_, String>(0),
        )?;
        Ok(projected.into_iter().collect::<std::collections::HashSet<_>>())
    })
    .await?;
    for app in apps {
        if !existing.insert(app.clone()) || !layout::record(&state.data_root, app).is_file() {
            continue;
        }
        let app_id = app.clone();
        let publication = match Publication::read(&state.data_root, &app_id) {
            Ok(publication) => publication,
            Err(error) => {
                eprintln!("Could not backfill the cached publication for apps/{app_id}: {error:#}");
                continue;
            }
        };
        database::transaction(state, move |tx| {
            install(tx)?;
            if is_deleted_on(tx, &app_id)? {
                return Ok(());
            }
            let existing: Option<(Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT publication_cut,pending_cut FROM installation_app_catalog WHERE app_id=?1",
                    [&app_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if existing.as_ref().is_some_and(|(cut, pending)| cut.is_some() || pending.is_some()) {
                return Ok(());
            }
            tx.execute("DELETE FROM installation_app_routes WHERE app_id=?1 AND pending=0", [&app_id])?;
            write_routes(tx, &app_id, &publication, false)?;
            tx.execute(
                "INSERT INTO installation_app_catalog(app_id,schedules,hostname,next_schedule_ms,next_cron_ms)
                 VALUES(?1,?2,?3,?4,?5)
                 ON CONFLICT(app_id) DO UPDATE SET schedules=excluded.schedules,hostname=excluded.hostname,
                 next_schedule_ms=COALESCE(installation_app_catalog.next_schedule_ms,excluded.next_schedule_ms),
                 next_cron_ms=COALESCE(installation_app_catalog.next_cron_ms,excluded.next_cron_ms)",
                params![
                    app_id,
                    publication.schedules,
                    publication.hostname,
                    publication.has_sql_schedule.then_some(0i64),
                    publication.has_cron.then_some(0i64)
                ],
            )?;
            Ok(())
        })
        .await?;
    }
    Ok(())
}

pub(crate) async fn route(state: &AppState, kind: &'static str, address: &str) -> Result<Option<String>> {
    let address = address.trim_end_matches('.').to_ascii_lowercase();
    database::read(state, move |db| {
        Ok(db
            .query_row(
                "SELECT app_id FROM installation_app_routes
             WHERE kind=?1 AND address=?2 AND pending=0 AND serves=1
               AND NOT EXISTS(SELECT 1 FROM installation_app_catalog c
                              WHERE c.app_id=installation_app_routes.app_id AND c.deleted_at_ms IS NOT NULL)",
                params![kind, address],
                |row| row.get(0),
            )
            .optional()?)
    })
    .await
}

pub(crate) async fn pending_changes(state: &AppState) -> Result<Vec<String>> {
    database::read(state, |db| {
        if !crate::exact_table_exists(db, "installation_app_catalog")? {
            return Ok(Vec::new());
        }
        Ok(crate::query_rows(
            db,
            "SELECT app_id FROM installation_app_catalog WHERE pending_cut IS NOT NULL ORDER BY app_id",
            [],
            |row| row.get(0),
        )?)
    })
    .await
}

pub(crate) struct TimedApp {
    pub hostname: String,
    pub cut: Option<String>,
    pub schedule_due: bool,
    pub cron_due: bool,
}

pub(crate) async fn timed_apps(state: &AppState, now: u64) -> Result<Vec<TimedApp>> {
    database::read(state, move |db| {
        if !crate::exact_table_exists(db, "installation_app_catalog")? {
            return Ok(Vec::new());
        }
        Ok(crate::query_rows(
            db,
            "SELECT hostname,publication_cut,COALESCE(next_schedule_ms<=?1,0),COALESCE(next_cron_ms<=?1,0)
             FROM installation_app_catalog WHERE deleted_at_ms IS NULL
               AND (next_schedule_ms<=?1 OR next_cron_ms<=?1)",
            [now],
            |row| {
                Ok(TimedApp {
                    hostname: row.get(0)?,
                    cut: row.get(1)?,
                    schedule_due: row.get(2)?,
                    cron_due: row.get(3)?,
                })
            },
        )?)
    })
    .await
}

fn is_deleted_on(db: &Connection, app: &str) -> Result<bool> {
    if !crate::exact_table_exists(db, "installation_app_catalog")?
        || !crate::table_has_column(db, "installation_app_catalog", "deleted_at_ms")?
    {
        return Ok(false);
    }
    Ok(db
        .query_row("SELECT deleted_at_ms IS NOT NULL FROM installation_app_catalog WHERE app_id=?1", [app], |row| {
            row.get(0)
        })
        .optional()?
        .unwrap_or(false))
}

pub(crate) async fn is_deleted(state: &AppState, app: &str) -> Result<bool> {
    let app = app.to_owned();
    database::read(state, move |db| is_deleted_on(db, &app)).await
}

pub(crate) async fn deleted_apps(state: &AppState) -> Result<std::collections::HashSet<String>> {
    database::read(state, deleted_on).await
}

pub(crate) fn deleted_on(db: &Connection) -> Result<std::collections::HashSet<String>> {
    if !crate::exact_table_exists(db, "installation_app_catalog")?
        || !crate::table_has_column(db, "installation_app_catalog", "deleted_at_ms")?
    {
        return Ok(std::collections::HashSet::new());
    }
    Ok(crate::query_rows(
        db,
        "SELECT app_id FROM installation_app_catalog WHERE deleted_at_ms IS NOT NULL",
        [],
        |row| row.get(0),
    )?
    .into_iter()
    .collect())
}

pub(crate) async fn tombstone(state: &AppState, app: &str) -> Result<()> {
    let app_id = app.to_owned();
    database::transaction(state, move |tx| {
        install(tx)?;
        tx.execute(
            "INSERT INTO installation_app_catalog(app_id,deleted_at_ms) VALUES(?1,?2)
             ON CONFLICT(app_id) DO UPDATE SET deleted_at_ms=COALESCE(deleted_at_ms,excluded.deleted_at_ms),
             next_schedule_ms=NULL,next_cron_ms=NULL,pending_cut=NULL",
            params![app_id, crate::now_ms() as i64],
        )?;
        tx.execute("DELETE FROM installation_app_routes WHERE app_id=?1", [&app_id])?;
        Ok(())
    })
    .await?;
    ensure!(is_deleted(state, app).await?, "App {app} deletion tombstone did not persist.");
    Ok(())
}

pub(crate) async fn set_schedule_deadline(state: &AppState, app: String, cut: Option<String>, at: u64) -> Result<()> {
    database::transaction(state, move |tx| {
        let cut = match cut {
            Some(cut) => Some(cut),
            None => tx
                .query_row(
                    "SELECT publication_cut FROM installation_app_catalog WHERE app_id=?1 AND pending_cut IS NULL",
                    [&app],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten(),
        };
        tx.execute(
            "UPDATE installation_app_catalog SET next_schedule_ms=?3
             WHERE app_id=?1 AND publication_cut IS ?2 AND pending_cut IS NULL",
            params![app, cut, at],
        )?;
        Ok(())
    })
    .await
}

pub(crate) async fn set_cron_deadline(state: &AppState, app: &str, cut: Option<&str>, at: Option<u64>) -> Result<()> {
    let (app, cut) = (app.to_owned(), cut.map(str::to_owned));
    database::transaction(state, move |tx| {
        let cut = match cut {
            Some(cut) => Some(cut),
            None => tx
                .query_row(
                    "SELECT publication_cut FROM installation_app_catalog WHERE app_id=?1 AND pending_cut IS NULL",
                    [&app],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten(),
        };
        tx.execute(
            "UPDATE installation_app_catalog SET next_cron_ms=?3
             WHERE app_id=?1 AND publication_cut IS ?2 AND pending_cut IS NULL",
            params![app, cut, at],
        )?;
        Ok(())
    })
    .await
}

pub(super) fn reset(tx: &Connection) -> Result<()> {
    if crate::exact_table_exists(tx, "installation_app_catalog")? {
        tx.execute_batch("DELETE FROM installation_app_routes; DELETE FROM installation_app_catalog;")?;
    }
    Ok(())
}

pub(super) fn delete_app(db: &Connection, app: &str) -> Result<()> {
    install(db)?;
    db.execute(
        "UPDATE installation_app_catalog SET deleted_at_ms=COALESCE(deleted_at_ms,?2),
         next_schedule_ms=NULL,next_cron_ms=NULL,pending_cut=NULL WHERE app_id=?1",
        params![app, crate::now_ms() as i64],
    )?;
    db.execute("DELETE FROM installation_app_routes WHERE app_id=?1", [app])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn projection(address: &str) -> Publication {
        Publication {
            hostname: "menu.localhost".into(),
            has_cron: false,
            has_sql_schedule: false,
            routes: BTreeMap::from([(("path".into(), address.into()), true)]),
            schedules: "[]".into(),
        }
    }

    fn reference(digest: &str, revision: u64) -> AppCutRef {
        AppCutRef {
            key: format!("cuts/{digest}"),
            sha256: digest.into(),
            sequence: revision,
            published_revision: revision,
            permissions_sha256: "permissions".into(),
        }
    }

    #[test]
    fn catalog_upgrade_keeps_build_metadata_and_tombstones() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE installation_app_catalog(
                app_id TEXT PRIMARY KEY NOT NULL, publication_revision INTEGER,
                publication_cut TEXT, schedules TEXT, hostname TEXT, next_schedule_ms INTEGER,
                next_cron_ms INTEGER, pending_cut TEXT, build_reference TEXT
             );
             INSERT INTO installation_app_catalog(app_id,build_reference) VALUES('a','saved');",
        )?;
        install(&db)?;
        db.execute("UPDATE installation_app_catalog SET deleted_at_ms=42", [])?;
        install(&db)?;
        let saved: String = db.query_row(
            "SELECT build_reference FROM installation_app_catalog
             WHERE app_id='a' AND build_cut IS NULL AND pending_build IS NULL",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(saved, "saved");
        assert!(is_deleted_on(&db, "a")?);
        assert!(stage(&db, "a", &projection("menu"), "next").is_err());
        Ok(())
    }

    #[test]
    #[ignore = "times catalog setup and staging a publication"]
    fn bench_round5_catalog() -> Result<()> {
        let publication = projection("menu");
        for case in ["fresh", "installed", "stage"] {
            let db = Connection::open_in_memory()?;
            if case != "fresh" {
                install(&db)?;
            }
            let mut samples = Vec::new();
            for run in 0..36 {
                let tx = db.unchecked_transaction()?;
                let start = std::time::Instant::now();
                if case == "stage" {
                    stage(&tx, "app", &publication, "next")?;
                } else {
                    install(&tx)?;
                }
                let elapsed = start.elapsed().as_nanos();
                assert!(crate::table_has_column(&tx, "installation_app_catalog", "pending_build")?);
                if case == "stage" {
                    let pending: String = tx.query_row(
                        "SELECT pending_cut FROM installation_app_catalog WHERE app_id='app'",
                        [],
                        |row| row.get(0),
                    )?;
                    assert_eq!(pending, "next");
                }
                tx.rollback()?;
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("catalog case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
        Ok(())
    }

    #[test]
    fn only_a_confirmed_current_publication_can_serve_assets() -> Result<()> {
        let db = Connection::open_in_memory()?;
        install(&db)?;
        let mut published = projection("menu");
        published.routes.insert(("host".into(), published.hostname.clone()), true);
        let host = Some(published.hostname.as_str());
        stage(&db, "menu", &published, "first")?;
        stage_build(&db, "menu", "first", Some("manifest".into()))?;
        assert!(confirmed_build(&db, "menu", host)?.is_none());
        reconcile(&db, "menu", &published, &reference("first", 1))?;
        assert_eq!(confirmed_build(&db, "menu", host)?.as_deref(), Some("manifest"));
        assert!(confirmed_build(&db, "menu", Some("retired.localhost"))?.is_none());
        stage(&db, "menu", &published, "second")?;
        stage_build(&db, "menu", "second", Some("candidate".into()))?;
        assert!(confirmed_build(&db, "menu", host)?.is_none());
        reconcile(&db, "menu", &published, &reference("first", 1))?;
        assert_eq!(confirmed_build(&db, "menu", host)?.as_deref(), Some("manifest"));
        db.execute("UPDATE installation_app_catalog SET deleted_at_ms=1", [])?;
        assert!(confirmed_build(&db, "menu", host)?.is_none());
        Ok(())
    }

    #[test]
    fn route_writes_preserve_reservations_and_roll_back_late_conflicts() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        install(&db)?;
        let mut publication = projection("menu");
        publication.routes.insert(("host".into(), "old.localhost".into()), false);
        for pending in [false, true] {
            let tx = db.transaction()?;
            write_routes(&tx, "menu", &publication, !pending)?;
            let mut other = projection("menu");
            other.routes.insert(("host".into(), "free.localhost".into()), true);
            let error = write_routes(&tx, "other", &other, pending).unwrap_err();
            assert_eq!(error.to_string(), "Address menu is already reserved by app menu.");
            tx.rollback()?;
        }

        write_routes(&db, "menu", &publication, false)?;
        write_routes(&db, "menu", &publication, true)?;
        publication.routes.clear();
        write_routes(&db, "menu", &publication, true)?;
        let rows = crate::query_rows(
            &db,
            "SELECT address, serves FROM installation_app_routes
             WHERE app_id='menu' AND pending=0 ORDER BY address",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
        )?;
        assert_eq!(rows, [("menu".to_owned(), true), ("old.localhost".to_owned(), false)]);
        let count: usize = db.query_row("SELECT count(*) FROM installation_app_routes", [], |row| row.get(0))?;
        assert_eq!(count, 2);
        Ok(())
    }

    #[test]
    #[ignore = "times route replacement inside a publication transaction"]
    fn bench_round6_routewrites() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        install(&db)?;
        write_routes(&db, "menu", &projection("old"), false)?;
        for case in ["empty", "single", "mixed", "history"] {
            let mut publication = projection("menu");
            publication.routes.clear();
            if case != "empty" {
                publication.routes.insert(("host".into(), publication.hostname.clone()), true);
            }
            if matches!(case, "mixed" | "history") {
                publication.routes.insert(("host".into(), "menu.example.com".into()), true);
                publication.routes.insert(("path".into(), "menu".into()), true);
                publication.routes.insert(("path".into(), "lunch".into()), true);
            }
            if case == "history" {
                for i in 0..16 {
                    publication.routes.insert(("host".into(), format!("old-{i}.localhost")), false);
                }
            }
            let mut samples = Vec::new();
            for run in 0..36 {
                let tx = db.transaction()?;
                let start = std::time::Instant::now();
                write_routes(&tx, "menu", &publication, false)?;
                let elapsed = start.elapsed().as_nanos();
                let count: usize = tx.query_row(
                    "SELECT count(*) FROM installation_app_routes WHERE app_id='menu' AND pending=0",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(count, publication.routes.len());
                tx.rollback()?;
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("routewrites case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
        Ok(())
    }

    #[test]
    fn recovery_exposes_only_the_routes_of_the_confirmed_cut() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        install(&db)?;
        let old = projection("old-menu");
        let new = projection("new-menu");
        let confirmed = reference("old", 1);
        let candidate = reference("new", 2);
        reconcile(&db, "menu", &old, &confirmed)?;

        let stage_candidate = |db: &mut Connection| -> Result<()> {
            let tx = db.transaction()?;
            stage(&tx, "menu", &new, &candidate.sha256)?;
            tx.commit()?;
            Ok(())
        };
        let current_route = |db: &Connection| -> Result<String> {
            Ok(db.query_row(
                "SELECT address FROM installation_app_routes WHERE app_id='menu' AND pending=0",
                [],
                |row| row.get(0),
            )?)
        };

        stage_candidate(&mut db)?;
        assert_eq!(current_route(&db)?, "old-menu");
        {
            let claim = db.transaction()?;
            assert!(stage(&claim, "another_app", &new, "another_cut").is_err());
        }
        // Death before publishing the head leaves the old route active and
        // releases the proposed address for another publication.
        reconcile(&db, "menu", &old, &confirmed)?;
        assert_eq!(current_route(&db)?, "old-menu");
        {
            let claim = db.transaction()?;
            stage(&claim, "another_app", &new, "another_cut")?;
        }
        stage_candidate(&mut db)?;
        // Death after confirming the head installs the new route on recovery.
        reconcile(&db, "menu", &new, &candidate)?;
        assert_eq!(current_route(&db)?, "new-menu");
        let (revision, pending): (u64, Option<String>) = db.query_row(
            "SELECT publication_revision,pending_cut FROM installation_app_catalog WHERE app_id='menu'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!((revision, pending), (2, None));
        delete_app(&db, "menu")?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM installation_app_routes", [], |row| { row.get::<_, u64>(0) })?,
            0
        );
        Ok(())
    }

    #[tokio::test]
    async fn deletion_tombstone_persists_and_prevents_route_recovery() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-app-tombstone-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let state = crate::AppState::for_test(&root);
        let published = projection("durable-path");
        let cut = reference("durable-cut", 1);
        database::transaction(&state, move |tx| {
            install(tx)?;
            reconcile(tx, "durable-app", &published, &cut)
        })
        .await?;
        assert_eq!(route(&state, "path", "durable-path").await?, Some("durable-app".into()));

        tombstone(&state, "durable-app").await?;
        assert_eq!(route(&state, "path", "durable-path").await?, None);
        assert!(is_deleted(&state, "durable-app").await?);

        let reopened = crate::AppState::for_test(&root);
        assert!(is_deleted(&reopened, "durable-app").await?);
        let publication = projection("durable-path");
        assert!(
            database::transaction(&reopened, move |tx| stage(tx, "durable-app", &publication, "again")).await.is_err()
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn direct_upgrade_backfills_routes_and_due_schedules_from_installed_files() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-catalog-upgrade-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let app = "durable_upgrade_app";
        let actions = serde_json::json!({"version":1,"actions":{
            "holds.release": {
                "kind": "mutation", "access": "authenticated", "schedule": {"every":"15m"},
                "statement":"UPDATE holds SET released_at=?1", "bindings":[{"source":"kernel","field":"now"}]
            }
        }})
        .to_string();
        let deployment = crate::Deployment {
            id: app.into(),
            project_id: app.into(),
            project_name: "Upgrade fixture".into(),
            slug: "upgrade".into(),
            url: "http://upgrade.localhost".into(),
            created_at: crate::now_ms(),
            released_at: 0,
            source_digest: None,
            manifest: serde_json::json!({"visibility":"public"}),
            hostname: "upgrade.localhost".into(),
            actions: actions.clone(),
            artifact_version: "v1".into(),
            signup_policy: crate::SignupPolicy::default(),
            sign_in_methods: crate::default_sign_in_methods(),
            modules: crate::modules::defaults(),
            contact_email: None,
            released_schema: String::new(),
            server: None,
        };
        std::fs::create_dir_all(crate::layout::folder(&root, app))?;
        std::fs::create_dir_all(crate::layout::private(&root, app))?;
        let settings = crate::Settings::of(&deployment);
        settings.write(&root).await?;
        let installed = crate::Installed {
            hostname: deployment.hostname.clone(),
            created_at: deployment.created_at,
            released_at: Some(0),
            source_digest: None,
            actions,
            artifact_version: "v1".into(),
            released: settings.released.clone(),
        };
        std::fs::write(crate::layout::record(&root, app), serde_json::to_vec(&installed)?)?;

        let state = crate::AppState::for_test(&root);
        state.app_recovery.mark_unavailable(crate::app_recovery::storage::INSTALLATION_ID);
        initialize(&state).await?;
        backfill_legacy(&state, &[app.into()]).await?;
        assert_eq!(route(&state, "host", "upgrade.localhost").await?, Some(app.into()));
        let due = timed_apps(&state, crate::now_ms()).await?;
        assert_eq!(due.len(), 1);
        assert!(due[0].schedule_due);
        assert_eq!(due[0].cut, None);

        std::fs::write(crate::layout::record(&root, app), "{")?;
        backfill_legacy(&state, &[app.into()]).await?;
        assert_eq!(route(&state, "host", "upgrade.localhost").await?, Some(app.into()));
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
