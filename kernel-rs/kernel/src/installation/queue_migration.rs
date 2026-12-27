use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde::Serialize;

use crate::exact_table_exists as table_exists;
use crate::Deployment;

const BACKUP_ROOT: &str = ".konae-queue-migration";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preflight {
    pub calls_rows: usize,
    pub mail_rows: usize,
    pub affected_apps: Vec<String>,
    pub consumers_paused: bool,
    pub blockers: Vec<String>,
    pub backup: Option<String>,
    pub mail_key_fingerprint: Option<String>,
    pub notes: Vec<String>,
}

pub(crate) fn deployments(data_root: &Path, public_origin: &str) -> Result<Vec<Deployment>> {
    let apps = crate::layout::apps(data_root);
    if !apps.is_dir() {
        return Ok(Vec::new());
    }
    let mut deployments = Vec::new();
    for entry in std::fs::read_dir(apps)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        let path = crate::layout::record(data_root, &id);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("Could not read {}", path.display()));
            }
        };
        let installed: crate::Installed = serde_json::from_slice(&bytes)
            .with_context(|| format!("{} is not a Deployment record.", path.display()))?;
        let settings = crate::Settings::read(data_root, &id)?;
        ensure!(settings.id == id, "App folder {id} declares a different app ID.");
        deployments.push(settings.deployment(installed, public_origin));
    }
    deployments.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(deployments)
}

