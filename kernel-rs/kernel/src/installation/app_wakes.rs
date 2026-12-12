//! Durable deadlines for queues whose rows live in an app database.
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

use super::database;
use crate::{AppState, NamedLockGuard, execution::WorkResource};

fn name(resource: WorkResource) -> &'static str {
    match resource {
        WorkResource::Calls => "calls",
        WorkResource::Notices => "notices",
        WorkResource::FileIntake => "file-intake",
        WorkResource::Documents => "documents",
    }
}

fn install(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS installation_app_wakes(
            resource TEXT NOT NULL, app_id TEXT NOT NULL, next_wake_ms INTEGER NOT NULL,
            PRIMARY KEY(resource,app_id)
        );
        CREATE INDEX IF NOT EXISTS installation_app_wakes_due
            ON installation_app_wakes(resource,next_wake_ms,app_id);
        CREATE TABLE IF NOT EXISTS installation_app_wake_migrations(resource TEXT PRIMARY KEY NOT NULL);
        CREATE TABLE IF NOT EXISTS installation_app_wake_backfill(
            resource TEXT PRIMARY KEY NOT NULL, after_app_id TEXT NOT NULL
        );",
    )?;
    Ok(())
}

fn enabled(state: &AppState) -> bool {
    state
        .app_recovery
        .protects(crate::app_recovery::storage::INSTALLATION_ID)
}

pub(crate) async fn lock(state: &AppState, resource: WorkResource, app: &str) -> NamedLockGuard {
    crate::named_lock(state, &format!("wake:{}:{app}", name(resource)), true).await
}

pub(crate) struct Reservation {
    guard: Option<NamedLockGuard>,
    dispatcher: std::sync::Arc<crate::execution::Dispatcher>,
    resource: WorkResource,
    app: String,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        drop(self.guard.take());
        // A request can be cancelled while its blocking SQL is still
        // committing. Wake from the reservation owner, not the request.
        self.dispatcher.wake(self.resource, &self.app);
    }
}

/// Keep the returned guard until the app transaction has committed or rolled
/// back. The durable deadline itself is the intent, even after a lost reply.
pub(crate) async fn reserve(
    state: &AppState,
    resource: WorkResource,
    app: &str,
) -> Result<Option<Reservation>> {
    if !enabled(state) {
        return Ok(None);
    }
    let reservation = Reservation {
        guard: Some(lock(state, resource, app).await),
        dispatcher: state.dispatcher.clone(),
        resource,
        app: app.to_owned(),
    };
    let resource = name(resource);
    let at = crate::now_ms() as i64;
    let app = app.to_owned();
    let query = app.clone();
    let covered = database::read(state, move |db| {
        if !crate::exact_table_exists(db, "installation_app_wakes")? {
            return Ok(false);
        }
        Ok(db.query_row(
            "SELECT next_wake_ms<=?3 FROM installation_app_wakes WHERE resource=?1 AND app_id=?2",
            params![resource, query, at],
            |row| row.get(0),
        ).optional()?.unwrap_or(false))
    })
    .await?;
    if !covered {
        database::transaction(state, move |tx| mark(tx, resource, &app, at)).await?;
    }
    Ok(Some(reservation))
}

pub(crate) async fn reserve_mutation(
    state: &AppState,
    app: &str,
    action: &crate::ActionDefinition,
) -> Result<Vec<Reservation>> {
    let mut wakes = Vec::new();
    for (declared, resource) in [
        (action.notify.is_some(), WorkResource::Notices),
        (action.issue.is_some(), WorkResource::Documents),
    ] {
        if declared && let Some(wake) = reserve(state, resource, app).await? {
            wakes.push(wake);
        }
    }
    Ok(wakes)
}

pub(crate) const QUEUES: [WorkResource; 4] = [
    WorkResource::Calls,
    WorkResource::Notices,
    WorkResource::Documents,
    WorkResource::FileIntake,
];

pub(crate) async fn reconcile(
    state: &AppState,
    resource: WorkResource,
    app: &str,
    probe: impl AsyncFnOnce() -> Result<Option<i64>>,
) -> Result<Option<i64>> {
    if !enabled(state) {
        return probe().await;
    }
    let _guard = lock(state, resource, app).await;
    let due = probe().await?;
    let resource = name(resource);
    let app = app.to_owned();
    let query = app.clone();
    let old =
        database::read(state, move |db| {
            if !crate::exact_table_exists(db, "installation_app_wakes")? {
                return Ok(None);
            }
            Ok(db.query_row(
            "SELECT next_wake_ms FROM installation_app_wakes WHERE resource=?1 AND app_id=?2",
            params![resource, query], |row| row.get::<_, i64>(0),
        ).optional()?)
        })
        .await?;
    if old != due {
        database::transaction(state, move |tx| {
            install(tx)?;
            match due {
                Some(at) => tx.execute(
                    "INSERT INTO installation_app_wakes(resource,app_id,next_wake_ms) VALUES(?1,?2,?3)
                     ON CONFLICT(resource,app_id) DO UPDATE SET next_wake_ms=excluded.next_wake_ms",
                    params![resource, app, at],
                )?,
                None => tx.execute("DELETE FROM installation_app_wakes WHERE resource=?1 AND app_id=?2", params![resource, app])?,
            };
            Ok(())
        }).await?;
    }
    Ok(due)
}

pub(crate) async fn migrated(state: &AppState, resource: WorkResource) -> Result<bool> {
    if !enabled(state) {
        return Ok(false);
    }
    let resource = name(resource);
    database::read(state, move |db| {
        Ok(crate::exact_table_exists(db, "installation_app_wake_migrations")? && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM installation_app_wake_migrations WHERE resource=?1)",
            [resource], |row| row.get(0),
        )?)
    })
    .await
}

