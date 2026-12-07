use anyhow::{Context, Result, ensure};
use rusqlite::{OpenFlags, OptionalExtension, params};
use std::{fs, path::Path};

use crate::{AppState, DatabaseBackup, app_recovery::StorageConfig, layout};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DurableBackup {
    pub app: String,
    pub record: DatabaseBackup,
    pub package: String,
}

fn decode(app: String, id: String, json: String, package: String) -> Result<DurableBackup> {
    ensure!(
        crate::runtime::valid_app_id(&app) && uuid::Uuid::parse_str(&id).is_ok(),
        "Invalid durable app backup identity."
    );
    let record: DatabaseBackup = serde_json::from_str(&json)?;
    ensure!(
        record.id == id && record.key == id,
        "Backup reference belongs to another backup."
    );
    Ok(DurableBackup {
        app,
        record,
        package,
    })
}

pub(crate) fn catalogue(root: &Path) -> Result<Vec<DurableBackup>> {
    read_catalogue(root, |path| {
        Ok(crate::installation::database::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?)
    })
}

fn read_catalogue(
    root: &Path,
    open: impl FnOnce(&Path) -> Result<crate::app_recovery::ProtectedConnection>,
) -> Result<Vec<DurableBackup>> {
    let path = crate::installation::database::path(root);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let db = open(&path)?;
    if !crate::table_exists(&db, "installation_app_import_backups")? {
        db.verify_read()?;
        return Ok(Vec::new());
    }
    let rows = db
        .prepare("SELECT app_id, backup_id, record, package FROM installation_app_import_backups ORDER BY app_id, backup_id")?
        .query_map([], |row| Ok((
            row.get::<_, String>(0)?, row.get::<_, String>(1)?,
            row.get::<_, String>(2)?, row.get::<_, String>(3)?,
        )))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    db.verify_read()?;
    rows.into_iter()
        .map(|row| decode(row.0, row.1, row.2, row.3))
        .collect()
}

pub(crate) fn reference(root: &Path, app: &str, id: &str) -> Result<Option<DurableBackup>> {
    let db = crate::installation::database::open_with_flags(
        crate::installation::database::path(root),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    if !crate::table_exists(&db, "installation_app_import_backups")? {
        db.verify_read()?;
        return Ok(None);
    }
    let row = db
        .query_row(
            "SELECT app_id, backup_id, record, package FROM installation_app_import_backups WHERE app_id=?1 AND backup_id=?2",
            params![app, id],
            |row| Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            )),
        )
        .optional()?;
    db.verify_read()?;
    row.map(|row| decode(row.0, row.1, row.2, row.3))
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
    let config =
        StorageConfig::from_env()?.context("Backup references require installation storage.")?;
    let repository = config.repository("installation")?;
    for entry in &entries {
        reserve(entry.record.size_bytes)?;
        reserve(serde_json::to_vec(&entry.record)?.len() as u64)?;
        let directory = layout::backups(staging, &entry.app);
        fs::create_dir_all(&directory)?;
        let target = directory.join(&entry.record.id);
        ensure!(!target.exists(), "Duplicate staged internal backup.");
        repository
            .materialize_prepared_with_limit(
                &serde_json::from_str(&entry.package)?,
                &target,
                entry.record.size_bytes,
            )
            .await
            .with_context(|| {
                format!(
                    "Cannot prepare backup {} of app {} for the copy.",
                    entry.record.id, entry.app
                )
            })?;
        fs::write(
            directory.join(format!("{}.json", entry.record.id)),
            serde_json::to_vec(&entry.record)?,
        )?;
        crate::copies::history::add_empty_copy_marker(&directory, &entry.record.id)?;
        crate::copies::history::checked_record(&directory, &entry.record.id)?;
    }
    Ok(entries)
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
        let _cleanup = super::super::Cleanup(root.clone());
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
        let _cleanup = super::super::Cleanup(root.clone());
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
