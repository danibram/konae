use super::Konae;
use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

pub fn installation() -> super::installation::Installation {
    use super::installation::{AccountDatabase, RevocationStore};

    let mut installation = super::installation::Installation::kernel();
    installation.databases[0].sign_out = &[
        "transfers",
        "app_oauth_codes",
        "app_oauth_tokens",
        "app_sessions",
        "creator_sessions",
        "account_challenges",
        "entry_links",
        "credentials",
        "oauth_codes",
        "plans",
        "source_read_requests",
        "package_imports",
        "conversation_live_authority",
        "conversation_execution_leases",
        "conversation_stop_requests",
    ];
    installation.accounts.push(AccountDatabase {
        scope: super::owners::CREATOR_SCOPE,
        kind: "creator",
        file: "konae.sqlite",
        revocation: RevocationStore::PASSWORD,
    });
    installation.accounts.push(AccountDatabase {
        scope: super::owners::CREATOR_SCOPE,
        kind: "clerk-owner",
        file: "konae.sqlite",
        revocation: super::owners::clerk::REVOCATION_STORE,
    });
    installation.mail_group = project_owner;
    installation.check_catalog = check_restored_catalog;
    installation.check_cut = super::owners::check_suspensions;
    installation.confirm_release = confirm_release;
    installation.confirm_import = confirm_import;
    installation.retire_work = retire_work;
    installation
}

fn confirm_release(
    tx: &Transaction<'_>,
    project: &str,
    release: &kernel::deployments::ProjectRelease,
    receipt: &Value,
) -> Result<()> {
    anyhow::ensure!(tx.execute(
        "UPDATE projects SET revision=revision+1,sources=sources+1,body=?1
         WHERE id=?2 AND owner=?3 AND revision=?4 AND sources=?5",
        params![release.metadata.to_string(), project, release.owner, release.revision, release.sources_revision],
    )? == 1, "The project changed before the release receipt could be recorded.");
    anyhow::ensure!(tx.execute(
        "UPDATE plans SET receipt=?1 WHERE id=?2 AND project=?3 AND owner=?4 AND receipt IS NULL",
        params![receipt.to_string(), release.plan, project, release.owner],
    )? == 1, "The release plan changed before its receipt could be recorded.");
    Ok(())
}

fn confirm_import(tx: &Transaction<'_>, project: &str, owner: &str, revision: u64, metadata: &Value) -> Result<()> {
    anyhow::ensure!(tx.execute(
        "UPDATE projects SET revision=revision+1,sources=sources+1,body=?1 WHERE id=?2 AND owner=?3 AND revision=?4",
        params![metadata.to_string(), project, owner, revision],
    )? == 1, "The project changed before the import could complete.");
    Ok(())
}

fn retire_work(tx: &Transaction<'_>) -> Result<()> {
    if crate::table_exists(tx, "plans")? {
        tx.execute("DELETE FROM plans WHERE receipt IS NULL", [])?;
    }
    if crate::table_exists(tx, "package_imports")? {
        tx.execute("DELETE FROM package_imports WHERE plan NOT IN (SELECT id FROM plans)", [])?;
    }
    for table in ["source_read_requests", "conversation_live_authority", "conversation_execution_leases", "conversation_stop_requests"] {
        if crate::table_exists(tx, table)? {
            tx.execute(&format!("DELETE FROM {table}"), [])?;
        }
    }
    Ok(())
}

pub fn check_storage_catalog(state: &Konae) -> Result<()> {
    if kernel::app_recovery::StorageConfig::from_env()?.is_none() {
        return Ok(());
    }
    check_restored_catalog(&state.data_root)?;
    let db = kernel::installation::database::open(&state.data_root)?;
    kernel::installation::source_objects::install(&db)?;
    let missing: Option<String> = db.query_row(
        "SELECT p.id FROM projects p LEFT JOIN source_versions v ON v.project=p.id AND v.kind='draft' WHERE v.project IS NULL LIMIT 1",
        [],
        |row| row.get(0),
    ).optional()?;
    anyhow::ensure!(
        missing.is_none(),
        "Project {} has no confirmed source reference.",
        missing.unwrap_or_default()
    );
    Ok(())
}

pub fn check_restored_catalog(root: &Path) -> Result<()> {
    let path = root.join("konae.sqlite");
    if !path.try_exists()? {
        return Ok(());
    }
    let read = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY;
    let catalog = kernel::installation::database::open_with_flags(path, read)?;
    if !crate::table_exists(&catalog, "projects")?
        || !catalog.query_row("SELECT EXISTS(SELECT 1 FROM projects)", [], |row| {
            row.get::<_, bool>(0)
        })?
    {
        return Ok(());
    }
    let mut owner_tables = Vec::new();
    for (table, column) in [("app_users", "id"), ("creator_identities", "owner")] {
        if crate::table_exists(&catalog, table)? {
            owner_tables.push(format!("SELECT 1 FROM {table} WHERE {column}=?1"));
        }
    }
    anyhow::ensure!(
        !owner_tables.is_empty(),
        "The project catalog has no owner store."
    );
    let mut owner = catalog.prepare(&format!(
        "SELECT EXISTS({})",
        owner_tables.join(" UNION ALL ")
    ))?;
    let mut projects = catalog.prepare("SELECT id, owner FROM projects")?;
    let mut rows = projects.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let account: String = row.get(1)?;
        anyhow::ensure!(
            crate::runtime::valid_app_id(&id) && crate::layout::settings(root, &id).is_file(),
            "Catalog project {id} has no matching app folder."
        );
        anyhow::ensure!(
            owner.query_row([account], |r| r.get::<_, bool>(0))?,
            "Catalog project {id} has no matching owner."
        );
    }
    catalog.verify_read()?;
    Ok(())
}