pub(crate) async fn finish_migration(state: &AppState, resource: WorkResource) -> Result<()> {
    if enabled(state) {
        database::transaction(state, move |tx| {
            install(tx)?;
            tx.execute(
                "INSERT OR IGNORE INTO installation_app_wake_migrations VALUES(?1)",
                [name(resource)],
            )?;
            tx.execute("DELETE FROM installation_app_wake_backfill WHERE resource=?1", [name(resource)])?;
            Ok(())
        })
        .await?;
    }
    Ok(())
}

/// Last durably inspected app for an interrupted legacy queue backfill.
pub(crate) async fn backfill_after(state: &AppState, resource: WorkResource) -> Result<Option<String>> {
    if !enabled(state) { return Ok(None); }
    let resource = name(resource);
    database::read(state, move |db| {
        if !crate::exact_table_exists(db, "installation_app_wake_backfill")? {
            return Ok(None);
        }
        Ok(db.query_row(
            "SELECT after_app_id FROM installation_app_wake_backfill WHERE resource=?1",
            [resource], |row| row.get(0),
        ).optional()?)
    }).await
}

/// Commits one app's observed deadline before advancing the migration cursor.
/// If the process stops between these writes, the app is safely inspected again.
pub(crate) async fn record_backfill(
    state: &AppState,
    resource: WorkResource,
    app: &str,
    deadline: Option<i64>,
) -> Result<()> {
    reconcile(state, resource, app, async || Ok(deadline)).await?;
    let resource = name(resource);
    let app = app.to_owned();
    database::transaction(state, move |tx| {
        install(tx)?;
        tx.execute(
            "INSERT INTO installation_app_wake_backfill(resource,after_app_id) VALUES(?1,?2)
             ON CONFLICT(resource) DO UPDATE SET after_app_id=excluded.after_app_id",
            params![resource, app],
        )?;
        Ok(())
    }).await
}

pub(crate) async fn deadlines(
    state: &AppState,
    resource: WorkResource,
) -> Result<Vec<(String, i64)>> {
    database::read(state, move |db| {
        if !crate::exact_table_exists(db, "installation_app_wakes")? {
            return Ok(Vec::new());
        }
        Ok(crate::query_rows(db,
            "SELECT app_id,next_wake_ms FROM installation_app_wakes WHERE resource=?1 ORDER BY next_wake_ms,app_id",
            [name(resource)], |row| Ok((row.get(0)?, row.get(1)?)))?)
    }).await
}

pub(crate) fn instant(at: i64) -> std::time::Instant {
    let delay = at.saturating_sub(crate::now_ms() as i64).max(0) as u64;
    std::time::Instant::now() + std::time::Duration::from_millis(delay)
}

pub(crate) async fn recover_timers(
    state: &AppState,
    resource: WorkResource,
    timers: &mut crate::execution::AppTimers,
) -> Result<bool> {
    if !migrated(state, resource).await? {
        return Ok(false);
    }
    for (app, at) in deadlines(state, resource).await? {
        timers.schedule(app, instant(at));
    }
    Ok(true)
}

fn mark(tx: &Connection, resource: &str, app: &str, at: i64) -> Result<()> {
    install(tx)?;
    tx.execute("INSERT INTO installation_app_wakes(resource,app_id,next_wake_ms) VALUES(?1,?2,?3)
        ON CONFLICT(resource,app_id) DO UPDATE SET next_wake_ms=MIN(next_wake_ms,excluded.next_wake_ms)",
        params![resource, app, at])?;
    Ok(())
}

pub(crate) fn confirm_import(tx: &Connection, app: &str) -> Result<()> {
    for resource in QUEUES {
        mark(tx, name(resource), app, crate::now_ms() as i64)?;
    }
    Ok(())
}

pub(super) fn reset(tx: &Connection) -> Result<()> {
    if crate::exact_table_exists(tx, "installation_app_wakes")? {
        tx.execute("DELETE FROM installation_app_wakes", [])?;
    }
    if crate::exact_table_exists(tx, "installation_app_wake_migrations")? {
        tx.execute("DELETE FROM installation_app_wake_migrations", [])?;
    }
    if crate::exact_table_exists(tx, "installation_app_wake_backfill")? {
        tx.execute("DELETE FROM installation_app_wake_backfill", [])?;
    }
    Ok(())
}

pub(super) fn delete_app(db: &Connection, app: &str) -> Result<()> {
    crate::app_data::clear_existing_app_rows(db, &["installation_app_wakes"], app)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn legacy_backfill_persists_deadlines_before_finishing_migration() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-wake-backfill-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        drop(rusqlite::Connection::open(root.join("konae.sqlite"))?);
        let state = AppState::for_test(&root);
        state.app_recovery.mark_unavailable(crate::app_recovery::storage::INSTALLATION_ID);
        let deadline = crate::now_ms() as i64 - 1;

        record_backfill(&state, WorkResource::Calls, "fixture-due", Some(deadline)).await?;
        assert_eq!(backfill_after(&state, WorkResource::Calls).await?, Some("fixture-due".into()));
        assert!(!migrated(&state, WorkResource::Calls).await?);
        assert_eq!(deadlines(&state, WorkResource::Calls).await?, vec![("fixture-due".into(), deadline)]);

        finish_migration(&state, WorkResource::Calls).await?;
        assert!(migrated(&state, WorkResource::Calls).await?);
        assert_eq!(backfill_after(&state, WorkResource::Calls).await?, None);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
