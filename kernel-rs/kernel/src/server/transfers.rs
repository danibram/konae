use crate::installation::database;
use crate::*;
use rusqlite::params;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

pub const CHUNK: usize = 64 * 1024;
pub const ADMIN_CHUNK: usize = 4 * 1024 * 1024;
pub const ADMIN_MCP_BODY_BYTES: usize = ADMIN_CHUNK.div_ceil(3) * 4 + 64 * 1024;

pub fn chunk_bytes(principal: &str) -> usize {
    if principal.starts_with("runtime:") { CHUNK } else { ADMIN_CHUNK }
}
pub const MAX_TRANSFER: usize = crate::size::MAX_OWNER_UPLOAD_BYTES;
pub const MAX_ADMIN_TRANSFERS: usize = 128;
pub const MAX_DEPLOYMENT_TRANSFERS: usize = 32;
pub const MAX_VISITOR_TRANSFERS: usize = 16;
pub const MAX_ADMIN_PRINCIPAL_TRANSFERS: usize = 8;
pub const MAX_RUNTIME_PRINCIPAL_TRANSFERS: usize = 2;
pub const ADMIN_TRANSFER_TTL_MS: u64 = 60 * 60 * 1000;
pub const RUNTIME_TRANSFER_TTL_MS: u64 = 10 * 60 * 1000;

const RECEIPT_TTL_MS: u64 = 24 * 60 * 60 * 1000;

pub const TRANSFERS_DATABASE: &str = crate::installation::database::FILE;

pub fn store(state: &AppState) -> Result<crate::installation::database::ProtectedConnection> {
    let db = crate::installation::database::open_path(state.data_root.join(TRANSFERS_DATABASE))?;
    db.execute_batch("PRAGMA journal_mode=WAL;")?;
    ensure_schema(&db)?;
    Ok(db)
}

fn ensure_schema(db: &rusqlite::Connection) -> Result<()> {
    if crate::table_exists(db, "transfers")? && crate::table_exists(db, "file_receipts")? {
        crate::ensure_table_columns(db, "file_receipts", &[("created", "INTEGER")])?;
        return Ok(());
    }
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS transfers(id TEXT PRIMARY KEY, principal TEXT NOT NULL, body TEXT NOT NULL, expires INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS file_receipts(transfer_id TEXT PRIMARY KEY, principal TEXT NOT NULL, request_hash TEXT NOT NULL, body TEXT NOT NULL, created INTEGER);")?;
    Ok(())
}

const ADMISSION_INDEXES: &str = "
    CREATE INDEX IF NOT EXISTS transfers_expires ON transfers(expires);
    CREATE INDEX IF NOT EXISTS transfers_principal ON transfers(principal);";

const EXPIRED: &str = "SELECT id,principal,body FROM transfers WHERE expires<=?1";
const PRINCIPAL_COUNT: &str = "SELECT count(*) FROM transfers WHERE principal=?1";
const ADMIN_COUNT: &str = "
    SELECT (SELECT count(*) FROM transfers WHERE principal < 'runtime:')
         + (SELECT count(*) FROM transfers WHERE principal >= 'runtime;')";
const VISITOR_COUNT: &str = "SELECT count(*) FROM transfers WHERE principal >= ?1 AND principal < ?2";
const USER_COUNT: &str = "
    SELECT (SELECT count(*) FROM transfers WHERE principal >= ?1 AND principal < ?2)
         + (SELECT count(*) FROM transfers WHERE principal >= ?3 AND principal < ?4)";

pub fn transfer_path(state: &AppState, id: &str) -> Result<PathBuf> {
    anyhow::ensure!(Uuid::parse_str(id).is_ok(), "Invalid transfer ID.");
    Ok(state.data_root.join("transfers").join(id))
}

pub fn completed_upload(state: &AppState, principal: &str, id: &str) -> Result<bool> {
    let Some(upload) = owned_transfer(state, principal, &json!({"transferId": id}))? else { return Ok(false) };
    anyhow::ensure!(upload["direction"] == "upload" && upload["complete"] == true, "Completed upload required.");
    Ok(true)
}

pub fn transfer(state: &AppState, principal: &str, a: &Value) -> Result<Value> {
    owned_transfer(state, principal, a)?.ok_or_else(|| anyhow::anyhow!("Transfer not found or expired."))
}

pub fn owned_transfer(state: &AppState, principal: &str, a: &Value) -> Result<Option<Value>> {
    let id = a["transferId"].as_str().ok_or_else(|| anyhow::anyhow!("Transfer ID required."))?;
    transfer_path(state, id)?;
    let body: Option<String> = store(state)?
        .query_row(
            "SELECT body FROM transfers WHERE id=?1 AND principal=?2 AND expires>?3",
            params![id, principal, now_ms()],
            |r| r.get(0),
        )
        .optional()?;
    body.map(|value| serde_json::from_str(&value).map_err(Into::into)).transpose()
}

pub(super) enum DirectUpload {
    Receipt(Value),
    Pending(Value),
}

pub(super) async fn direct_upload(state: &AppState, principal: &str, id: &str) -> Result<Option<DirectUpload>> {
    let (principal, id) = (principal.to_owned(), id.to_owned());
    database::read(state, move |db| {
        if !crate::table_exists(db, "transfers")? {
            return Ok(None);
        }
        let receipt: Option<String> = if crate::table_exists(db, "file_receipts")? {
            db.query_row(
                "SELECT body FROM file_receipts WHERE transfer_id=?1 AND principal=?2 AND request_hash='direct'",
                params![id, principal],
                |row| row.get(0),
            )
            .optional()?
        } else {
            None
        };
        if let Some(body) = receipt {
            return Ok(Some(DirectUpload::Receipt(serde_json::from_str(&body)?)));
        }
        let pending: Option<String> = db
            .query_row(
                "SELECT body FROM transfers WHERE id=?1 AND principal=?2 AND expires>?3",
                params![id, principal, now_ms()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(body) = pending else { return Ok(None) };
        let transfer: Value = serde_json::from_str(&body)?;
        Ok((transfer["directUpload"] == true).then_some(DirectUpload::Pending(transfer)))
    })
    .await
}

pub(super) async fn confirm_direct(state: &AppState, principal: &str, id: &str, result: &Value) -> Result<()> {
    let (principal, id, body) = (principal.to_owned(), id.to_owned(), result.to_string());
    database::transaction(state, move |tx| {
        ensure_schema(tx)?;
        tx.execute(
            "INSERT INTO file_receipts(transfer_id,principal,request_hash,body,created) VALUES(?1,?2,'direct',?3,?4)",
            params![id, principal, body, now_ms()],
        )?;
        tx.execute("DELETE FROM transfers WHERE id=?1 AND principal=?2", params![id, principal])?;
        Ok(())
    })
    .await
}

pub(crate) fn start_cleanup(state: &AppState) -> tokio_util::sync::DropGuard {
    let stop = tokio_util::sync::CancellationToken::new();
    let guard = stop.clone().drop_guard();
    let state = state.clone();
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(std::time::Duration::from_secs(60));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = ticks.tick() => {
                    if crate::recovery::hold(&state.data_root).is_none() {
                        if let Err(error) = cleanup_transfers(&state).await {
                            eprintln!("Expired transfer cleanup failed: {error:#}");
                        }
                        if let Err(error) = cleanup_receipts(&state).await {
                            eprintln!("Expired receipt cleanup failed: {error:#}");
                        }
                    }
                }
            }
        }
    });
    guard
}

