use std::path::PathBuf;

use anyhow::{Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    AppLock, AppState, copies, database_path, deployment_by_id, import, layout, now_ms, replace_database_file,
};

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
        match serde_json::from_slice::<DatabaseBackup>(&tokio::fs::read(entry.path()).await?) {
            Ok(backup) => backups.push(backup.view()),
            Err(error) => eprintln!("Backup record {} is damaged: {error}", entry.path().display()),
        }
    }
    backups.sort_by(|a, b| b["createdAt"].as_u64().cmp(&a["createdAt"].as_u64()));
    Ok(backups)
}

pub async fn create_backup(state: &AppState, id: &str, label: &str) -> Result<Value> {
    let app = deployment_by_id(state, id).await;
    let project = app.as_ref().map_or(id, |app| app.project_id.as_str());
    let _locks = lock_admin_database(state, id, project).await;
    create_backup_held(state, id, label).await
}

pub(super) async fn create_backup_held(state: &AppState, id: &str, label: &str) -> Result<Value> {
    if state.app_recovery.protects(id) {
        let deployment = deployment_by_id(state, id).await.context("Deployment not found.")?;
        return import::backup_data_held(state, &deployment, label).await;
    }
    let db_path = database_path(state, id);
    let dir = backup_dir(state, id);
    tokio::fs::create_dir_all(&dir).await?;
    let backup_id = Uuid::new_v4().to_string();
    let snapshot_path = dir.join(format!("{backup_id}.sqlite"));
    let snapshot = snapshot_path.clone();
    tokio::task::spawn_blocking(move || copies::vacuum_into(&db_path, &snapshot)).await??;
    let size = tokio::fs::metadata(&snapshot_path).await?.len();
    let backup = DatabaseBackup {
        id: backup_id.clone(),
        label: label.chars().take(120).collect(),
        created_at: now_ms(),
        size_bytes: size,
        key: format!("{backup_id}.sqlite"),
        holds: Vec::new(),
    };
    if let Err(error) = crate::write_atomic(&dir.join(format!("{backup_id}.json")), &serde_json::to_vec(&backup)?).await
    {
        let _ = konae_backup::sqlite_files::remove_database(&snapshot_path);
        return Err(error.into());
    }
    Ok(backup.view())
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
    BackupRestore::prepare(state, id, backup_id).await?.restore(|| Ok(())).await
}

pub(super) struct BackupRestore<'a> {
    state: &'a AppState,
    id: &'a str,
    record: DatabaseBackup,
    publication: Option<import::PreparedSourceRestore>,
}

struct RestoreImage(PathBuf);

impl Drop for RestoreImage {
    fn drop(&mut self) {
        let _ = konae_backup::sqlite_files::remove_database(&self.0);
    }
}

