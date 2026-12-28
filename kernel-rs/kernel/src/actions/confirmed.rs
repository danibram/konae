use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags, TransactionState, types::Value};
use tokio_util::sync::CancellationToken;

use super::ActionFailure;
use crate::{ActionDefinition, AppState, Deployment, Ran};

pub(super) struct PinnedReader(Connection);

struct Snapshot {
    revision: String,
    private: bool,
    retired: CancellationToken,
    reader: Mutex<Option<Connection>>,
}

#[derive(Default)]
pub(super) struct Readers(Mutex<HashMap<String, Arc<Snapshot>>>);

pub(super) struct Published<'a> {
    readers: &'a Readers,
    app: &'a str,
}

impl Readers {
    fn get(&self, app: &str, revision: &str, private: bool) -> Option<Arc<Snapshot>> {
        let readers = self.0.lock().unwrap_or_else(|e| e.into_inner());
        readers
            .get(app)
            .filter(|snapshot| snapshot.revision == revision && snapshot.private == private)
            .cloned()
    }

    pub(super) fn publish<'a>(
        &'a self,
        app: &'a str,
        revision: &str,
        private: bool,
        reader: PinnedReader,
    ) -> Published<'a> {
        let snapshot = Snapshot {
            revision: revision.to_owned(),
            private,
            retired: CancellationToken::new(),
            reader: Mutex::new(Some(reader.0)),
        };
        let mut readers = self.0.lock().unwrap_or_else(|e| e.into_inner());
        readers.insert(app.to_owned(), Arc::new(snapshot));
        Published { readers: self, app }
    }
}

impl Drop for Published<'_> {
    fn drop(&mut self) {
        let snapshot = self
            .readers
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(self.app);
        if let Some(snapshot) = snapshot {
            snapshot.retired.cancel();
            snapshot
                .reader
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
        }
    }
}

pub(super) fn pin(path: &Path) -> Result<PinnedReader> {
    let reader = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    crate::app_data::database::begin_snapshot(&reader)?;
    reader.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema)",
        [],
        |_| Ok(()),
    )?;
    ensure!(reader.transaction_state(Some("main"))? == TransactionState::Read);
    Ok(PinnedReader(reader))
}

impl Snapshot {
    fn read<T>(
        &self,
        fresh: impl FnOnce() -> bool,
        query: impl FnOnce(&Connection) -> Result<T>,
    ) -> Option<Result<T>> {
        let slot = self.reader.lock().ok()?;
        let reader = slot.as_ref()?;
        if self.retired.is_cancelled()
            || !fresh()
            || reader.transaction_state(Some("main")).ok()? != TransactionState::Read
        {
            return None;
        }
        let retired = self.retired.clone();
        crate::app_data::database::arm_cancellable_deadline(reader, move || retired.is_cancelled())
            .ok()?;
        let result = query(reader);
        if let Err(error) = &result {
            use rusqlite::ErrorCode::{AuthorizationForStatementDenied, OperationInterrupted};
            let code = error
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code);
            match code {
                Some(AuthorizationForStatementDenied) => return None,
                Some(OperationInterrupted) if self.retired.is_cancelled() => return None,
                _ => {}
            }
        }
        Some(result)
    }
}