async fn cleanup_receipts(state: &AppState) -> Result<()> {
    if !database::path(&state.data_root).exists() {
        return Ok(());
    }
    let oldest = now_ms().saturating_sub(RECEIPT_TTL_MS);
    let seconds = now_ms() / 1000;
    let stale = database::read(state, move |db| {
        if crate::table_exists(db, "file_receipts")? {
            let query = if crate::table_has_column(db, "file_receipts", "created")? {
                "SELECT EXISTS(SELECT 1 FROM file_receipts WHERE created IS NULL OR created<=?1)"
            } else {
                "SELECT EXISTS(SELECT 1 FROM file_receipts WHERE ?1>=0)"
            };
            if db.query_row(query, [oldest], |row| row.get(0))? {
                return Ok(true);
            }
        }
        for table in super::app_oauth::EXPIRING_TABLES {
            if crate::table_exists(db, table)?
                && db.query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE expires_at<=?1)"),
                    [seconds],
                    |row| row.get(0),
                )?
            {
                return Ok(true);
            }
        }
        Ok(false)
    })
    .await?;
    if !stale {
        return Ok(());
    }
    database::transaction(state, move |tx| {
        ensure_schema(tx)?;
        tx.execute("DELETE FROM file_receipts WHERE created<=?1", [oldest])?;
        tx.execute("UPDATE file_receipts SET created=?1 WHERE created IS NULL", [now_ms()])?;
        for table in super::app_oauth::EXPIRING_TABLES {
            if crate::table_exists(tx, table)? {
                tx.execute(&format!("DELETE FROM {table} WHERE expires_at<=?1"), [seconds])?;
            }
        }
        Ok(())
    })
    .await
}

async fn cleanup_transfers(state: &AppState) -> Result<()> {
    if !database::path(&state.data_root).exists() {
        return Ok(());
    }
    let ids = database::read(state, |db| {
        if !crate::table_exists(db, "transfers")? {
            return Ok(Vec::new());
        }
        Ok(crate::query_rows(db, EXPIRED, [now_ms()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })?)
    })
    .await?;
    let mut expired = Vec::new();
    let mut uploads = HashMap::<PathBuf, HashMap<String, PathBuf>>::new();
    for (id, principal, body) in ids {
        if state
            .db_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(&format!("transfer:{id}"))
        {
            continue;
        }
        let path = transfer_path(state, &id)?;
        if serde_json::from_str::<Value>(&body).is_ok_and(|value| value["directUpload"] == true)
            && let Some(deployment) = principal.strip_prefix("runtime:").and_then(|rest| rest.split(':').next())
        {
            let directory = crate::layout::files(&state.data_root, deployment);
            uploads.entry(directory).or_default().insert(id.clone(), path);
        } else {
            let _ = tokio::fs::remove_file(path).await;
        }
        expired.push(id);
    }
    for (directory, paths) in uploads {
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            for path in paths.values() {
                let _ = std::fs::remove_file(path);
            }
            let Ok(entries) = std::fs::read_dir(directory) else { return Ok(()) };
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                if let Some(name) = name.to_str().and_then(|name| name.strip_prefix('.'))
                    && let Some((id, _)) = name.split_once(".blob.upload-")
                    && paths.contains_key(id)
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
            Ok(())
        })
        .await??;
    }
    for batch in expired.chunks(128) {
        let ids = batch.to_vec();
        database::transaction(state, move |tx| {
            let mut delete = tx.prepare("DELETE FROM transfers WHERE id=?1 AND expires<=?2")?;
            for id in ids {
                delete.execute(params![id, now_ms()])?;
            }
            Ok(())
        })
        .await?;
    }
    Ok(())
}

enum Payload<'a> {
    Empty,
    DirectUpload,
    Download(&'a Path),
}

pub async fn new_transfer(state: &AppState, principal: &str, value: Value) -> Result<Value> {
    let payload = if value["directUpload"] == true { Payload::DirectUpload } else { Payload::Empty };
    publish_transfer(state, principal, value, payload).await
}

pub(crate) async fn publish_download(
    state: &AppState,
    principal: &str,
    mut value: Value,
    bytes: &Path,
) -> Result<Value> {
    value["direction"] = json!("download");
    value["complete"] = json!(true);
    publish_transfer(state, principal, value, Payload::Download(bytes)).await
}

fn pool_usage(db: &rusqlite::Connection, principal: &str) -> Result<(usize, usize)> {
    // In SQLite binary order, replacing a trailing ':' with ';' gives the exclusive end of the prefix.
    let Some(rest) = principal.strip_prefix("runtime:") else {
        return Ok((db.query_row(ADMIN_COUNT, [], |row| row.get(0))?, MAX_ADMIN_TRANSFERS));
    };
    let (deployment, user) = rest.split_once(':').unwrap_or((rest, ""));
    let visitors = format!("runtime:{deployment}:anon:");
    let after_visitors = format!("runtime:{deployment}:anon;");
    if user.starts_with("anon:") {
        let total = db.query_row(VISITOR_COUNT, [visitors, after_visitors], |row| row.get(0))?;
        return Ok((total, MAX_VISITOR_TRANSFERS));
    }
    let users = db.query_row(
        USER_COUNT,
        [format!("runtime:{deployment}:"), visitors, after_visitors, format!("runtime:{deployment};")],
        |row| row.get(0),
    )?;
    Ok((users, MAX_DEPLOYMENT_TRANSFERS))
}

