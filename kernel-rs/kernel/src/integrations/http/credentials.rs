use crate::*;
use crate::refusal::refuse;

use super::{HttpBinding, binding};
use crate::integrations::valid_secret_name;

const MAX_LIVE_KEYS: i64 = 50;
const SECRETS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS secrets(name TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER NOT NULL, use TEXT NOT NULL)";
pub(super) const KEY_PREFIX: &str = "lbk_";

fn ensure_secrets_schema(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(SECRETS_SCHEMA)
}

pub fn read_secrets(root: &Path, project: &str) -> Result<crate::app_recovery::ProtectedConnection> {
    if let Some(db) = crate::app_db::read_optional(&crate::layout::secrets(root, project))? {
        if crate::table_exists(&db, "secrets")? { return Ok(db); }
        drop(db);
        return secrets_store(root, project);
    }
    let db = crate::app_recovery::ProtectedConnection::open_in_memory()?;
    ensure_secrets_schema(&db)?;
    Ok(db)
}

pub fn secrets_store(root: &Path, project: &str) -> Result<crate::app_recovery::ProtectedConnection> {
    let path = crate::layout::secrets(root, project);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let db = crate::app_recovery::open_read_write(&path)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    ensure_secrets_schema(&db)?;
    Ok(db)
}

pub fn project_secret(db: &Connection, name: &str) -> Result<Option<String>> {
    secret_value(db, name)
}

fn secret_for_calls_only(db: &Connection, name: &str) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT use = 'call' FROM secrets WHERE name=?1",
            [name],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

pub(super) fn secret_value(db: &Connection, name: &str) -> Result<Option<String>> {
    stored_secret(db, name, false)
}

fn stored_secret(db: &Connection, name: &str, google: bool) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT value FROM secrets WHERE name=?1 AND (use = 'google') = ?2",
            rusqlite::params![name, google],
            |row| row.get(0),
        )
        .optional()?)
}

pub fn holds_route_secret(db: &Connection, value: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM secrets WHERE value = ?1 AND use = 'route')",
        [value],
        |row| row.get(0),
    )?)
}

pub fn sets_route_secret(a: &Value) -> bool {
    !crate::google::is_client_name(a["name"].as_str().unwrap_or(""))
        && matches!(a.get("use").and_then(Value::as_str), None | Some("route"))
}

pub fn google_client(db: &Connection) -> Result<crate::google::StoredClient> {
    Ok(crate::google::StoredClient {
        id: stored_secret(db, crate::google::CLIENT_ID, true)?,
        secret: stored_secret(db, crate::google::CLIENT_SECRET, true)?,
    })
}

pub fn require_secrets(db: &Connection, program: &ActionProgram) -> Result<()> {
    let mut names = program.actions.keys().collect::<Vec<_>>();
    names.sort();
    let mut actions = Vec::new();
    let mut secrets: Vec<String> = Vec::new();
    for name in names {
        let Ok(Some(HttpBinding {
            signature: Some(signature),
            ..
        })) = binding(name, &program.actions[name])
        else {
            continue;
        };
        if secret_for_calls_only(db, &signature.secret)? {
            let secret = &signature.secret;
            anyhow::bail!(refuse(
                "route.signature-secret-call-only",
                format!(
                    "Action {name} signs its route with the secret {secret}, which is set for calls only. Set a route secret with a value of its own."
                ),
            ));
        }
        match secret_value(db, &signature.secret)? {
            None => {
                actions.push(name.clone());
                if !secrets.contains(&signature.secret) {
                    secrets.push(signature.secret.clone());
                }
            }
            Some(value)
                if signature.scheme == crate::provider::Scheme::Svix
                    && crate::provider::svix_key(&value).is_none() =>
            {
                let secret = &signature.secret;
                anyhow::bail!(refuse(
                    "route.signature-svix-secret-invalid",
                    format!(
                        "Action {name} verifies svix signatures with the secret {secret}, which is not a whsec_ signing secret. Set it to the value the provider shows, starting with whsec_."
                    ),
                ));
            }
            Some(_) => {}
        }
    }
    unset_secrets_message(&actions, &secrets).map_or(Ok(()), |message| {
        Err(anyhow::anyhow!(refuse(
            "route.signature-secret-unset",
            message
        )))
    })
}