pub fn preflight(data_root: &Path, deployments: &[Deployment]) -> Result<Preflight> {
    let calls_path = data_root.join(crate::calls::CALLS_DATABASE);
    let mut calls_rows = 0;
    let mut affected_apps = Vec::new();
    let mut consumers_paused = true;
    let mut blockers = Vec::new();
    let mut notes = Vec::new();
    if calls_path.is_file() {
        let db = Connection::open_with_flags(&calls_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        if table_exists(&db, "calls")? {
            calls_rows = db.query_row("SELECT count(*) FROM calls", [], |row| {
                row.get::<_, usize>(0) })?;
            affected_apps = crate::query_rows(&db,
                "SELECT DISTINCT deployment FROM calls ORDER BY deployment", [], |row| row.get::<_, String>(0))?;
            for app in &affected_apps {
                let Some(deployment) = deployments.iter().find(|deployment| &deployment.id == app)
                else {
                    blockers.push(format!("Legacy Calls references app {app}, which this Kernel does not serve. Keep the source row and restore that app's previous release before retrying."));
                    consumers_paused = false;
                    continue;
                };
                consumers_paused &= crate::maintenance::pause(data_root, app).is_some();
                if let Err(error) = crate::calls::check_pending_calls(&db, deployment) {
                    blockers.push(format!("App {app}: {error:#}"));
                }
            }
        }
    }

    let consolidated = data_root.join(crate::mail::MAIL_DATABASE);
    let mail_path = if consolidated.exists() { consolidated } else { data_root.join("mail.sqlite") };
    let mut mail_rows = 0;
    let mut key_fingerprint = None;
    if mail_path.is_file() {
        let db = Connection::open_with_flags(&mail_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let (user_tables, has_jobs): (usize, bool) = db.query_row(
            "SELECT count(*), count(*) FILTER (WHERE name='jobs')
             FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        ensure!(
            user_tables == 0 || has_jobs,
            "mail.sqlite has tables but no supported jobs queue. Preserve it and use the Kernel release that owns its format."
        );
        if has_jobs {
            let existing = crate::table_column_names(&db, "jobs")?;
            let columns = [
                "id",
                "purpose",
                "recipient",
                "scope",
                "token_hash",
                "link_nonce",
                "link_sealed",
                "state",
                "attempts",
                "next_attempt_at",
                "created_at",
                "updated_at",
            ];
            for column in columns {
                ensure!(
                    existing.contains(column),
                    "mail.sqlite uses an unsupported jobs format (missing {column}). Preserve the backup and run the matching previous Kernel to drain or upgrade this queue."
                );
            }
            mail_rows = db.query_row("SELECT count(*) FROM jobs", [], |row| {
                row.get::<_, usize>(0) })?;
            if db.query_row(
                "SELECT EXISTS(SELECT 1 FROM jobs WHERE link_sealed IS NOT NULL)",
                [],
                |row| row.get::<_, bool>(0),
            )? {
                let secret = migration_secret(data_root)?;
                crate::mail::validate_migration_key(&db, &secret)?;
                key_fingerprint = Some(crate::digest(secret.as_bytes())[..12].to_owned());
            } else {
                notes.push("mail.sqlite has no sealed links; no mail key was needed".to_owned());
            }
        }
    }
    Ok(Preflight {
        calls_rows,
        mail_rows,
        affected_apps,
        consumers_paused,
        blockers,
        backup: None,
        mail_key_fingerprint: key_fingerprint,
        notes,
    })
}

pub fn migrate(data_root: &Path, deployments: &[Deployment]) -> Result<Preflight> {
    let mut report = preflight(data_root, deployments)?;
    ensure!(report.blockers.is_empty(), "Queue preflight found blockers: {}", report.blockers.join("; "));
    ensure!(
        report.consumers_paused,
        "Stop queue consumers and put every affected app into maintenance, then rerun preflight and migration.");
    let backup = create_backup(data_root)?;
    report.backup = Some(backup.display().to_string());
    let mut converted = 0usize;
    for app in &report.affected_apps {
        let deployment = deployments
.iter().find(|deployment| &deployment.id == app).context("Preflight app disappeared")?;
        converted += crate::calls::migrate_legacy_calls_explicit(data_root, deployment)
            .with_context(|| format!("Queue migration stopped. The backup remains at {}. Correct the reported source issue, then rerun preflight and migration.", backup.display()))?;
    }
    ensure!(
        converted == report.calls_rows,
        "Converted {converted} of {} legacy Calls rows. The backup remains at {}. Re-run preflight before any retry.",
        report.calls_rows,
        backup.display());
    report.notes.push(format!(
        "Converted {converted} Calls rows. mail.sqlite was validated and retained in place."));
    Ok(report)
}

pub fn rollback(data_root: &Path, backup: &Path) -> Result<()> {
    let backup = if backup.is_absolute() {
        backup.to_path_buf() } else { data_root.join(backup) };
    ensure!(
        backup.starts_with(data_root.join(BACKUP_ROOT)),
        "Rollback backup must be inside {}.",
        data_root.join(BACKUP_ROOT).display());
    let manifest: Vec<(String, Option<String>)> =
        serde_json::from_slice(&std::fs::read(backup.join("manifest.json"))?)?;
    for (relative, expected) in &manifest {
        ensure!(
            !relative.is_empty()
                && Path::new(relative)
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
            "Backup entry {relative} is not a relative data path.");
        if let Some(expected) = expected {
            ensure!(
                checksum(&backup.join(relative))? == *expected,
                "Backup file {relative} failed its SHA-256 check; rollback stopped.");
        }
    }
    for (relative, expected) in manifest {
        let target = data_root.join(&relative);
        match expected {
            Some(_) => {
                let source = backup.join(&relative);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(source, target)?;
            }
            None => match std::fs::remove_file(target) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into());
                }
                _ => {}
            },
        }
    }
    Ok(())
}