async fn publish_transfer(state: &AppState, principal: &str, value: Value, payload: Payload<'_>) -> Result<Value> {
    cleanup_transfers(state).await?;
    let (per_principal, ttl) = if principal.starts_with("runtime:") {
        (MAX_RUNTIME_PRINCIPAL_TRANSFERS, RUNTIME_TRANSFER_TTL_MS)
    } else {
        (MAX_ADMIN_PRINCIPAL_TRANSFERS, ADMIN_TRANSFER_TTL_MS)
    };
    let id = Uuid::new_v4().to_string();
    let expires = now_ms() + ttl;
    let path = transfer_path(state, &id)?;
    if !matches!(payload, Payload::DirectUpload) {
        tokio::fs::create_dir_all(state.data_root.join("transfers")).await?;
    }
    let materialized = match payload {
        Payload::Empty => {
            std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
            true
        }
        Payload::Download(source) => {
            std::fs::rename(source, &path)?;
            true
        }
        Payload::DirectUpload => false,
    };
    let owner = principal.to_owned();
    let transfer_id = id.clone();
    let body = value.to_string();
    let reserved = database::transaction(state, move |db| {
        ensure_schema(db)?;
        db.execute_batch(ADMISSION_INDEXES)?;
        let count: usize = db.query_row(PRINCIPAL_COUNT, [&owner], |row| row.get(0))?;
        let (total, limit) = pool_usage(db, &owner)?;
        if count >= per_principal || total >= limit {
            return Ok(false);
        }
        db.execute(
            "INSERT INTO transfers(id,principal,body,expires) VALUES(?1,?2,?3,?4)",
            params![transfer_id, owner, body, expires],
        )?;
        Ok(true)
    })
    .await
    .and_then(|admitted| {
        anyhow::ensure!(admitted, "Too many active transfers. Cancel completed transfers before starting another.");
        Ok(())
    });
    if let Err(failure) = reserved {
        if materialized {
            let _ = tokio::fs::remove_file(&path).await;
        }
        return Err(failure);
    }
    Ok(
        json!({"transferId":id,"size":value["size"],"sha256":value["sha256"],"chunkBytes":chunk_bytes(principal),"expiresAt":expires}),
    )
}

pub async fn download(state: &AppState, principal: &str, bytes: &[u8], project: Option<&str>) -> Result<Value> {
    download_bytes(state, principal, bytes, project, false).await
}

pub async fn build_download(state: &AppState, principal: &str, bytes: &[u8], project: &str) -> Result<Value> {
    download_bytes(state, principal, bytes, Some(project), true).await
}

async fn download_bytes(
    state: &AppState,
    principal: &str,
    bytes: &[u8],
    project: Option<&str>,
    build: bool,
) -> Result<Value> {
    anyhow::ensure!(bytes.len() <= MAX_TRANSFER, "Download exceeds transfer limit.");
    let (scratch, mut file) = stage_download(&state.data_root).await?;
    file.write_all(bytes).await?;
    file.flush().await?;
    drop(file);
    publish_download(
        state,
        principal,
        json!({
            "size":bytes.len(),"sha256":digest(bytes),"projectId":project,"buildDownload":build
        }),
        scratch.path(),
    )
    .await
}

async fn stage_download(root: &Path) -> Result<(crate::temporary::TemporaryFile, tokio::fs::File)> {
    let directory = root.join("transfers");
    tokio::fs::create_dir_all(&directory).await?;
    let path = directory.join(format!(".download-{}", Uuid::new_v4()));
    let (scratch, file) = crate::temporary::TemporaryFile::create(path)?;
    Ok((scratch, tokio::fs::File::from_std(file)))
}

pub async fn download_body(state: &AppState, principal: &str, body: Body) -> Result<Value> {
    let (scratch, mut output) = stage_download(&state.data_root).await?;
    let (size, sha256) = crate::body_file::write(body, &mut output, u64::MAX).await?;
    output.flush().await?;
    drop(output);
    publish_download(
        state,
        principal,
        json!({
            "size":size,"sha256":sha256,"projectId":null
        }),
        scratch.path(),
    )
    .await
}

pub async fn receive_body(state: &AppState, principal: &str, id: &str, body: Body) -> Result<Value> {
    let path = transfer_path(state, id)?;
    let _guard = database_lock(state, &format!("transfer:{id}")).await;
    let transfer = transfer(state, principal, &json!({"transferId": id}))?;
    anyhow::ensure!(
        transfer["direction"] == "upload" && transfer["complete"] != true && transfer["directUpload"] != true,
        "Transfer is immutable."
    );
    let size = transfer["size"].as_u64().unwrap_or(0);
    let mut file = tokio::io::BufWriter::with_capacity(CHUNK, tokio::fs::File::create(&path).await?);
    let (written, sha256) = crate::body_file::write(body, &mut file, size).await?;
    file.flush().await?;
    file.get_ref().sync_data().await?;
    complete_upload(state, id, transfer, written, sha256)
}

fn complete_upload(state: &AppState, id: &str, mut transfer: Value, size: u64, sha256: String) -> Result<Value> {
    anyhow::ensure!(
        transfer["size"].as_u64() == Some(size) && transfer["sha256"] == sha256,
        "Upload size or SHA-256 mismatch."
    );
    transfer["complete"] = json!(true);
    let updated = store(state)?.execute(
        "UPDATE transfers SET body=?1 WHERE id=?2 AND expires>?3",
        params![transfer.to_string(), id, now_ms()],
    )?;
    anyhow::ensure!(updated == 1, "Transfer not found or expired.");
    Ok(json!({"transferId":id,"complete":true,"sha256":sha256}))
}

