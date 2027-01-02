use anyhow::{Context, Result, ensure};
use konae_backup::database_log::Repository;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use std::{fs, path::Path};

use crate::{
    AppState, DatabaseBackup,
    app_recovery::{StorageConfig, Store},
    layout,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DurableBackup {
    pub app: String,
    pub record: DatabaseBackup,
    pub package: String,
}

fn decode((app, id, json, package): BackupFields) -> Result<DurableBackup> {
    ensure!(
        crate::runtime::valid_app_id(&app) && uuid::Uuid::parse_str(&id).is_ok(),
        "Invalid durable app backup identity."
    );
    let record: DatabaseBackup = serde_json::from_str(&json)?;
    ensure!(record.id == id && record.key == id, "Backup reference belongs to another backup.");
    Ok(DurableBackup { app, record, package })
}

type BackupFields = (String, String, String, String);

fn fields(row: &Row<'_>) -> rusqlite::Result<BackupFields> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

fn open_backups(path: &Path) -> Result<crate::app_recovery::ProtectedConnection> {
    Ok(crate::installation::database::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?)
}

fn read_backups<T: Default>(
    db: crate::app_recovery::ProtectedConnection,
    read: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    let result = if crate::table_exists(&db, "installation_app_import_backups")? { read(&db)? } else { T::default() };
    db.verified_read(result)
}

pub(crate) fn catalogue(root: &Path) -> Result<Vec<DurableBackup>> {
    read_catalogue(root, open_backups)
}

fn read_catalogue(
    root: &Path,
    open: impl FnOnce(&Path) -> Result<crate::app_recovery::ProtectedConnection>,
) -> Result<Vec<DurableBackup>> {
    let path = crate::installation::database::path(root);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let sql =
        "SELECT app_id, backup_id, record, package FROM installation_app_import_backups ORDER BY app_id, backup_id";
    let rows = read_backups(open(&path)?, |db| Ok(crate::query_rows(db, sql, [], fields)?))?;
    rows.into_iter().map(decode).collect()
}

pub(crate) fn reference(root: &Path, app: &str, id: &str) -> Result<Option<DurableBackup>> {
    let sql = "SELECT app_id, backup_id, record, package FROM installation_app_import_backups WHERE app_id=?1 AND backup_id=?2";
    read_backups(open_backups(&crate::installation::database::path(root))?, |db| {
        Ok(db.query_row(sql, params![app, id], fields).optional()?)
    })?
    .map(decode)
    .transpose()
}

pub(crate) async fn prepare_for_copy(
    state: &AppState,
    staging: &Path,
    mut reserve: impl FnMut(u64) -> Result<()>,
) -> Result<Vec<DurableBackup>> {
    let entries = catalogue(&state.data_root)?
        .into_iter()
        .filter(|entry| state.app_recovery.protects(&entry.app))
        .collect::<Vec<_>>();
    if entries.is_empty() {
        return Ok(entries);
    }
    let config = StorageConfig::from_env()?.context("Backup references require installation storage.")?;
    materialize(&config.repository(Store::Installation)?, &entries, staging, &mut reserve).await?;
    Ok(entries)
}

/// Writes the files of each backup where a copy keeps them.
pub(crate) async fn materialize(
    repository: &Repository,
    entries: &[DurableBackup],
    staging: &Path,
    mut reserve: impl FnMut(u64) -> Result<()>,
) -> Result<()> {
    for entry in entries {
        reserve(entry.record.size_bytes)?;
        reserve(serde_json::to_vec(&entry.record)?.len() as u64)?;
        let directory = layout::backups(staging, &entry.app);
        fs::create_dir_all(&directory)?;
        let target = directory.join(&entry.record.id);
        ensure!(!target.exists(), "Duplicate staged internal backup.");
        repository
            .materialize_prepared_with_limit(&serde_json::from_str(&entry.package)?, &target, entry.record.size_bytes)
            .await
            .with_context(|| format!("Cannot prepare backup {} of app {} for the copy.", entry.record.id, entry.app))?;
        fs::write(directory.join(format!("{}.json", entry.record.id)), serde_json::to_vec(&entry.record)?)?;
        crate::copies::history::add_empty_copy_marker(&directory, &entry.record.id)?;
        crate::copies::history::checked_record(&directory, &entry.record.id)?;
    }
    Ok(())
}

pub(crate) fn references_match(state: &AppState, expected: &[DurableBackup]) -> Result<bool> {
    let current = read_catalogue(&state.data_root, crate::app_recovery::open_read_for_copy)?
        .into_iter()
        .filter(|entry| state.app_recovery.protects(&entry.app))
        .collect::<Vec<_>>();
    Ok(current == expected)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_backup_catalogue_is_empty() -> Result<()> {
        let root = std::env::temp_dir().join(format!("backup-catalogue-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let _cleanup = crate::temporary::TemporaryDirectory(root.clone());
        assert!(catalogue(&root)?.is_empty());
        rusqlite::Connection::open(crate::installation::database::path(&root))?;
        assert!(catalogue(&root)?.is_empty());
        rusqlite::Connection::open(crate::installation::database::path(&root))?
            .execute_batch("CREATE TABLE installation_app_import_backups (wrong TEXT);")?;
        assert!(catalogue(&root).is_err());
        Ok(())
    }

    #[test]
    fn changed_backup_references_invalidate_a_prepared_copy() -> Result<()> {
        let root = std::env::temp_dir().join(format!("backup-references-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root)?;
        let _cleanup = crate::temporary::TemporaryDirectory(root.clone());
        let app = "app_copy_fixture";
        let id = "00000000-0000-4000-8000-000000000001";
        let record = DatabaseBackup {
            id: id.into(),
            label: "fixture".into(),
            created_at: 1,
            size_bytes: 0,
            key: id.into(),
            holds: vec!["data".into()],
        };
        let db_path = crate::installation::database::path(&root);
        let db = rusqlite::Connection::open(db_path)?;
        db.execute_batch("CREATE TABLE installation_app_import_backups (app_id TEXT, backup_id TEXT, package TEXT, record TEXT, PRIMARY KEY(app_id, backup_id));")?;
        db.execute(
            "INSERT INTO installation_app_import_backups VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![app, id, "{}", serde_json::to_string(&record)?],
        )?;

        let state = AppState::for_test(&root);
        state.app_recovery.mark_unavailable(app);
        let captured = catalogue(&root)?;
        assert!(references_match(&state, &captured)?);

        db.execute(
            "DELETE FROM installation_app_import_backups WHERE app_id=?1 AND backup_id=?2",
            rusqlite::params![app, id],
        )?;
        assert!(!references_match(&state, &captured)?);
        Ok(())
    }
}