fn unset_secrets_message(actions: &[String], secrets: &[String]) -> Option<String> {
    let list = |items: &[String]| match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    let (names, secret_names) = (list(actions), list(secrets));
    match (actions, secrets) {
        ([], _) => None,
        ([action], [secret]) => Some(format!(
            "Action {action} signs with the secret {secret}, which is not set for this project. Set it with secret_set before publishing."
        )),
        (_, [secret]) => Some(format!(
            "Actions {names} sign with the secret {secret}, which is not set for this project. Set it with secret_set before publishing."
        )),
        _ => Some(format!(
            "Actions {names} sign with the secrets {secret_names}, which are not set for this project. Set each with secret_set before publishing."
        )),
    }
}

pub const VALUE_INVALID: &str =
    "A secret value is 16 to 512 printable ASCII characters without spaces.";
pub const SECRET_REUSED: &str = "Another of your projects already uses this secret value. A signature does not name the app, so a request signed for one would be accepted by the other. Set a different value.";

pub fn secrets_call(
    db: &Connection,
    project: &str,
    deployment: Option<&Deployment>,
    name: &str,
    a: &Value,
) -> Result<Value> {
    match name {
        "secrets_list" => {
            let mut query =
                db.prepare("SELECT name, updated_at, use, value FROM secrets ORDER BY name")?;
            let secrets = query
                .query_map([], |row| {
                    Ok(json!({
                        "name": row.get::<_, String>(0)?,
                        "updatedAt": row.get::<_, i64>(1)?,
                        "use": row.get::<_, String>(2)?,
                        "svixKey": crate::provider::svix_key(&row.get::<_, String>(3)?).is_some(),
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!({"projectId": project, "secrets": secrets}))
        }
        "secret_set" => {
            let secret = a["name"].as_str().unwrap_or("");
            anyhow::ensure!(
                valid_secret_name(secret),
                "A secret name uses lowercase letters, digits and \"_\", starting with a letter, up to 64 characters."
            );
            let value = a["value"].as_str().unwrap_or("");
            if !((16..=512).contains(&value.len())
                && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte)))
            {
                return Err(refuse("secret.value-invalid", VALUE_INVALID).into());
            }
            let google_name = crate::google::is_client_name(secret);
            let usage = match (a.get("use").and_then(Value::as_str), google_name) {
                (None | Some("google"), true) => "google",
                (Some(_), true) => {
                    return Err(refuse(
                        "secret.google-names-reserved",
                        crate::google::NAMES_RESERVED,
                    )
                    .into());
                }
                (Some("google"), false) => {
                    return Err(
                        refuse("secret.google-names-only", crate::google::NAMES_ONLY).into(),
                    );
                }
                (None | Some("route"), false) => "route",
                (Some("call"), false) => "call",
                (Some(_), false) => {
                    anyhow::bail!(r#"A secret's use is "route", "call" or "google"."#)
                }
            };
            if secret == crate::google::CLIENT_ID && value.starts_with("GOCSPX-") {
                return Err(refuse(
                    "secret.google-id-looks-like-secret",
                    crate::google::ID_LOOKS_LIKE_SECRET,
                )
                .into());
            }
            db.execute(
                "INSERT INTO secrets(name, value, updated_at, use) VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(name) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at, use=excluded.use",
                rusqlite::params![secret, value, now_ms() as i64, usage],
            )?;
            Ok(json!({"projectId": project, "name": secret, "updatedAt": now_ms(), "use": usage}))
        }
        "secret_delete" => {
            let secret = a["name"].as_str().unwrap_or("");
            if let Some(deployment) = deployment {
                if crate::google::is_client_name(secret)
                    && deployment
                        .sign_in_methods
                        .contains(&crate::SignInMethod::Google)
                {
                    return Err(
                        refuse("secret.google-still-on", crate::google::still_on(secret)).into(),
                    );
                }
                let program: ActionProgram = serde_json::from_str(&deployment.actions)?;
                let mut users = program
                    .actions
                    .iter()
                    .filter(|(action, definition)| {
                        matches!(binding(action, definition), Ok(Some(HttpBinding { signature: Some(ref s), .. })) if s.secret == secret)
                    })
                    .map(|(action, _)| action.as_str())
                    .collect::<Vec<_>>();
                users.sort();
                anyhow::ensure!(
                    users.is_empty(),
                    "The published action {} signs with {secret}. Publish without that signature before deleting the secret.",
                    users.join(", ")
                );
                let callers: Vec<String> = crate::calls::secrets(&program)
                    .into_iter()
                    .filter(|(_, used)| used == secret)
                    .map(|(action, _)| action)
                    .collect();
                anyhow::ensure!(
                    callers.is_empty(),
                    "The published call {} uses {secret}. Publish without that auth before deleting the secret.",
                    callers.join(", ")
                );
            }
            let removed = db.execute("DELETE FROM secrets WHERE name=?1", [secret])?;
            Ok(json!({"projectId": project, "name": secret, "deleted": removed > 0}))
        }
        _ => anyhow::bail!("Unknown tool."),
    }
}

#[derive(Clone, Debug)]
pub struct ApiKey {
    pub id: String,
    pub actions: Vec<String>,
    pub files: Vec<String>,
}

pub const REVOKED_AT_IMPORT: &str = "import";

pub(crate) const API_KEY_COLUMNS: [&str; 8] = [
    "id",
    "token_hash",
    "name",
    "actions",
    "files",
    "created_at",
    "revoked_at",
    "revoked_reason",
];

pub(crate) fn keys_table(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS api_keys(
           id TEXT PRIMARY KEY, token_hash TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
           actions TEXT NOT NULL, files TEXT NOT NULL, created_at INTEGER NOT NULL, revoked_at INTEGER,
           revoked_reason TEXT)",
    )?;
    add_revoked_reason(db)
}

pub fn add_revoked_reason(db: &Connection) -> rusqlite::Result<()> {
    let present: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('api_keys') WHERE lower(name)='revoked_reason')",
        [],
        |row| row.get(0),
    )?;
    if !present {
        db.execute_batch("ALTER TABLE api_keys ADD COLUMN revoked_reason TEXT")?;
    }
    Ok(())
}