fn project_owner(root: &Path, project_id: &str) -> Option<String> {
    let connection = kernel::installation::database::open_with_flags(
        root.join("konae.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    connection
        .query_row(
            "SELECT owner FROM projects WHERE id = ?1",
            [project_id],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten()
}

pub fn store(state: &Konae) -> Result<kernel::installation::database::ProtectedConnection> {
    Ok(kernel::installation::database::open(&state.data_root)?)
}

pub fn initialize_store(root: &Path) -> Result<()> {
    let db = kernel::installation::database::open(root)?;
    db.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS projects(id TEXT PRIMARY KEY, owner TEXT NOT NULL, body TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 0, sources INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE IF NOT EXISTS credentials(hash TEXT PRIMARY KEY, owner TEXT NOT NULL, scopes TEXT NOT NULL, projects TEXT NOT NULL, expires INTEGER NOT NULL, audience TEXT);
        CREATE TABLE IF NOT EXISTS plans(id TEXT PRIMARY KEY, owner TEXT NOT NULL, project TEXT NOT NULL, revision INTEGER NOT NULL, transfer TEXT NOT NULL, expires INTEGER NOT NULL, receipt TEXT, source_revision INTEGER NOT NULL DEFAULT 0, cleanup_uploads TEXT NOT NULL DEFAULT '[]');
        CREATE TABLE IF NOT EXISTS source_read_requests(owner TEXT NOT NULL, request_id TEXT NOT NULL, project TEXT NOT NULL, transfer TEXT, cancelled INTEGER NOT NULL DEFAULT 0, expires INTEGER NOT NULL, PRIMARY KEY(owner, request_id));
        CREATE TABLE IF NOT EXISTS audit(id INTEGER PRIMARY KEY, at INTEGER NOT NULL, actor TEXT NOT NULL, tool TEXT NOT NULL, target TEXT, ok INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS audit_actor ON audit(actor, id);")?;

    ensure_columns(&db, "credentials", &[("audience", "TEXT")])?;
    ensure_columns(&db, "audit", &[("detail", "TEXT")])?;
    ensure_columns(
        &db,
        "projects",
        &[("sources", "INTEGER NOT NULL DEFAULT 0")],
    )?;
    ensure_columns(
        &db,
        "plans",
        &[
            ("sources", "TEXT"),
            ("source_revision", "INTEGER NOT NULL DEFAULT 0"),
            ("cleanup_uploads", "TEXT NOT NULL DEFAULT '[]'"),
        ],
    )?;

    db.execute("CREATE INDEX IF NOT EXISTS audit_at ON audit(at)", [])?;
    super::owners::oauth::install(&db)?;
    super::projects::release::install_imports(&db)?;
    db.verify_read()
}

fn ensure_columns(
    db: &kernel::installation::database::ProtectedConnection,
    table: &str,
    additions: &[(&str, &str)],
) -> Result<()> {
    let mut existing = table_columns(db, table)?;
    for (column, declaration) in additions {
        if existing.contains(*column) {
            continue;
        }
        db.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {declaration}"),
            [],
        )?;
        existing.insert((*column).to_owned());
    }
    Ok(())
}

fn table_columns(
    db: &kernel::installation::database::ProtectedConnection,
    table: &str,
) -> Result<HashSet<String>> {
    let mut statement = db.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    Ok(columns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use uuid::Uuid;

    #[test]
    fn initialize_store_migrates_an_existing_catalog_once() {
        let root = std::env::temp_dir().join(format!("konae-catalog-migration-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let legacy = Connection::open(root.join("konae.sqlite")).unwrap();
        legacy.execute_batch(
            "CREATE TABLE projects(id TEXT PRIMARY KEY, owner TEXT NOT NULL, body TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE credentials(hash TEXT PRIMARY KEY, owner TEXT NOT NULL, scopes TEXT NOT NULL, projects TEXT NOT NULL, expires INTEGER NOT NULL);
             CREATE TABLE plans(id TEXT PRIMARY KEY, owner TEXT NOT NULL, project TEXT NOT NULL, revision INTEGER NOT NULL, transfer TEXT NOT NULL, expires INTEGER NOT NULL, receipt TEXT);
             CREATE TABLE audit(id INTEGER PRIMARY KEY, at INTEGER NOT NULL, actor TEXT NOT NULL, tool TEXT NOT NULL, target TEXT, ok INTEGER NOT NULL);
             INSERT INTO projects(id,owner,body) VALUES('legacy-app','legacy-owner','{}');
             INSERT INTO plans(id,owner,project,revision,transfer,expires) VALUES('legacy-plan','legacy-owner','legacy-app',0,'transfer',1);",
        ).unwrap();
        drop(legacy);

        initialize_store(&root).unwrap();
        initialize_store(&root).unwrap();

        let db = kernel::installation::database::open(&root).unwrap();
        for (table, expected) in [
            ("credentials", "audience"),
            ("audit", "detail"),
            ("projects", "sources"),
            ("plans", "sources"),
            ("plans", "source_revision"),
            ("plans", "cleanup_uploads"),
        ] {
            assert!(
                table_columns(&db, table).unwrap().contains(expected),
                "{table}.{expected}"
            );
        }
        let sources: i64 = db
            .query_row(
                "SELECT sources FROM projects WHERE id='legacy-app'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(sources, 0);
        let plan: (i64, String) = db
            .query_row(
                "SELECT source_revision,cleanup_uploads FROM plans WHERE id='legacy-plan'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(plan, (0, "[]".to_owned()));
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }
}