pub async fn transfer_call(state: &AppState, principal: &str, name: &str, a: &Value, runtime: bool) -> Result<Value> {
    if name == "transfer_begin" {
        let size = a["size"].as_u64().unwrap_or(0);
        let hash = a["sha256"].as_str().unwrap_or("");
        let component = a["component"].as_str().filter(|_| !runtime);
        match component {
            Some(component) => {
                let limit = if component == "assets" {
                    crate::app_folders::assets::MAX_UPLOAD
                } else {
                    crate::package::component_limit(component, &state.files.limits)?
                };
                anyhow::ensure!(
                    (1..=limit).contains(&size),
                    "Transfer size is outside the limit of {limit} bytes for the {component} component."
                );
            }
            None if runtime => anyhow::ensure!(
                (1..=state.files.limits.max_file_bytes).contains(&size),
                "{}",
                state.files.limits.file_size_refused()
            ),
            None => crate::size::check_owner_upload_bytes(size).map_err(anyhow::Error::msg)?,
        }
        anyhow::ensure!(crate::is_lower_sha256(hash), "Invalid SHA-256 checksum.");
        let direct = runtime && a["name"].is_string();
        let mut body =
            json!({"direction":"upload","size":size,"sha256":hash,"complete":false,"projectId":a["projectId"]});
        if !runtime && let Some(conversation) = a["agentBuildConversation"].as_str() {
            body["agentBuildConversation"] = json!(conversation);
        }
        if direct {
            body["directUpload"] = json!(true);
            body["name"] = a["name"].clone();
            body["type"] = a.get("type").cloned().unwrap_or(json!("application/octet-stream"));
            body["visibility"] = a.get("visibility").cloned().unwrap_or(Value::Null);
            if let Some(folder) = a["folder"].as_str() {
                anyhow::ensure!(crate::files::valid_folder(folder), "{}", crate::files::INVALID_FOLDER);
                body["folder"] = json!(folder);
            }
        }
        if let Some(component) = component {
            crate::package::ensure_upload_space(state, size)?;
            body["component"] = json!(component);
        }
        let mut transfer = new_transfer(state, principal, body).await?;
        if direct {
            transfer["uploadUrl"] = json!(format!("/_konae/transfers/{}", transfer["transferId"].as_str().unwrap()));
        }
        return Ok(transfer);
    }
    let id = a["transferId"].as_str().unwrap();
    let path = transfer_path(state, id)?;
    let _guard = database_lock(state, &format!("transfer:{id}")).await;
    if name == "transfer_cancel" {
        let delete_record = || -> Result<()> {
            store(state)?.execute("DELETE FROM transfers WHERE id=?1 AND principal=?2", params![id, principal])?;
            Ok(())
        };
        if principal.starts_with("runtime:") {
            transfer(state, principal, a)?;
            delete_record()?;
            let _ = tokio::fs::remove_file(path).await;
        } else if owned_transfer(state, principal, a)?.is_some() {
            crate::optional_file(tokio::fs::remove_file(path).await)?;
            delete_record()?;
        }
        return Ok(json!({"ok":true}));
    }
    let t = transfer(state, principal, a)?;
    anyhow::ensure!(t["directUpload"] != true, "This upload uses its temporary PUT URL.");
    match name {
        "transfer_status" => Ok(
            json!({"transferId":id,"offset":tokio::fs::metadata(path).await?.len(),"complete":t["complete"],"size":t["size"],"sha256":t["sha256"]}),
        ),
        "transfer_read" => {
            anyhow::ensure!(t["complete"] == true, "Transfer is incomplete.");
            let offset = a["offset"].as_u64().unwrap();
            let size = t["size"].as_u64().unwrap();
            anyhow::ensure!(offset <= size, "Offset exceeds transfer size.");
            let mut file = tokio::fs::File::open(path).await?;
            file.seek(std::io::SeekFrom::Start(offset)).await?;
            let mut data = vec![0; chunk_bytes(principal).min((size - offset) as usize)];
            file.read_exact(&mut data).await?;
            Ok(
                json!({"data":encode_base64(&data),"offset":offset,"nextOffset":offset+data.len() as u64,"size":size,"sha256":t["sha256"]}),
            )
        }
        "transfer_write" => {
            anyhow::ensure!(t["direction"] == "upload" && t["complete"] != true, "Transfer is immutable.");
            let encoded = a["data"].as_str().unwrap();
            let bytes = decode_base64(encoded)?;
            anyhow::ensure!(
                !bytes.is_empty() && bytes.len() <= chunk_bytes(principal) && encode_base64(&bytes) == encoded,
                "Invalid base64 block."
            );
            let offset = a["offset"].as_u64().unwrap();
            let size = t["size"].as_u64().unwrap();
            let mut file = tokio::fs::OpenOptions::new().read(true).write(true).open(path).await?;
            let length = file.metadata().await?.len();
            anyhow::ensure!(offset <= length && offset + bytes.len() as u64 <= size, "Invalid block offset or size.");
            file.seek(std::io::SeekFrom::Start(offset)).await?;
            if offset < length {
                anyhow::ensure!(offset + bytes.len() as u64 <= length, "Retry overlaps the upload head.");
                let mut previous = vec![0; bytes.len()];
                file.read_exact(&mut previous).await?;
                anyhow::ensure!(previous == bytes, "Retry does not match the stored block.");
            } else {
                file.write_all(&bytes).await?;
                file.sync_data().await?;
            }
            Ok(json!({"nextOffset":file.metadata().await?.len()}))
        }
        "transfer_complete" => {
            anyhow::ensure!(t["direction"] == "upload", "Not an upload.");
            let (size, sha256) = tokio::task::spawn_blocking(move || crate::copies::checksum_file(&path)).await??;
            complete_upload(state, id, t, size, sha256)
        }
        _ => anyhow::bail!("Unknown transfer tool."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREVIOUS_SCHEMA: &str = "
        CREATE TABLE transfers(id TEXT PRIMARY KEY, principal TEXT NOT NULL, body TEXT NOT NULL, expires INTEGER NOT NULL);
        CREATE TABLE file_receipts(transfer_id TEXT PRIMARY KEY, principal TEXT NOT NULL, request_hash TEXT NOT NULL, body TEXT NOT NULL);";

    #[tokio::test]
    async fn admission_upgrades_legacy_transfers_and_preserves_receipts() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-transfer-upgrade-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let legacy = rusqlite::Connection::open(root.join("transfers.sqlite"))?;
        legacy.execute_batch(PREVIOUS_SCHEMA)?;
        let id = Uuid::new_v4().to_string();
        let owner = "runtime:app:user";
        legacy.execute("INSERT INTO transfers VALUES(?1,?2,'{}',?3)", params![id, owner, now_ms() + 60_000])?;
        legacy.execute("INSERT INTO file_receipts VALUES('done',?1,'direct','{}')", [owner])?;
        drop(legacy);
        database::migrate(&root)?;
        let state = AppState::for_test(&root);
        let upload = json!({"directUpload":true,"size":1});
        new_transfer(&state, owner, upload.clone()).await?;
        let refusal = new_transfer(&state, owner, upload.clone()).await.unwrap_err();
        assert!(refusal.to_string().contains("Too many active transfers"));
        assert!(matches!(direct_upload(&state, owner, "done").await?, Some(DirectUpload::Receipt(_))));
        database::transaction(&state, |tx| {
            tx.execute_batch("DROP INDEX transfers_principal")?;
            Ok(())
        })
        .await?;
        let refusal = new_transfer(&state, owner, upload).await.unwrap_err();
        assert!(refusal.to_string().contains("Too many active transfers"));
        database::read(&state, move |db| {
            assert_eq!(
                db.query_row(
                    "SELECT id FROM transfers INDEXED BY transfers_expires ORDER BY expires LIMIT 1",
                    [],
                    |row| row.get::<_, String>(0)
                )?,
                id
            );
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM transfers INDEXED BY transfers_principal WHERE principal=?1",
                    [owner],
                    |row| row.get::<_, usize>(0)
                )?,
                2
            );
            Ok(())
        })
        .await?;
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[test]
    fn quota_ranges_match_exact_deployment_and_visitor_prefixes() -> Result<()> {
        let db = rusqlite::Connection::open_in_memory()?;
        ensure_schema(&db)?;
        db.execute_batch(ADMISSION_INDEXES)?;
        let principals = [
            "admin:a",
            "owner:b",
            "runtime",
            "runtime;",
            "z",
            "Runtime:d1:user",
            "runtime:d1:alice",
            "runtime:d1:anon",
            "runtime:d1:anon;",
            "runtime:d1:Álvaro",
            "runtime:d1:anon:127.0.0.1",
            "runtime:d1:anon:::1",
            "runtime:d10:anon:127.0.0.1",
            "runtime:D1:alice",
            "runtime:d1;:bob",
            "runtime:d1%:user",
            "runtime:d1_:user",
        ];
        for principal in principals {
            db.execute("INSERT INTO transfers VALUES(?1,?1,'{}',100)", [principal])?;
        }
        assert_eq!(pool_usage(&db, "owner:b")?, (6, MAX_ADMIN_TRANSFERS));
        assert_eq!(pool_usage(&db, "runtime:d1:alice")?, (4, MAX_DEPLOYMENT_TRANSFERS));
        assert_eq!(pool_usage(&db, "runtime:d1:anon:::1")?, (2, MAX_VISITOR_TRANSFERS));
        assert_eq!(pool_usage(&db, "runtime:d10:alice")?, (0, MAX_DEPLOYMENT_TRANSFERS));
        assert_eq!(pool_usage(&db, "runtime:d1_:user")?, (1, MAX_DEPLOYMENT_TRANSFERS));
        Ok(())
    }

    #[test]
    #[ignore = "manual benchmark, run with --release and --nocapture"]
    fn bench_transfer_admission() -> Result<()> {
        use std::time::Instant;
        fn median(mut work: impl FnMut() -> Result<()>) -> Result<u128> {
            work()?;
            let mut timings = Vec::new();
            for _ in 0..51 {
                let start = Instant::now();
                work()?;
                timings.push(start.elapsed().as_nanos());
            }
            timings.sort_unstable();
            Ok(timings[timings.len() / 2])
        }

        let db = rusqlite::Connection::open_in_memory()?;
        ensure_schema(&db)?;
        db.execute_batch(ADMISSION_INDEXES)?;
        for sql in [EXPIRED, PRINCIPAL_COUNT, ADMIN_COUNT, VISITOR_COUNT, USER_COUNT] {
            let mut statement = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let args = vec![""; statement.parameter_count()];
            let plan = statement
                .query_map(rusqlite::params_from_iter(args), |row| row.get::<_, String>(3))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            eprintln!("{sql} -> {plan:?}");
            assert!(plan.iter().any(|step| step.contains("SEARCH transfers")));
            assert!(!plan.iter().any(|step| step.contains("SCAN transfers")));
        }

        let root = std::env::temp_dir().join(format!("konae-bench-transfers-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        for (storage, rows) in [("memory", 10), ("memory", 10_000), ("WAL FULL", 10), ("WAL FULL", 10_000)] {
            let db = if storage == "memory" {
                rusqlite::Connection::open_in_memory()?
            } else {
                let db = rusqlite::Connection::open(root.join(format!("{rows}.sqlite")))?;
                db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")?;
                db
            };
            db.execute_batch(PREVIOUS_SCHEMA)?;
            db.execute(
                "WITH RECURSIVE seq(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM seq WHERE i+1<?1)
                 INSERT INTO transfers SELECT i, 'runtime:app'||(i/10)||':user-'||(i%10), '{}', 100 FROM seq",
                [rows],
            )?;
            let principal = "runtime:app0:user-1";
            for indexed in [false, true] {
                if indexed {
                    let start = Instant::now();
                    let tx = db.unchecked_transaction()?;
                    tx.execute_batch(ADMISSION_INDEXES)?;
                    tx.commit()?;
                    eprintln!("{storage}, {rows} rows, creating both indexes took {:?}", start.elapsed());
                }
                let reads = median(|| {
                    assert!(!db.prepare(EXPIRED)?.exists([1])?);
                    let count: usize = db.query_row(PRINCIPAL_COUNT, [principal], |row| row.get(0))?;
                    let total = if indexed {
                        pool_usage(&db, principal)?.0
                    } else {
                        db.query_row(
                            "SELECT COUNT(*) FROM transfers WHERE substr(principal,1,length(?1))=?1
                               AND (?2 IS NULL OR substr(principal,1,length(?2))<>?2)",
                            ["runtime:app0:", "runtime:app0:anon:"],
                            |row| row.get(0),
                        )?
                    };
                    assert_eq!((count, total), (1, 10));
                    Ok(())
                })?;
                let writes = median(|| {
                    let tx = rusqlite::Transaction::new_unchecked(&db, rusqlite::TransactionBehavior::Immediate)?;
                    ensure_schema(&tx)?;
                    if indexed {
                        tx.execute_batch(ADMISSION_INDEXES)?;
                    }
                    tx.execute("INSERT INTO transfers VALUES('new',?1,'{}',101)", [principal])?;
                    tx.commit()?;
                    db.execute("DELETE FROM transfers WHERE id='new'", [])?;
                    Ok(())
                })?;
                eprintln!(
                    "{storage}, {rows} rows, indexed={indexed}, median expiry and quota reads {reads} ns, schema check plus insert and delete {writes} ns"
                );
            }
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn a_download_publishes_only_complete_payloads_and_cleans_up_a_failed_insert() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-transfer-download-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&root).await?;
        let state = AppState::for_test(&root);
        let principal = "owner:alice";
        let bytes = b"completed payload";
        let body = json!({"size":bytes.len(),"sha256":digest(bytes)});
        let missing = root.join("missing");
        assert!(publish_download(&state, principal, body, &missing).await.is_err());

        let db = store(&state)?;
        let count = || db.query_row("SELECT count(*) FROM transfers", [], |row| row.get::<_, usize>(0));
        assert_eq!(count()?, 0);
        db.execute_batch(
            "CREATE TRIGGER reject_download BEFORE INSERT ON transfers BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
        )?;
        assert!(download(&state, principal, bytes, None).await.is_err());
        assert_eq!(count()?, 0);
        assert!(std::fs::read_dir(root.join("transfers"))?.next().is_none());

        db.execute_batch("DROP TRIGGER reject_download")?;
        let download = download_body(&state, principal, Body::from(bytes.as_slice())).await?;
        let id = download["transferId"].as_str().unwrap();
        let completed = transfer(&state, principal, &json!({"transferId":id}))?;
        assert_eq!(completed["complete"], true);
        assert_eq!(completed["sha256"], digest(bytes));
        assert_eq!(std::fs::read(transfer_path(&state, id)?)?, bytes);
        assert_eq!(std::fs::read_dir(root.join("transfers"))?.count(), 1);
        drop(db);
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn owner_cancel_keeps_retry_state_when_unlink_fails_and_isolated_for_other_principals() {
        let root = std::env::temp_dir().join(format!("konae-transfer-cancel-{}", Uuid::new_v4()));
        let (state, _) = crate::tests::login_test_state(&root, "public").await;
        let begun = new_transfer(
            &state,
            "owner:alice",
            json!({"direction":"upload","size":1,"sha256":"00","complete":false,"projectId":"app_a"}),
        )
        .await
        .unwrap();
        let id = begun["transferId"].as_str().unwrap();
        let path = transfer_path(&state, id).unwrap();

        tokio::fs::remove_file(&path).await.unwrap();
        tokio::fs::create_dir(&path).await.unwrap();
        let failed = transfer_call(&state, "owner:alice", "transfer_cancel", &json!({"transferId":id}), false)
            .await
            .unwrap_err();
        assert!(!failed.to_string().is_empty(), "{failed}");
        assert!(owned_transfer(&state, "owner:alice", &json!({"transferId":id})).unwrap().is_some());

        transfer_call(&state, "owner:bob", "transfer_cancel", &json!({"transferId":id}), false).await.unwrap();
        assert!(tokio::fs::metadata(&path).await.unwrap().is_dir());
        assert!(owned_transfer(&state, "owner:alice", &json!({"transferId":id})).unwrap().is_some());

        tokio::fs::remove_dir(&path).await.unwrap();
        transfer_call(&state, "owner:alice", "transfer_cancel", &json!({"transferId":id}), false).await.unwrap();
        assert!(owned_transfer(&state, "owner:alice", &json!({"transferId":id})).unwrap().is_none());
        transfer_call(&state, "owner:alice", "transfer_cancel", &json!({"transferId":id}), false).await.unwrap();
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn one_body_completes_an_upload_and_a_wrong_one_leaves_it_open() {
        let root = std::env::temp_dir().join(format!("konae-transfer-body-{}", Uuid::new_v4()));
        let (state, _) = crate::tests::login_test_state(&root, "public").await;
        let bytes = vec![7u8; 3 * CHUNK + 5];
        let sha256 = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&bytes));
        let alice = "runtime:d1:alice";
        let begun =
            transfer_call(&state, alice, "transfer_begin", &json!({"size": bytes.len(), "sha256": sha256}), true)
                .await
                .unwrap();
        let id = begun["transferId"].as_str().unwrap();
        let send = |principal: &'static str, body: Vec<u8>| receive_body(&state, principal, id, Body::from(body));
        let stranger = send("runtime:d1:bob", bytes.clone()).await.unwrap_err().to_string();
        assert_eq!(stranger, "Transfer not found or expired.");
        let longer = send(alice, [bytes.clone(), vec![1]].concat()).await.unwrap_err().to_string();
        assert_eq!(longer, "Upload size or SHA-256 mismatch.");
        let shorter = send(alice, bytes[..CHUNK].to_vec()).await.unwrap_err().to_string();
        assert_eq!(shorter, "Upload size or SHA-256 mismatch.");
        let mut changed = bytes.clone();
        changed[CHUNK] = 8;
        assert_eq!(send(alice, changed).await.unwrap_err().to_string(), "Upload size or SHA-256 mismatch.");
        // The retry starts over, so the earlier bytes leave nothing behind.
        let frames: Vec<_> = bytes
            .chunks(CHUNK / 3)
            .map(|chunk| Ok::<_, std::io::Error>(axum::body::Bytes::copy_from_slice(chunk)))
            .collect();
        let done =
            receive_body(&state, alice, id, Body::from_stream(futures_util::stream::iter(frames))).await.unwrap();
        assert_eq!(done["complete"], true);
        assert_eq!(tokio::fs::read(transfer_path(&state, id).unwrap()).await.unwrap(), bytes);
        assert_eq!(send(alice, bytes.clone()).await.unwrap_err().to_string(), "Transfer is immutable.");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn expired_receipts_and_app_oauth_grants_are_deleted() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-receipts-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let state = AppState::for_test(&root);
        {
            let old = rusqlite::Connection::open(root.join(TRANSFERS_DATABASE))?;
            old.execute_batch(PREVIOUS_SCHEMA)?;
            old.execute_batch(
                "INSERT INTO file_receipts VALUES('previous','runtime:app:ana','direct','{}');
                 CREATE TABLE app_oauth_codes(code_hash TEXT, expires_at INTEGER);
                 CREATE TABLE app_oauth_tokens(token_hash TEXT, expires_at INTEGER);
                 INSERT INTO app_oauth_codes VALUES('old',1),('live',9999999999);
                 INSERT INTO app_oauth_tokens VALUES('old',1),('live',9999999999);",
            )?;
        }
        cleanup_receipts(&state).await?;
        confirm_direct(&state, "runtime:app:ana", "new", &json!({})).await?;
        let names =
            |sql: &str| -> Result<Vec<String>> { Ok(crate::query_rows(&*store(&state)?, sql, [], |row| row.get(0))?) };
        assert_eq!(
            names("SELECT code_hash FROM app_oauth_codes UNION ALL SELECT token_hash FROM app_oauth_tokens")?,
            ["live", "live"]
        );
        assert_eq!(names("SELECT transfer_id FROM file_receipts ORDER BY transfer_id")?, ["new", "previous"]);
        store(&state)?.execute("UPDATE file_receipts SET created=1 WHERE transfer_id='previous'", [])?;
        cleanup_receipts(&state).await?;
        assert_eq!(names("SELECT transfer_id FROM file_receipts")?, ["new"]);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn only_one_concurrent_body_can_complete_a_transfer() {
        let root = std::env::temp_dir().join(format!("konae-transfer-race-{}", Uuid::new_v4()));
        let (state, _) = crate::tests::login_test_state(&root, "public").await;
        let principal = "owner:alice";
        let bytes = b"file";
        let sha256 = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(bytes));
        let upload =
            transfer_call(&state, principal, "transfer_begin", &json!({"size": bytes.len(), "sha256": sha256}), false)
                .await
                .unwrap();
        let id = upload["transferId"].as_str().unwrap();
        let (receiving, receive_started) = tokio::sync::oneshot::channel();
        let (finish_body, body_released) = tokio::sync::oneshot::channel();
        let body = Body::from_stream(futures_util::stream::once(async move {
            receiving.send(()).unwrap();
            body_released.await.unwrap();
            Ok::<_, std::io::Error>(axum::body::Bytes::from_static(bytes))
        }));

        let (first, second) = tokio::join!(receive_body(&state, principal, id, body), async {
            receive_started.await.unwrap();
            let mut second = std::pin::pin!(receive_body(&state, principal, id, Body::from(bytes.as_slice())));
            let attempt = std::future::poll_fn(|context| std::task::Poll::Ready(second.as_mut().poll(context))).await;
            assert!(attempt.is_pending());
            finish_body.send(()).unwrap();
            second.await
        });

        assert_eq!(first.unwrap()["complete"], true);
        assert_eq!(second.unwrap_err().to_string(), "Transfer is immutable.");
        assert_eq!(tokio::fs::read(transfer_path(&state, id).unwrap()).await.unwrap(), bytes);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn direct_receipt_survives_a_legacy_transfer_and_is_scoped_to_its_owner() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-direct-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&root).await?;
        let state = AppState::for_test(&root);
        let owner = "runtime:app-a:user";
        let upload = new_transfer(&state, owner, json!({"directUpload": true, "size": 1})).await?;
        assert!(!root.join("transfers").exists());
        let id = upload["transferId"].as_str().unwrap();
        store(&state)?.execute("DROP TABLE file_receipts", [])?;
        assert!(matches!(direct_upload(&state, owner, id).await?, Some(DirectUpload::Pending(_))));
        let result = json!({"id": id});
        confirm_direct(&state, owner, id, &result).await?;
        assert!(matches!(direct_upload(&state, owner, id).await?, Some(DirectUpload::Receipt(body)) if body == result));
        assert!(direct_upload(&state, "runtime:app-b:user", id).await?.is_none());
        assert!(owned_transfer(&state, owner, &upload)?.is_none());
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn visitors_cannot_hold_the_transfers_signed_in_users_need() {
        let root = std::env::temp_dir().join(format!("konae-visitor-transfers-{}", Uuid::new_v4()));
        let (state, _) = crate::tests::login_test_state(&root, "public").await;
        let begin = |principal: String| {
            let state = state.clone();
            async move { new_transfer(&state, &principal, json!({"direction": "download", "size": 1})).await }
        };
        for client in 0..MAX_VISITOR_TRANSFERS / MAX_RUNTIME_PRINCIPAL_TRANSFERS {
            for _ in 0..MAX_RUNTIME_PRINCIPAL_TRANSFERS {
                begin(format!("runtime:d1:anon:198.51.100.{client}")).await.unwrap();
            }
        }
        let refused = begin("runtime:d1:anon:203.0.113.9".into()).await.unwrap_err().to_string();
        assert!(refused.contains("Too many active transfers"), "{refused}");
        // Signed-in users still have their whole pool.
        for user in 0..MAX_DEPLOYMENT_TRANSFERS / MAX_RUNTIME_PRINCIPAL_TRANSFERS {
            for _ in 0..MAX_RUNTIME_PRINCIPAL_TRANSFERS {
                begin(format!("runtime:d1:user-{user}")).await.unwrap();
            }
        }
        assert!(begin("runtime:d1:user-extra".into()).await.is_err());
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn cleanup_only_removes_expired_unlocked_uploads_in_their_own_directory() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-upload-cleanup-{}", Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let a = crate::layout::files(&root, "a");
        let b = crate::layout::files(&root, "b");
        std::fs::create_dir_all(&a)?;
        std::fs::create_dir_all(&b)?;
        let db = store(&state)?;
        let [first, second, other, locked, live, ordinary] = std::array::from_fn(|_| Uuid::new_v4().to_string());
        for (id, app) in [(&first, "a"), (&second, "a"), (&other, "b"), (&locked, "a"), (&live, "a"), (&ordinary, "a")]
        {
            db.execute(
                "INSERT INTO transfers(id,principal,body,expires) VALUES(?1,?2,?3,?4)",
                params![
                    id,
                    format!("runtime:{app}:{id}"),
                    json!({"directUpload":id != &ordinary}).to_string(),
                    if id == &live { now_ms() + 60_000 } else { 0 }
                ],
            )?;
        }
        std::fs::create_dir_all(root.join("transfers"))?;
        let remove = [
            transfer_path(&state, &first)?,
            transfer_path(&state, &ordinary)?,
            a.join(format!(".{first}.blob.upload-one")),
            a.join(format!(".{first}.blob.upload-retry")),
            a.join(format!(".{second}.blob.upload-one")),
            b.join(format!(".{other}.blob.upload-one")),
        ];
        let keep = [
            transfer_path(&state, &live)?,
            a.join(format!(".{first}.blob")),
            a.join(format!(".{first}0.blob.upload-one")),
            a.join(format!(".{first}.blob.upload")),
            a.join(format!(".{other}.blob.upload-one")),
            b.join(format!(".{first}.blob.upload-one")),
            a.join(format!(".{ordinary}.blob.upload-one")),
            a.join(format!(".{live}.blob.upload-one")),
        ];
        let busy = a.join(format!(".{locked}.blob.upload-one"));
        for path in remove.iter().chain(&keep).chain([&busy]) {
            std::fs::write(path, b"data")?;
        }
        let guard = database_lock(&state, &format!("transfer:{locked}")).await;
        cleanup_transfers(&state).await?;
        assert!(remove.iter().all(|path| !path.exists()));
        assert!(busy.exists());
        let count = || db.query_row("SELECT count(*) FROM transfers", [], |row| row.get::<_, usize>(0));
        assert_eq!(count()?, 2);
        drop(guard);
        cleanup_transfers(&state).await?;
        assert!(!busy.exists());
        assert_eq!(count()?, 1);
        assert!(keep.iter().all(|path| path.exists()));
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "measures cleanup of expired transfers and staged uploads"]
    async fn bench_round5_expired() -> Result<()> {
        for (case, uploads, files) in [("single", 1, 8), ("batch", 32, 1_000)] {
            let root = std::env::temp_dir().join(format!("konae-expired-bench-{}", Uuid::new_v4()));
            let state = AppState::for_test(&root);
            let folder = crate::layout::files(&root, "a");
            std::fs::create_dir_all(&folder)?;
            for i in 0..files {
                std::fs::write(folder.join(format!("{i}.blob")), b"published")?;
            }
            let db = store(&state)?;
            let mut samples = Vec::new();
            for run in 0..36 {
                let tx = db.unchecked_transaction()?;
                for user in 0..uploads {
                    let id = Uuid::new_v4().to_string();
                    tx.execute(
                        "INSERT INTO transfers(id,principal,body,expires) VALUES(?1,?2,?3,0)",
                        params![id, format!("runtime:a:user-{user}"), r#"{"directUpload":true}"#],
                    )?;
                    let path = folder.join(format!(".{id}.blob.upload-{}", Uuid::new_v4()));
                    std::fs::write(path, b"partial")?;
                }
                tx.commit()?;
                let start = std::time::Instant::now();
                cleanup_transfers(&state).await?;
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(std::fs::read_dir(&folder)?.count(), files);
                assert_eq!(db.query_row("SELECT count(*) FROM transfers", [], |r| r.get::<_, usize>(0))?, 0);
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("expired case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
            drop(db);
            std::fs::remove_dir_all(root)?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn restart_reclaims_abandoned_transfers_without_another_request() {
        let root = std::env::temp_dir().join(format!("konae-expiry-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&root).await.unwrap();
        let state = AppState::for_test(&root);
        let user = "runtime:app-a:user";
        let upload = json!({"direction":"upload","size":100,"complete":false});
        let first = new_transfer(&state, user, upload.clone()).await.unwrap();
        let id = first["transferId"].as_str().unwrap();
        let path = transfer_path(&state, id).unwrap();
        let live = new_transfer(&state, user, upload.clone()).await.unwrap();
        assert!(new_transfer(&state, user, upload.clone()).await.is_err());
        store(&state).unwrap().execute("UPDATE transfers SET expires=0 WHERE id=?1", [id]).unwrap();
        drop(state);
        let state = AppState::for_test(&root);
        let guard = start_cleanup(&state);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while path.exists()
                || store(&state)
                    .unwrap()
                    .query_row("SELECT COUNT(*) FROM transfers WHERE id=?1", [id], |r| r.get::<_, usize>(0))
                    .unwrap()
                    > 0
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        drop(guard);
        assert!(transfer_path(&state, live["transferId"].as_str().unwrap()).unwrap().exists());
        new_transfer(&state, user, upload).await.unwrap();
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn app_users_cannot_take_the_transfer_slots_releases_need() {
        let root = std::env::temp_dir().join(format!("konae-quota-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&root).await.unwrap();
        let state = AppState::for_test(&root);
        let body = || json!({"direction":"download","size":1,"sha256":"00","complete":true});
        let per_user = MAX_RUNTIME_PRINCIPAL_TRANSFERS;
        for _ in 0..per_user {
            new_transfer(&state, "runtime:app-a:user-0", body()).await.unwrap();
        }
        assert!(
            new_transfer(&state, "runtime:app-a:user-0", body()).await.is_err(),
            "one app user holds at most {per_user} transfers"
        );
        for user in 1..MAX_DEPLOYMENT_TRANSFERS / per_user {
            for _ in 0..per_user {
                new_transfer(&state, &format!("runtime:app-a:user-{user}"), body()).await.unwrap();
            }
        }
        assert!(new_transfer(&state, "runtime:app-a:another", body()).await.is_err());
        new_transfer(&state, "runtime:app-b:user", body()).await.unwrap();
        let admin = new_transfer(&state, "admin:alice", body()).await.unwrap();
        let runtime = new_transfer(&state, "runtime:app-c:user", body()).await.unwrap();
        let ttl = |t: &Value| t["expiresAt"].as_u64().unwrap() - now_ms();
        assert!(ttl(&runtime) <= RUNTIME_TRANSFER_TTL_MS);
        assert!(ttl(&admin) > RUNTIME_TRANSFER_TTL_MS);
        for _ in 1..MAX_ADMIN_PRINCIPAL_TRANSFERS {
            new_transfer(&state, "admin:alice", body()).await.unwrap();
        }
        assert!(new_transfer(&state, "admin:alice", body()).await.is_err());
        let _ = tokio::fs::remove_dir_all(root).await;
    }
}
