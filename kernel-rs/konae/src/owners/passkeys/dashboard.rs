use super::*;

const FIRST_OWNER: &str = "dashboard.first_owner";
const GRANTED: &str = "dashboard.default_used";

pub(crate) fn remember_first_owner(db: &Connection, owner: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO account_meta(key,value) VALUES(?1,?2)",
        params![FIRST_OWNER, owner],
    )?;
    Ok(())
}

pub(super) fn pending(db: &Connection, owner: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM account_meta WHERE key=?1 AND value=?2)
         AND NOT EXISTS(SELECT 1 FROM account_meta WHERE key=?3)",
        params![FIRST_OWNER, owner, GRANTED],
        |row| row.get(0),
    )
}

pub(super) fn assign_default(
    tx: &rusqlite::Transaction<'_>,
    owner: &str,
    key: &str,
) -> rusqlite::Result<()> {
    if !pending(tx, owner)? {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO account_meta(key,value) VALUES(?1,'1')",
        [GRANTED],
    )?;
    let changed = tx.execute(
        "UPDATE owner_passkeys SET dashboard=1 WHERE id=?1 AND owner=?2
         AND EXISTS(SELECT 1 FROM app_users WHERE id=?2 AND state='active')
         AND NOT EXISTS(SELECT 1 FROM owner_passkeys WHERE owner=?2 AND dashboard=1)
         AND NOT EXISTS(SELECT 1 FROM audit WHERE tool='owner_dashboard_revoke' AND target=?1 AND ok=1)",
        params![key,owner])?;
    if changed == 1 {
        tx.execute("INSERT INTO audit(at,actor,tool,target,ok) VALUES(?1,'installation','owner_dashboard_grant',?2,1)",
                   params![now_ms(),key])?;
    }
    Ok(())
}

pub(super) fn upgrade(db: &Connection) -> rusqlite::Result<()> {
    if !exact_table_exists(db, "account_meta")? {
        return Ok(());
    }
    let tx = db.unchecked_transaction()?;
    let known = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM account_meta WHERE key=?1)",
        [FIRST_OWNER],
        |r| r.get::<_, bool>(0),
    )?;
    if !known {
        let first = tx
            .query_row(
                "SELECT id FROM app_users ORDER BY created_at,rowid LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        if let Some(owner) = first {
            remember_first_owner(&tx, &owner)?;
            let key = tx
                .query_row(
                    "SELECT id FROM owner_passkeys WHERE owner=?1 ORDER BY created,rowid LIMIT 1",
                    [&owner],
                    |r| r.get::<_, String>(0),
                )
                .optional()?;
            if let Some(key) = key {
                assign_default(&tx, &owner, &key)?;
            }
        }
    }
    tx.commit()
}

pub(crate) fn operator_command() -> Result<bool> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let grant = match args.first().map(String::as_str) {
        Some("owner-dashboard-grant") => true,
        Some("owner-dashboard-revoke") => false,
        _ => return Ok(false),
    };
    ensure!(
        args.len() == 3,
        "Use konae owner-dashboard-grant <email> <passkey-reference> or owner-dashboard-revoke <email> <passkey-reference>."
    );
    let root = PathBuf::from(env("KONAE_DATA_DIR", "/data"));
    let mut db = database::open(&root)?;
    set_grant(&mut db, &args[1], &args[2], grant)?;
    println!(
        "Installation counts access {} for passkey {}.",
        if grant { "granted" } else { "revoked" },
        args[2]
    );
    Ok(true)
}

