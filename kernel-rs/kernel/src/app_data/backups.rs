use std::path::PathBuf;

use anyhow::{Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{AppLock, AppState, Deployment, copies, database_path, import, layout, now_ms, replace_database_file};

use super::locks::{lock_admin_database, lock_release_switch};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseBackup {
    pub id: String,
    pub label: String,
    pub created_at: u64,
    pub size_bytes: u64,
    pub key: String,
    #[serde(default)]
    pub holds: Vec<String>,
}

impl DatabaseBackup {
    pub fn view(&self) -> Value {
        json!({"id": self.id, "label": self.label, "createdAt": self.created_at, "sizeBytes": self.size_bytes, "holds": self.holds})
    }
}

pub fn backup_dir(state: &AppState, id: &str) -> PathBuf {
    layout::backups(&state.data_root, id)
}

pub async fn list_backups(state: &AppState, id: &str) -> Result<Vec<Value>> {
    let dir = backup_dir(state, id);
    let mut entries = match tokio::fs::read_dir(&dir).await {
        Ok(v) => v,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut backups = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        if entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let backup: DatabaseBackup = serde_json::from_slice(&tokio::fs::read(entry.path()).await?)?;
        backups.push(backup.view());
    }
    backups.sort_by(|a, b| b["createdAt"].as_u64().cmp(&a["createdAt"].as_u64()));
    Ok(backups)
}

pub async fn create_backup(state: &AppState, id: &str, label: &str) -> Result<Value> {
    let app = deployment(state, id).await;
    let project = app.as_ref().map_or(id, |app| app.project_id.as_str());
    let _locks = lock_admin_database(state, id, project).await;
    create_backup_held(state, id, label).await
}

pub(super) async fn create_backup_held(state: &AppState, id: &str, label: &str) -> Result<Value> {
    if state.app_recovery.protects(id) {
        let deployment = deployment(state, id).await.context("Deployment not found.")?;
        return import::backup_data_held(state, &deployment, label).await;
    }
    let db_path = database_path(state, id);
    let dir = backup_dir(state, id);
    tokio::fs::create_dir_all(&dir).await?;
    let backup_id = Uuid::new_v4().to_string();
    let snapshot_path = dir.join(format!("{backup_id}.sqlite"));
    copies::vacuum_into(&db_path, &snapshot_path)?;
    let size = tokio::fs::metadata(&snapshot_path).await?.len();
    let backup = DatabaseBackup {
        id: backup_id.clone(),
        label: label.chars().take(120).collect(),
        created_at: now_ms(),
        size_bytes: size,
        key: format!("{backup_id}.sqlite"),
        holds: Vec::new(),
    };
    tokio::fs::write(
        dir.join(format!("{backup_id}.json")),
        serde_json::to_vec(&backup)?,
    )
    .await?;
    Ok(backup.view())
}

async fn deployment(state: &AppState, id: &str) -> Option<Deployment> {
    state.deployments.read().await.values().find(|app| app.id == id).cloned()
}

async fn recovered_record(state: &AppState, id: &str, backup_id: &str) -> Result<DatabaseBackup> {
    if state.app_recovery.protects(id) {
        let record = import::backup_reference(&state.data_root, id, backup_id)?
            .context("This backup has no confirmed S3 reference.")?
            .record;
        anyhow::ensure!(record.id == backup_id, "Backup reference belongs to another backup.");
        import::materialize_backup(state, id, &record).await?;
    }
    copies::history::checked_record(&backup_dir(state, id), backup_id)
}

pub async fn restore_backup(state: &AppState, id: &str, backup_id: &str) -> Result<Value> {
    BackupRestore::prepare(state, id, backup_id).await?.restore().await
}

pub(super) struct BackupRestore<'a> {
    state: &'a AppState,
    id: &'a str,
    record: DatabaseBackup,
    publication: Option<import::PreparedSourceRestore>,
}

impl<'a> BackupRestore<'a> {
    pub(super) async fn prepare(state: &'a AppState, id: &'a str, backup_id: &str) -> Result<Self> {
        if backup_id.is_empty() || backup_id.contains('/') || backup_id.contains("..") {
            anyhow::bail!("Invalid backup ID.");
        }
        let record = recovered_record(state, id, backup_id).await?;
        let publication = import::prepare_source_restore(state, id, &record, import::RestorePurpose::Requested).await?;
        Ok(Self { state, id, record, publication })
    }

    pub(super) async fn restore(self) -> Result<Value> {
        let Self { state, id, record, publication } = self;
        let backup_id = &record.id;
        let observed = deployment(state, id).await;
        let project = observed.as_ref().map_or(id, |app| app.project_id.as_str());
        let _project = AppLock::Project.acquire(state, project, true).await;
        let _publication = AppLock::Publication.acquire(state, id, true).await;
        let _switch = lock_release_switch(state, id).await;
        let active = deployment(state, id).await;
        let current = copies::history::checked_record(&backup_dir(state, id), backup_id)?;
        anyhow::ensure!(record == current, "Backup {backup_id} changed while preparing restore.");
        if !record.holds.is_empty() {
            let deployment = deployment(state, id).await.context("Deployment not found.")?;
            return import::restore_held(state, &deployment, &record, publication).await;
        }
        anyhow::ensure!(!state.app_recovery.protects(id), "This local backup has no confirmed S3 reference. Import its data through the app data import operation.");
        let backup_path = backup_dir(state, id).join(format!("{backup_id}.sqlite"));
        let bytes = tokio::fs::read(&backup_path).await?;
        create_backup_held(state, id, "Before restore").await?;
        let temp_path = database_path(state, id).with_extension("restore.sqlite");
        tokio::fs::write(&temp_path, &bytes).await?;
        let check = Connection::open(&temp_path)?;
        let integrity: String = check.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        drop(check);
        if integrity != "ok" {
            let _ = tokio::fs::remove_file(&temp_path).await;
            anyhow::bail!("The backup failed SQLite's integrity check.");
        }
        if let Some(app) = &active {
            if let Err(failure) = super::search::restore_projection(&temp_path, app) {
                let _ = tokio::fs::remove_file(&temp_path).await;
                return Err(failure.context("Could not rebuild search indexes for the backup."));
            }
        }
        let _generation = state.copies.generations.read().await;
        replace_database_file(&temp_path, &database_path(state, id))?;
        Ok(json!({"id":backup_id,"sizeBytes":bytes.len()}))
    }
}
