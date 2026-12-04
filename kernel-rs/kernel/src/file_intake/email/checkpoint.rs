use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};

use super::{Binding, Cursor};
use crate::AppState;

pub(super) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS __konae_intake_email_checkpoints (
        source_id TEXT NOT NULL,
        mailbox_key TEXT NOT NULL,
        uid_validity INTEGER NOT NULL CHECK(uid_validity BETWEEN 1 AND 4294967295),
        uid INTEGER NOT NULL CHECK(uid BETWEEN 1 AND 4294967295),
        PRIMARY KEY (source_id, mailbox_key)
    ) WITHOUT ROWID;";

pub(super) async fn read(state: &AppState, binding: &Binding<'_>) -> Result<Option<Cursor>> {
    ensure!(
        crate::modules::is_reserved_name("__konae_intake_email_checkpoints"),
        "The File intake module must reserve the email checkpoint table."
    );
    let (deployment, source) = binding.target();
    let operation = state.copies.operations.clone().read_owned().await;
    let lock = crate::database_lock(state, &deployment.id).await;
    binding.ensure_available(state).await?;
    let path = crate::layout::database(&state.data_root, &deployment.id);
    let source = source.to_owned();
    let mailbox = binding.mailbox_key.clone();
    tokio::task::spawn_blocking(move || {
        let (_operation, _lock) = (operation, lock);
        if !crate::app_db::database_entry_present(&path)? {
            return Ok(None);
        }
        let db = crate::app_recovery::open_read_only(&path)?;
        let exists = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='__konae_intake_email_checkpoints' AND type='table')",
            [],
            |row| row.get::<_, bool>(0),
        )?;
        if !exists {
            return Ok(None);
        }
        get_cursor(&db, &source, &mailbox)
    })
    .await?
}

pub(super) async fn advance(
    state: &AppState,
    binding: &Binding<'_>,
    expected: Option<Cursor>,
    next: Cursor,
    versions: Vec<String>,
) -> Result<()> {
    let (deployment, source) = binding.target();
    let operation = state.copies.operations.clone().read_owned().await;
    let lock = crate::database_lock(state, &deployment.id).await;
    binding.ensure_available(state).await?;
    let source = source.to_owned();
    let mailbox = binding.mailbox_key.clone();
    let commit = move |db: &rusqlite::Transaction<'_>| {
        db.execute_batch(SCHEMA)?;
        ensure!(
            get_cursor(db, &source, &mailbox)? == expected,
            "The email intake checkpoint changed. The Kernel will read it again."
        );
        for id in versions {
            let present = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM __konae_intake_versions WHERE id=?1 AND source_id=?2)",
                params![id, source],
                |row| row.get::<_, bool>(0),
            )?;
            ensure!(
                present,
                "An accepted attachment is absent from the current app database."
            );
        }
        db.execute(
            "INSERT INTO __konae_intake_email_checkpoints(source_id,mailbox_key,uid_validity,uid)
             VALUES(?1,?2,?3,?4)
             ON CONFLICT(source_id,mailbox_key) DO UPDATE SET uid_validity=excluded.uid_validity,uid=excluded.uid",
            params![source, mailbox, next.epoch, next.uid],
        )?;
        Ok(())
    };
    if let Some(database) = state.app_recovery.database(&deployment.id) {
        database.write(commit).await
    } else {
        let path = crate::layout::database(&state.data_root, &deployment.id);
        tokio::task::spawn_blocking(move || {
            let (_operation, _lock) = (operation, lock);
            let mut connection = crate::app_recovery::open_read_write(&path)?;
            let transaction = connection.transaction()?;
            commit(&transaction)?;
            transaction.commit()?;
            Ok(())
        })
        .await?
    }
}

fn get_cursor(connection: &Connection, source: &str, mailbox: &str) -> Result<Option<Cursor>> {
    Ok(connection
        .query_row(
            "SELECT uid_validity,uid FROM __konae_intake_email_checkpoints WHERE source_id=?1 AND mailbox_key=?2",
            params![source, mailbox],
            |row| Ok(Cursor { epoch: row.get(0)?, uid: row.get(1)? }),
        )
        .optional()?)
}