fn create_backup(data_root: &Path) -> Result<PathBuf> {
    let parent = data_root.join(BACKUP_ROOT);
    std::fs::create_dir_all(&parent)?;
    let backup = parent.join(format!("backup-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir(&backup)?;
    let mut files = Vec::new();
    for name in ["mail.sqlite", "calls.sqlite"] {
        for suffix in ["", "-wal", "-shm"] {
            let relative = format!("{name}{suffix}");
            record_backup_file(data_root, &backup, &relative, &mut files)?;
        }
    }
    let apps = crate::layout::apps(data_root);
    if apps.is_dir() {
        for entry in std::fs::read_dir(apps)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            for name in [
                "data/database.sqlite",
                "data/database.sqlite-wal",
                "data/database.sqlite-shm",
            ] {
                let relative = format!("apps/{}/{}", entry.file_name().to_string_lossy(), name);
                record_backup_file(data_root, &backup, &relative, &mut files)?;
            }
        }
    }
    std::fs::write(backup.join("manifest.json"), serde_json::to_vec_pretty(&files)?)?;
    Ok(backup)
}

fn record_backup_file(
    root: &Path,
    backup: &Path,
    relative: &str,
    manifest: &mut Vec<(String, Option<String>)>,
) -> Result<()> {
    let source = root.join(relative);
    if !source.is_file() {
        manifest.push((relative.to_owned(), None));
        return Ok(());
    }
    let target = backup.join(relative);
    std::fs::create_dir_all(target.parent().context("Backup path has no parent")?)?;
    std::fs::copy(&source, &target)?;
    manifest.push((relative.to_owned(), Some(checksum(&target)?)));
    Ok(())
}

fn checksum(path: &Path) -> Result<String> {
    crate::copies::checksum_file(path).map(|(_, sha256)| sha256)
}

fn migration_secret(data_root: &Path) -> Result<String> {
    for name in ["KONAE_MAIL_SECRET", "KONAE_SETUP_KEY"] {
        if let Ok(value) = std::env::var(name)
            && !value.is_empty() { return Ok(value);
        }
    }
    std::fs::read_to_string(data_root.join(crate::operator::MAIL_KEY_FILE))
        .with_context(|| "mail.sqlite contains encrypted links, but no KONAE_MAIL_SECRET, KONAE_SETUP_KEY or installation mail-key is readable")
}
#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_queue(count: usize) -> Result<(PathBuf, Vec<Deployment>)> {
        let root = std::env::temp_dir().join(format!("konae-preflight-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let db = Connection::open(root.join(crate::calls::CALLS_DATABASE))?;
        db.execute_batch(&format!(
            include_str!("../integrations/calls.sql"),
            table = "calls",
            release_columns = ""
        ))?;
        let mut apps = Vec::new();
        let tx = db.unchecked_transaction()?;
        for i in 0..count {
            let mut app = crate::accounts::tests::deployment("legacy.localhost");
            app.id = format!("app-{i:04}");
            app.actions = serde_json::json!({"version": 1, "actions": {
                "hook.send": {"kind":"call","access":"anonymous","method":"POST",
                              "url":"https://hooks.invalid/legacy","bindings":[]}
            }}).to_string();
            tx.execute(
                "INSERT INTO calls(id,deployment,action,input,state,next_attempt_at,created_at,updated_at)
                 VALUES (?1,?2,'hook.send','{}','pending',0,1,1)",
                [format!("call-{i}"), app.id.clone()],
            )?;
            apps.push(app);
        }
        tx.commit()?;
        Ok((root, apps))
    }

    #[test]
    fn preflight_preserves_blockers_and_does_not_consume_calls() -> Result<()> {
        let (root, mut apps) = legacy_queue(4)?;
        apps[1].actions = "{}".into();
        apps.remove(2);
        let report = preflight(&root, &apps)?;
        assert_eq!(report.calls_rows, 4);
        assert_eq!(report.affected_apps, ["app-0000", "app-0001", "app-0002", "app-0003"]);
        assert!(!report.consumers_paused);
        assert_eq!(report.blockers.len(), 2);
        assert!(report.blockers[0].contains("App app-0001: Cannot convert pending legacy Call call-1"));
        assert!(report.blockers[1].contains("Legacy Calls references app app-0002"));
        let db = Connection::open(root.join(crate::calls::CALLS_DATABASE))?;
        let pending: usize = db.query_row("SELECT count(*) FROM calls WHERE state='pending'", [], |r| r.get(0))?;
        assert_eq!(pending, 4);
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    #[ignore = "measures legacy Calls preflight across deployments"]
    fn bench_round4_migration() -> Result<()> {
        for (case, count) in [("single", 1), ("many", 200)] {
            let (root, apps) = legacy_queue(count)?;
            let mut samples = Vec::new();
            for run in 0..36 {
                let start = std::time::Instant::now();
                let report = preflight(&root, &apps)?;
                let elapsed = start.elapsed().as_nanos();
                assert!(report.blockers.is_empty(), "{:?}", report.blockers);
                assert_eq!(report.calls_rows, count);
                assert_eq!(report.affected_apps.len(), count);
                assert!(!report.consumers_paused);
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("migration case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
            std::fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[test]
    fn corrupt_backup_is_rejected_before_any_database_is_replaced() {
        let root = std::env::temp_dir().join(format!("konae-queue-rollback-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("mail.sqlite"), b"mail before").unwrap();
        std::fs::write(root.join("calls.sqlite"), b"calls before").unwrap();
        let backup = create_backup(&root).unwrap();
        std::fs::write(root.join("mail.sqlite"), b"mail after").unwrap();
        std::fs::write(root.join("calls.sqlite"), b"calls after").unwrap();
        std::fs::write(backup.join("calls.sqlite"), b"corrupt").unwrap();

        assert!(rollback(&root, &backup).unwrap_err().to_string().contains("SHA-256"));
        assert_eq!(std::fs::read(root.join("mail.sqlite")).unwrap(), b"mail after");
        assert_eq!(std::fs::read(root.join("calls.sqlite")).unwrap(), b"calls after");
        std::fs::remove_dir_all(root).unwrap();
    }

    fn mail_root() -> Result<PathBuf> {
        let root = std::env::temp_dir().join(format!("konae-mail-preflight-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        Ok(root)
    }

    fn install_jobs(db: &Connection, count: usize) -> Result<()> {
        crate::mail::install(db)?;
        db.execute(
            "WITH RECURSIVE seq(i) AS (SELECT 1 WHERE ?1 > 0 UNION ALL SELECT i+1 FROM seq WHERE i < ?1)
             INSERT INTO jobs(id,purpose,recipient,scope,app_name,token_hash,link_expires_at,state,
                              next_attempt_at,created_at,updated_at)
             SELECT 'job-' || i,'notify','reader@example.invalid','deployment:app','App','hash',0,
                    'pending',i,i,i FROM seq",
            [count],
        )?;
        Ok(())
    }

    #[test]
    fn preflight_requires_the_exact_jobs_table_and_reports_the_first_missing_column() -> Result<()> {
        let root = mail_root()?;
        let db = Connection::open(root.join("mail.sqlite"))?;
        assert!(preflight(&root, &[])?.notes.is_empty());
        db.execute_batch("CREATE TABLE Jobs(id TEXT)")?;
        assert_eq!(
            preflight(&root, &[]).err().unwrap().to_string(),
            "mail.sqlite has tables but no supported jobs queue. Preserve it and use the Kernel release that owns its format."
        );
        db.execute_batch("DROP TABLE Jobs; CREATE TABLE jobs(id TEXT, Purpose TEXT)")?;
        assert_eq!(
            preflight(&root, &[]).err().unwrap().to_string(),
            "mail.sqlite uses an unsupported jobs format (missing purpose). Preserve the backup and run the matching previous Kernel to drain or upgrade this queue."
        );
        db.execute_batch("DROP TABLE jobs")?;
        install_jobs(&db, 0)?;
        db.execute_batch("ALTER TABLE jobs RENAME COLUMN updated_at TO modified")?;
        assert!(preflight(&root, &[]).err().unwrap().to_string().contains("missing updated_at"));
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn preflight_counts_mail_and_still_checks_sealed_links() -> Result<()> {
        let root = mail_root()?;
        let db = Connection::open(root.join(crate::mail::MAIL_DATABASE))?;
        install_jobs(&db, 2)?;
        let report = preflight(&root, &[])?;
        assert_eq!(report.mail_rows, 2);
        assert_eq!(report.notes, ["mail.sqlite has no sealed links; no mail key was needed"]);
        assert!(report.mail_key_fingerprint.is_none());

        std::fs::write(root.join(crate::operator::MAIL_KEY_FILE), "test-key-for-mail-preflight")?;
        db.execute("UPDATE jobs SET link_sealed=X'01' WHERE id='job-2'", [])?;
        let error = preflight(&root, &[]).err().unwrap();
        assert!(error.to_string().contains("job job-2 has incomplete encrypted link data"));
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    #[ignore = "measures mail queue preflight with no Calls database"]
    fn bench_round6_mailcheck() -> Result<()> {
        for (case, jobs) in [("no_tables", None), ("single", Some(1)), ("many", Some(10_000))] {
            let root = mail_root()?;
            let db = Connection::open(root.join(crate::mail::MAIL_DATABASE))?;
            if let Some(count) = jobs {
                install_jobs(&db, count)?;
            }
            drop(db);
            let mut samples = Vec::with_capacity(31);
            for run in 0..36 {
                let start = std::time::Instant::now();
                let report = preflight(&root, &[])?;
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(report.mail_rows, jobs.unwrap_or_default());
                assert_eq!(report.notes.is_empty(), jobs.is_none());
                assert!(report.blockers.is_empty());
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("mailcheck case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
            std::fs::remove_dir_all(root)?;
        }
        Ok(())
    }
}