impl RestoreImage {
    async fn stage(source: PathBuf, path: PathBuf, expected: u64) -> Result<Self> {
        use std::io::Read;

        konae_backup::sqlite_files::remove_database(&path)?;
        let mut output = crate::private_file_options().write(true).create_new(true).open(&path)?;
        let image = Self(path);
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut options = std::fs::OpenOptions::new();
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
            let input = options.read(true).open(source)?;
            let metadata = input.metadata()?;
            anyhow::ensure!(metadata.is_file() && metadata.len() == expected, "The backup changed before restore.");
            let mut reader = std::io::BufReader::with_capacity(256 * 1024, input.take(expected.saturating_add(1)));
            let bytes = std::io::copy(&mut reader, &mut output)?;
            anyhow::ensure!(bytes == expected, "The backup changed during restore.");
            Ok(())
        })
        .await??;
        Ok(image)
    }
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

    pub(super) async fn restore(self, before_sources_change: impl FnOnce() -> Result<()>) -> Result<Value> {
        let Self { state, id, record, publication } = self;
        let backup_id = &record.id;
        let observed = deployment_by_id(state, id).await;
        let project = observed.as_ref().map_or(id, |app| app.project_id.as_str());
        let _publication = AppLock::lock_project_publication(state, project, id, true).await;
        let _switch = lock_release_switch(state, id).await;
        let active = deployment_by_id(state, id).await;
        let current = copies::history::checked_record(&backup_dir(state, id), backup_id)?;
        anyhow::ensure!(record == current, "Backup {backup_id} changed while preparing restore.");
        if !record.holds.is_empty() {
            let deployment = deployment_by_id(state, id).await.context("Deployment not found.")?;
            if record.holds.iter().any(|part| part == "sources") {
                before_sources_change()?;
            }
            return import::restore_held(state, &deployment, &record, publication).await;
        }
        anyhow::ensure!(
            !state.app_recovery.protects(id),
            "This local backup has no confirmed S3 reference. Import its data through the app data import operation."
        );
        let backup_path = backup_dir(state, id).join(format!("{backup_id}.sqlite"));
        let live = database_path(state, id);
        let image = RestoreImage::stage(backup_path, live.with_extension("restore.sqlite"), record.size_bytes).await?;
        let checked = image.0.clone();
        let files = layout::files(&state.data_root, id);
        tokio::task::spawn_blocking(move || {
            let check = Connection::open_with_flags(&checked, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            let integrity = konae_backup::sqlite_files::integrity_check(&check)?;
            anyhow::ensure!(integrity == "ok", "The backup failed SQLite's integrity check.");
            drop(check);
            crate::file_intake::retained::check_kept_files(&checked, &files)
        })
        .await??;
        if let Some(app) = &active {
            super::search::restore_projection(&image.0, app)
                .context("Could not rebuild search indexes for the backup.")?;
        }
        create_backup_held(state, id, "Before restore").await?;
        let _generation = state.copies.generations.read().await;
        replace_database_file(&image.0, &live)?;
        Ok(json!({"id":backup_id,"sizeBytes":record.size_bytes}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TempRoot, login_test_state};
    use std::{fs, path::Path, time::Instant};

    async fn local_backup(root: &Path, rows: i64) -> Result<(AppState, String, DatabaseBackup)> {
        let (state, _) = login_test_state(root, "private").await;
        let id = state.deployments.read().await.values().next().unwrap().id.clone();
        let path = database_path(&state, &id);
        crate::initialize_database(&path)?;
        {
            let db = Connection::open(&path)?;
            db.execute_batch("CREATE TABLE payload(body BLOB NOT NULL)")?;
            db.execute(
                "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n < ?1)
                 INSERT INTO payload SELECT zeroblob(16384) FROM seq",
                [rows],
            )?;
        }
        let backup = create_backup(&state, &id, "Original").await?;
        let record = copies::history::checked_record(&backup_dir(&state, &id), backup["id"].as_str().unwrap())?;
        Connection::open(path)?.execute_batch("DELETE FROM payload; INSERT INTO payload VALUES(x'01')")?;
        Ok((state, id, record))
    }

    fn payload_bytes(path: &Path) -> Result<u64> {
        Ok(Connection::open(path)?.query_row("SELECT sum(length(body)) FROM payload", [], |row| row.get(0))?)
    }

    #[tokio::test]
    async fn a_damaged_backup_record_does_not_hide_the_others() -> Result<()> {
        let root = TempRoot::new("konae-damaged-record");
        let (state, id, record) = local_backup(&root, 1).await?;
        fs::write(backup_dir(&state, &id).join("damaged.json"), b"{\"id\":")?;
        let listed = list_backups(&state, &id).await?;
        assert_eq!(listed.iter().map(|backup| backup["id"].as_str()).collect::<Vec<_>>(), [Some(record.id.as_str())]);
        Ok(())
    }

    #[tokio::test]
    async fn restoring_old_sqlite_cannot_forget_retained_deliveries() -> Result<()> {
        let root = TempRoot::new("konae-retained-restore");
        let (state, id, record) = local_backup(&root, 1).await?;
        let files = layout::files(&root, &id);
        fs::create_dir_all(&files)?;
        let live = database_path(&state, &id);
        let db = Connection::open(&live)?;
        db.execute_batch(include_str!("../file_intake/schema.sql"))?;
        let mut index = Vec::new();
        for digest in ["a", "b"] {
            let version = Uuid::new_v4().to_string();
            db.execute(
                "INSERT INTO __konae_intake_versions VALUES(?1,'files:nas',1,'input.csv','hash',4,0)",
                [&version],
            )?;
            index.push(json!({"id":version, "retained":true, "intakePlan":digest.repeat(64)}));
        }
        drop(db);
        fs::write(files.join("index.json"), serde_json::to_vec(&index)?)?;
        let error = restore_backup(&state, &id, &record.id).await.unwrap_err();
        assert!(error.to_string().contains("retained deliveries"), "{error:#}");
        assert_eq!(payload_bytes(&live)?, 1);
        assert!(!live.with_extension("restore.sqlite").exists());
        Ok(())
    }

    #[tokio::test]
    async fn local_restore_preserves_the_original_and_reports_its_size() -> Result<()> {
        let root = TempRoot::new("konae-restore-size");
        let (state, id, record) = local_backup(&root, 8).await?;
        let source = backup_dir(&state, &id).join(&record.key);
        let before = copies::checksum_file(&source)?;
        let live = database_path(&state, &id);
        let scratch = live.with_extension("restore.sqlite");
        fs::hard_link(&live, &scratch)?;
        let result = restore_backup(&state, &id, &record.id).await?;
        assert_eq!(result, json!({"id":record.id, "sizeBytes":before.0}));
        assert_eq!(payload_bytes(&live)?, 8 * 16384);
        assert_eq!(copies::checksum_file(&source)?, before);
        assert!(!scratch.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&live)?.permissions().mode() & 0o077, 0);
        }
        Ok(())
    }

    #[tokio::test]
    async fn local_restore_cleans_up_a_damaged_image_and_keeps_live_rows() -> Result<()> {
        use std::io::Write;
        let root = TempRoot::new("konae-restore-corrupt");
        let (state, id, record) = local_backup(&root, 8).await?;
        let source = backup_dir(&state, &id).join(&record.key);
        fs::OpenOptions::new().write(true).open(source)?.write_all(b"damaged")?;
        assert!(restore_backup(&state, &id, &record.id).await.is_err());
        let live = database_path(&state, &id);
        assert_eq!(payload_bytes(&live)?, 1);
        assert!(konae_backup::sqlite_files::paths(&live.with_extension("restore.sqlite")).all(|p| !p.exists()));
        Ok(())
    }

    #[tokio::test]
    #[ignore = "measures a local restore with 32 MiB of row data"]
    async fn bench_round2_restore() -> Result<()> {
        let root = TempRoot::new("konae-bench-restore");
        let (state, id, record) = local_backup(&root, 2048).await?;
        let start = Instant::now();
        let result = restore_backup(&state, &id, &record.id).await?;
        let elapsed = start.elapsed();
        assert_eq!(result["sizeBytes"], record.size_bytes);
        assert_eq!(payload_bytes(&database_path(&state, &id))?, 32 * 1024 * 1024);
        println!("bench_round2_restore bytes={} elapsed_us={}", record.size_bytes, elapsed.as_micros());
        Ok(())
    }
}