pub(super) async fn try_query(
    state: &AppState,
    deployment: &Deployment,
    action: &ActionDefinition,
    params: &[Value],
    account: Option<&str>,
) -> Result<Option<Result<Ran>>, ActionFailure> {
    let commits = &state.guards.action_commits;
    if let Some(mut save) = commits.latest_save(&deployment.id, account) {
        if account.is_some() {
            let _ = save.changed().await;
        }
        return Ok(None);
    }
    if action.extra.contains_key("search")
        || !crate::installation::app_catalog::enabled(state)
        || crate::app_data::write_waits(state, &deployment.id)
    {
        return Ok(None);
    }
    let Some(snapshot) = commits.readers.get(
        &deployment.id,
        &deployment.artifact_version,
        crate::is_private(deployment),
    ) else {
        return Ok(None);
    };
    let permit = state
        .guards
        .statement_permit(&deployment.id)
        .await
        .map_err(ActionFailure::Busy)?;
    let Some(database) = state.app_recovery.database(&deployment.id) else {
        return Ok(None);
    };
    if state
        .app_recovery
        .ensure_data_and_identity(&deployment.id)
        .is_err()
    {
        return Ok(None);
    }
    let action = action.clone();
    let params = params.to_vec();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        snapshot.read(
            || database.can_read_precommit_snapshot(),
            |reader| super::execution::query_snapshot(reader, &action, params),
        )
    })
    .await
    .map_err(|error| ActionFailure::Internal(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temporary::TemporaryDirectory;

    #[test]
    fn retiring_a_reader_releases_the_wal_even_with_outstanding_handles() -> Result<()> {
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-reads-")?;
        let path = root.0.join("data.sqlite");
        crate::initialize_database(&path)?;
        let writer = Connection::open(&path)?;
        writer.busy_timeout(std::time::Duration::ZERO)?;
        writer.execute_batch("CREATE TABLE items (id INT); INSERT INTO items VALUES (1)")?;
        let reader = pin(&path)?;
        writer.execute_batch("INSERT INTO items VALUES (2); INSERT INTO items VALUES (3)")?;
        let readers = Readers::default();
        let publication = readers.publish("app", "v1", true, reader);
        let handle = readers.get("app", "v1", true).unwrap();
        assert!(readers.get("app", "v2", true).is_none());
        assert!(readers.get("app", "v1", false).is_none());
        let count = |db: &Connection| -> Result<i64> {
            Ok(db.query_row("SELECT count(*) FROM items", [], |row| row.get(0))?)
        };
        assert_eq!(handle.read(|| true, count).unwrap()?, 1);
        assert!(handle.read(|| false, count).is_none());
        let temp = |db: &Connection| -> Result<i64> {
            Ok(
                db.query_row("SELECT count(*) FROM temp.sqlite_schema", [], |row| {
                    row.get(0)
                })?,
            )
        };
        assert_eq!(temp(&writer)?, 0);
        assert!(handle.read(|| true, temp).is_none());
        let checkpoint = || {
            writer.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                row.get::<_, i64>(0)
            })
        };
        assert_eq!(checkpoint()?, 1);
        drop(publication);
        assert_eq!(checkpoint()?, 0);
        assert!(readers.get("app", "v1", true).is_none());
        assert!(handle.read(|| true, count).is_none());
        assert_eq!(count(&writer)?, 3);
        Ok(())
    }

    #[tokio::test]
    async fn retirement_interrupts_a_long_query_and_requests_a_locked_retry() -> Result<()> {
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-reads-")?;
        let path = root.0.join("data.sqlite");
        crate::initialize_database(&path)?;
        let readers = Readers::default();
        let publication = readers.publish("app", "v1", true, pin(&path)?);
        let handle = readers.get("app", "v1", true).unwrap();
        let (entered, started) = tokio::sync::oneshot::channel();
        let task = tokio::task::spawn_blocking(move || {
            handle.read(|| true, |reader| {
                entered.send(()).unwrap();
                tokio::runtime::Handle::current().block_on(handle.retired.cancelled());
                let error = reader.query_row(
                    "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<100000)
                     SELECT sum(n) FROM seq", [], |row| row.get::<_, i64>(0)
                ).unwrap_err();
                assert_eq!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::OperationInterrupted));
                Err::<(),_>(error.into())
            })
        });
        started.await?;
        drop(publication);
        assert!(task.await?.is_none());
        Ok(())
    }

    #[test]
    fn a_reused_reader_refuses_changes_and_bounds_each_result() -> Result<()> {
        let root = TemporaryDirectory::create(&std::env::temp_dir(), "konae-reads-")?;
        let path = root.0.join("data.sqlite");
        crate::initialize_database(&path)?;
        Connection::open(&path)?.execute_batch("CREATE TABLE entries (id INT)")?;
        let PinnedReader(reader) = pin(&path)?;
        let column: String = reader.query_row(
            "SELECT name FROM pragma_table_info('entries') LIMIT 1",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(column, "id");
        for sql in [
            "COMMIT",
            "ROLLBACK",
            "PRAGMA query_only=OFF",
            "CREATE TEMP TABLE scratch(x)",
            "SELECT name FROM temp.sqlite_schema",
            "SELECT load_extension('x')",
        ] {
            assert!(reader.prepare(sql).is_err(), "{sql}");
        }
        let query = |statement: &str| -> Result<Ran> {
            let action = serde_json::from_value(serde_json::json!({
                "kind": "query", "access": "anonymous", "statement": statement, "bindings": []
            }))?;
            super::super::execution::query_snapshot(&reader, &action, vec![])
        };
        let error = query(
            "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<1001)
                           SELECT n FROM seq LIMIT 1001",
        )
        .err()
        .unwrap();
        assert_eq!(
            error.to_string(),
            super::super::results::QUERY_RESULT_TOO_LARGE
        );
        assert_eq!(
            query("SELECT 1 AS x LIMIT 1")?.answer,
            serde_json::json!([{"x":1}])
        );
        Ok(())
    }
}