pub(super) fn identity_connection(state: &AppState, deployment: &Deployment) -> Result<crate::app_recovery::ProtectedConnection> {
    open_auth(state, deployment).map_err(|error_value| anyhow::anyhow!(error_value.to_string()))?;
    let db = crate::app_recovery::open_read_write(&crate::layout::identity(&state.data_root, &deployment.id))?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    keys_table(&db)?;
    Ok(db)
}

pub(super) fn key_hash(token: &str) -> String {
    crate::digest(token.as_bytes())
}

pub(super) fn find_key(path: &Path, token: &str) -> Result<Option<ApiKey>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let db = crate::app_db::identity_reader(path)?;
    if !table_exists(&db, "api_keys")? {
        return Ok(None);
    }
    let row: Option<(String, String, String)> = db
        .query_row(
            "SELECT id, actions, files FROM api_keys WHERE token_hash=?1 AND revoked_at IS NULL",
            [key_hash(token)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    Ok(match row {
        Some((id, actions, files)) => Some(ApiKey {
            id,
            actions: serde_json::from_str(&actions)?,
            files: serde_json::from_str(&files)?,
        }),
        None => None,
    })
}

pub fn revoke_imported_keys(db: &Connection) -> Result<usize> {
    if !table_exists(db, "api_keys")? {
        return Ok(0);
    }
    add_revoked_reason(db)?;
    Ok(db.execute(
        "UPDATE api_keys SET revoked_at=?1, revoked_reason=?2 WHERE revoked_at IS NULL",
        rusqlite::params![now_ms() as i64, REVOKED_AT_IMPORT],
    )?)
}

pub(crate) fn is_revoked(db: &Connection, key: &str) -> Result<bool> {
    Ok(db.query_row("SELECT revoked_at IS NOT NULL FROM api_keys WHERE id=?1", [key], |row| row.get(0))?)
}

pub(crate) fn restore_revocation(db: &Connection, key: &str) -> Result<usize> {
    if !table_exists(db, "api_keys")? {
        return Ok(0);
    }
    Ok(db.execute("UPDATE api_keys SET revoked_at=?1 WHERE id=?2 AND revoked_at IS NULL",
        rusqlite::params![crate::now_ms() as i64, key])?)
}

fn key_view(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let parse = |text: String| serde_json::from_str::<Value>(&text).unwrap_or(json!([]));
    Ok(json!({
        "keyId": row.get::<_, String>(0)?,
        "name": row.get::<_, String>(1)?,
        "actions": parse(row.get(2)?),
        "files": parse(row.get(3)?),
        "createdAt": row.get::<_, i64>(4)?,
        "revokedAt": row.get::<_, Option<i64>>(5)?,
        "revokedReason": row.get::<_, Option<String>>(6)?,
    }))
}

pub async fn api_keys_call(
    state: &AppState,
    deployment: &Deployment,
    name: &str,
    a: &Value,
) -> Result<Value> {
    let _identity_guard = database_lock(state, &format!("identity:{}", deployment.id)).await;
    if name == "api_keys_list"
        && !crate::layout::identity(&state.data_root, &deployment.id).try_exists()?
    {
        return Ok(json!({"deploymentId": deployment.id, "keys": []}));
    }
    let db = identity_connection(state, deployment)?;
    match name {
        "api_keys_list" => {
            let keys = crate::query_rows(&db,
                "SELECT id, name, actions, files, created_at, revoked_at, revoked_reason FROM api_keys ORDER BY created_at DESC, id",
                [], key_view,
            )?;
            Ok(json!({"deploymentId": deployment.id, "keys": keys}))
        }
        "api_keys_create" => {
            let label = a["name"].as_str().unwrap_or("").trim();
            anyhow::ensure!(
                (1..=80).contains(&label.chars().count()),
                "A key name is 1 to 80 characters."
            );
            let actions: Vec<String> =
                serde_json::from_value(a.get("actions").cloned().unwrap_or(json!([])))?;
            let mut files: Vec<String> =
                serde_json::from_value(a.get("files").cloned().unwrap_or(json!([])))?;
            files.sort();
            files.dedup();
            anyhow::ensure!(
                files
                    .iter()
                    .all(|visibility| visibility == "public" || visibility == "private"),
                "A key's files are \"public\", \"private\" or both."
            );
            anyhow::ensure!(
                !actions.is_empty() || !files.is_empty(),
                "Name at least one action or file visibility for the key."
            );
            require_api_key_modules(&deployment.modules, &actions, &files)?;
            let program: ActionProgram = serde_json::from_str(&deployment.actions)?;
            for action in &actions {
                let definition = program.actions.get(action).ok_or_else(|| {
                    anyhow::anyhow!("Action {action} is not declared on this Deployment.")
                })?;
                anyhow::ensure!(
                    matches!(binding(action, definition), Ok(Some(_))),
                    "Action {action} has no HTTP route, so a key cannot call it."
                );
            }
            let live: i64 = db.query_row(
                "SELECT COUNT(*) FROM api_keys WHERE revoked_at IS NULL",
                [],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                live < MAX_LIVE_KEYS,
                "This Deployment already has {MAX_LIVE_KEYS} live keys. Revoke one first."
            );
            let id = format!("key_{}", &Uuid::new_v4().simple().to_string()[..16]);
            let token = format!(
                "{KEY_PREFIX}{}{}",
                Uuid::new_v4().simple(),
                Uuid::new_v4().simple()
            );
            let created = now_ms() as i64;
            db.execute(
                "INSERT INTO api_keys(id, token_hash, name, actions, files, created_at) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![id, key_hash(&token), label, serde_json::to_string(&actions)?, serde_json::to_string(&files)?, created],
            )?;
            Ok(
                json!({"keyId": id, "key": token, "name": label, "actions": actions, "files": files, "createdAt": created,
                "note": "The key appears only in this answer. Send it as Authorization: Bearer <key>."}),
            )
        }
        "api_keys_revoke" => {
            let id = a["keyId"].as_str().unwrap_or("");
            let pending = {
                let tx = db.unchecked_transaction()?;
                let changed = tx.execute(
                    "UPDATE api_keys SET revoked_at=?1 WHERE id=?2 AND revoked_at IS NULL",
                    rusqlite::params![now_ms() as i64, id],
                )?;
                anyhow::ensure!(
                    changed == 1
                        || tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM api_keys WHERE id=?1)",
                            [id],
                            |row| row.get::<_, bool>(0)
                        )?,
                    "Key not found."
                );
                let pending = crate::copies::Pending::begin(
                    &state.data_root,
                    &format!("{}/{id}", deployment.id),
                    "revoking the app key and recording its revocation",
                )?;
                tx.commit()?;
                pending
            };
            crate::recovery::record(
                state,
                crate::recovery::Entry::new("api-key", Some(&deployment.id), id, "revoked"),
            )
            .await?;
            pending.finish()?;
            Ok(json!({"keyId": id, "revoked": true}))
        }
        _ => anyhow::bail!("Unknown tool."),
    }
}

pub(super) fn require_api_key_modules(
    modules: &std::collections::BTreeMap<String, Value>,
    actions: &[String],
    files: &[String],
) -> Result<()> {
    if !files.is_empty() {
        crate::modules::require_on(modules, "files").map_err(anyhow::Error::new)?;
    }
    if !actions.is_empty() {
        crate::modules::require_on(modules, "actions").map_err(anyhow::Error::new)?;
        crate::modules::require_on(modules, "http").map_err(anyhow::Error::new)?;
    }
    Ok(())
}