fn set_grant(db: &mut Connection, email: &str, id: &str, grant: bool) -> Result<()> {
    let tx = db.transaction()?;
    ensure!(
        tx.execute(
            "UPDATE owner_passkeys SET dashboard=?1 WHERE id=?2 AND owner IN
        (SELECT id FROM app_users WHERE email=?3 COLLATE NOCASE AND (state='active' OR ?1=0))",
            params![grant, id, email]
        )? == 1,
        "No matching owner passkey. Check the email, account status and passkey reference."
    );
    let event = if grant {
        "owner_dashboard_grant"
    } else {
        "owner_dashboard_revoke"
    };
    tx.execute(
        "INSERT INTO audit(at,actor,tool,target,ok) VALUES(?1,'operator',?2,?3,1)",
        params![now_ms(), event, id],
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) fn counts(state: &Konae, db: &Connection) -> Result<Value> {
    let total = |sql: &str| db.query_row(sql, [], |r| r.get::<_, usize>(0));
    let owners = total("SELECT COUNT(*) FROM app_users")?;
    let projects = total("SELECT COUNT(*) FROM projects")?;
    let (deployments, databases) = if state
        .app_recovery
        .protects(app_recovery::storage::INSTALLATION_ID)
    {
        durable_totals(db)?
    } else {
        let ids = state
            .deployments
            .blocking_read()
            .values()
            .map(|app| app.id.clone())
            .collect::<std::collections::HashSet<_>>();
        let mut databases = 0;
        for id in &ids {
            if layout::database(&state.data_root, id).try_exists()? {
                databases += 1;
            }
        }
        (ids.len(), databases)
    };
    Ok(json!({"owners":owners,"projects":projects,"deployments":deployments,"databases":databases}))
}

fn durable_totals(db: &Connection) -> Result<(usize, usize)> {
    let sql = if exact_table_exists(db, "installation_storage_apps")? {
        "SELECT COUNT(*),COUNT(s.app_id) FROM installation_app_catalog c
         LEFT JOIN installation_storage_apps s USING(app_id)
         WHERE c.hostname IS NOT NULL AND c.deleted_at_ms IS NULL"
    } else {
        "SELECT COUNT(*),0 FROM installation_app_catalog WHERE hostname IS NOT NULL AND deleted_at_ms IS NULL"
    };
    Ok(db.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kernel::accounts::tests::{PASSWORD, fixture};

    #[test]
    fn upgrade_grants_only_the_first_owners_earliest_key_once() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE app_users(id TEXT PRIMARY KEY, created_at INTEGER, state TEXT, email TEXT);
            CREATE TABLE account_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
            CREATE TABLE audit(at INTEGER, actor TEXT, tool TEXT, target TEXT, ok INTEGER);
            INSERT INTO app_users VALUES('z',1,'active','first@test.local'),('a',1,'active','next@test.local');
            CREATE TABLE owner_passkeys(id TEXT PRIMARY KEY,owner TEXT,rp TEXT,dashboard INTEGER DEFAULT 0,created INTEGER);
            INSERT INTO owner_passkeys(id,owner,created) VALUES('other','a',1),('primary','z',2),('backup','z',3);")?;
        upgrade(&db)?;
        let approved = |db: &Connection| {
            db.query_row(
                "SELECT group_concat(id) FROM owner_passkeys WHERE dashboard=1",
                [],
                |r| r.get::<_, Option<String>>(0),
            )
        };
        assert_eq!(approved(&db)?.as_deref(), Some("primary"));
        set_grant(&mut db, "first@test.local", "primary", false)?;
        upgrade(&db)?;
        assert_eq!(approved(&db)?, None);
        assert!(!pending(&db, "z")?);
        db.execute("DELETE FROM account_meta", [])?;
        upgrade(&db)?;
        assert_eq!(approved(&db)?, None);
        Ok(())
    }

    #[tokio::test]
    async fn enrollment_order_does_not_change_which_owner_gets_the_default() -> Result<()> {
        let fixture = fixture(Verification::Local, false);
        let state = Konae::for_test(fixture.state.clone());
        let service = creator_store(&state)?;
        let first = service.signup("first@keys.test", PASSWORD)?.user.user_id;
        let next = service.signup("next@keys.test", PASSWORD)?.user.user_id;
        let mut db = database::open(&fixture.root)?;
        upgrade(&db)?;
        assert!(pending(&db, &first)?);
        assert!(!pending(&db, &next)?);
        for (i, owner) in [&next, &first, &first].into_iter().enumerate() {
            let tx = db.transaction()?;
            let key = format!("key-{i}");
            tx.execute(
                "INSERT INTO owner_passkeys(id,owner,rp,name,credential,passkey,created)
                       VALUES(?1,?2,'localhost','laptop',?3,'{}',0)",
                params![key, owner, vec![i as u8]],
            )?;
            assign_default(&tx, owner, &key)?;
            tx.commit()?;
        }
        assert_eq!(
            db.query_row(
                "SELECT group_concat(id) FROM owner_passkeys WHERE dashboard=1",
                [],
                |row| row.get::<_, String>(0)
            )?,
            "key-1"
        );
        assert!(!pending(&db, &first)?);
        Ok(())
    }

    #[test]
    fn totals_ignore_unpublished_and_deleted_apps_and_count_sleeping_databases() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE installation_app_catalog(app_id TEXT PRIMARY KEY, hostname TEXT, deleted_at_ms INTEGER);
            INSERT INTO installation_app_catalog VALUES ('live','live.test',NULL), ('old','old.test',1), ('draft',NULL,NULL);")?;
        assert_eq!(durable_totals(&db)?, (1, 0));
        db.execute_batch(
            "CREATE TABLE installation_storage_apps(app_id TEXT PRIMARY KEY);
            INSERT INTO installation_storage_apps VALUES ('live'),('draft'),('old'),('orphan');",
        )?;
        assert_eq!(durable_totals(&db)?, (1, 1));
        Ok(())
    }

    #[tokio::test]
    async fn grants_are_per_key_and_do_not_return_after_suspension_or_recovery() -> Result<()> {
        let fixture = fixture(Verification::Local, false);
        let state = Konae::for_test(fixture.state.clone());
        let service = creator_store(&state)?;
        let email = "owner@keys.test";
        let owner = service.signup(email, PASSWORD)?.user.user_id;
        let mut db = database::open(&fixture.root)?;
        db.execute("INSERT INTO owner_passkeys(id,owner,rp,name,credential,passkey,created)
                    VALUES('first',?1,'localhost','laptop',X'00','{}',0),('second',?1,'localhost','phone',X'01','{}',0)",[&owner])?;
        let grants = |db: &Connection| {
            db.query_row(
                "SELECT COALESCE(SUM(dashboard),0) FROM owner_passkeys",
                [],
                |r| r.get::<_, usize>(0),
            )
        };
        assert_eq!(grants(&db)?, 0);
        assert!(set_grant(&mut db, "other@keys.test", "first", true).is_err());
        set_grant(&mut db, email, "first", true)?;
        assert_eq!(grants(&db)?, 1);
        super::super::super::run_operator_command(&fixture.root, true, email)?;
        assert!(set_grant(&mut db, email, "first", true).is_err());
        super::super::super::run_operator_command(&fixture.root, false, email)?;
        assert_eq!(grants(&db)?, 0);
        set_grant(&mut db, email, "second", true)?;
        let challenge = service.request_recovery(email)?.unwrap();
        complete_creator(
            &state,
            Purpose::Recovery,
            &challenge.token,
            "new owner password",
        )
        .await?;
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM owner_passkeys", [], |row| row
                .get::<_, usize>(0))?,
            0
        );
        Ok(())
    }
}
