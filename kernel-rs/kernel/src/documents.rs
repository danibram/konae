pub use konae_processing::typst::{
    DEFAULT_TYPST_VERSION, MAX_PDF_BYTES, MAX_RENDER_INPUT_BYTES, RENDER_TIMEOUT, RenderInput,
};

use crate::{
    actions::ActionLock,
    file_store::{Blob, UntilOpened},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    extract::{Path as AxumPath, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use konae_processing::{
    Adapter,
    typst::{LocalTypst, Render, RenderError, RenderedPdf},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;
use std::{path::Path, sync::Arc};
use tokio::io::AsyncReadExt;

const MAX_PENDING_PER_APP: u64 = 1_000;
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS __konae_documents (issue_key TEXT PRIMARY KEY, release TEXT NOT NULL, read_rule_json TEXT NOT NULL, snapshot_json TEXT NOT NULL, template TEXT NOT NULL, resources_json TEXT NOT NULL, typst_version TEXT NOT NULL, state TEXT NOT NULL CHECK(state IN ('pending','rendering','ready','failed','paused')), attempt INTEGER NOT NULL DEFAULT 0, attempt_token TEXT, pdf_blob TEXT, pdf_size INTEGER, error TEXT, created_at INTEGER NOT NULL) WITHOUT ROWID; CREATE INDEX IF NOT EXISTS __konae_documents_pending ON __konae_documents(state,created_at,issue_key);";

pub(crate) type Renderer = Arc<dyn Adapter<Render>>;

pub(crate) fn local_renderer(root: &Path) -> Renderer {
    Arc::new(LocalTypst::new(root.join("transfers").join("documents")))
}

pub struct IssueEffect {
    pub key: String,
    pub release: String,
    pub read_rule_json: String,
    pub input: RenderInput,
    pub created_at: u64,
}

impl crate::execution::TransactionEffect for IssueEffect {
    fn prepare(&self, db: &crate::execution::EffectTransaction<'_>) -> rusqlite::Result<()> {
        ensure_schema(db)?;
        let encode = |error| rusqlite::Error::ToSqlConversionFailure(Box::new(error));
        let snapshot = serde_json::to_string(&self.input.snapshot).map_err(encode)?;
        let resources = serde_json::to_string(&self.input.resources).map_err(encode)?;
        let replay_matches: Option<bool> = db
            .query_row(
                "SELECT release=?2 AND read_rule_json=?3 AND snapshot_json=?4 AND template=?5
                AND resources_json=?6 AND typst_version=?7
             FROM __konae_documents WHERE issue_key=?1",
                params![
                    self.key,
                    self.release,
                    self.read_rule_json,
                    snapshot,
                    self.input.template,
                    resources,
                    self.input.typst_version
                ],
                |row| row.get(0),
            )
            .optional()?;
        match replay_matches {
            Some(true) => return Ok(()),
            Some(false) => {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
                    Some("Document issue key already has different inputs".into()),
                ));
            }
            None => {}
        }
        let pending: u64 = db.query_row(
            "SELECT count(*) FROM __konae_documents WHERE state IN ('pending','rendering','failed')",
            [],
            |row| row.get(0),
        )?;
        if pending >= MAX_PENDING_PER_APP {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
                Some(format!("Documents already has {MAX_PENDING_PER_APP} pending issues for this app.")),
            ));
        }
        let input = serde_json::to_vec(&self.input).map_err(encode)?;
        if input.len() > MAX_RENDER_INPUT_BYTES {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
                Some("Document render input exceeds 2 MiB.".into()),
            ));
        }
        db.execute("INSERT INTO __konae_documents(issue_key,release,read_rule_json,snapshot_json,template,resources_json,typst_version,state,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,'pending',?8)",
            params![self.key, self.release, self.read_rule_json, snapshot, self.input.template,
                resources, self.input.typst_version, self.created_at as i64])?;
        Ok(())
    }
}

pub fn ensure_schema(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(SCHEMA)
}

pub(crate) fn check_snapshot_columns(
    connection: &Connection,
    name: &str,
    action: &crate::ActionDefinition,
) -> Result<()> {
    let Some(issue) = &action.issue else {
        return Ok(());
    };
    let sql = crate::notify::with_returning(&action.statement, &issue.snapshot);
    if connection.prepare(&sql).is_ok_and(|statement| statement.column_count() == issue.snapshot.len()) {
        return Ok(());
    }
    anyhow::bail!(crate::refusal::refuse(
        "documents.snapshot-column-unknown",
        format!(
            "Action {name} names a Documents snapshot column its statement cannot return. Name columns returned by the mutation."
        ),
    ));
}

pub fn routes() -> Router<crate::AppState> {
    Router::new().route("/_konae/documents/{key}", get(download))
}

struct IssuedPdf {
    app: String,
    file: String,
    size: u64,
    _lock: UntilOpened<ActionLock>,
}

fn document_missing() -> Response {
    (StatusCode::NOT_FOUND, "Document not found.").into_response()
}

async fn authorize(state: &crate::AppState, key: String, headers: &HeaderMap) -> Result<IssuedPdf, Response> {
    let deployment_missing = || (StatusCode::NOT_FOUND, "Deployment not found.").into_response();
    let rule_unavailable =
        || (StatusCode::INTERNAL_SERVER_ERROR, "Document access rule is unavailable.").into_response();

    let deployment = crate::deployment_for(state, headers).await.ok_or_else(deployment_missing)?;
    let app_lock = crate::action_lock(state, &deployment.id, "query").await;
    let deployment = crate::deployment_by_id(state, &deployment.id).await.ok_or_else(deployment_missing)?;
    crate::modules::require_on(&deployment.modules, "documents")
        .map_err(|refused| (StatusCode::FORBIDDEN, refused.message).into_response())?;
    let actor = crate::authenticate_deployment(state, &deployment, headers)
        .await?
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, "Sign in to read this document.").into_response())?;

    let database = crate::layout::database(&state.data_root, &deployment.id);
    let query_key = key.clone();
    let lock = app_lock.clone();
    let record = tokio::task::spawn_blocking(move || -> Result<Option<(String, String, String, i64)>> {
        let _lock = lock;
        let db = Connection::open(database)?;
        if !table_exists(&db)? {
            return Ok(None);
        }
        let row = db.query_row(
            "SELECT release,read_rule_json,pdf_blob,pdf_size FROM __konae_documents WHERE issue_key=?1 AND state='ready'",
            [query_key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).optional()?;
        Ok(row) }).await;
    let (_, stored_rule, file, size) = record
        .map_err(anyhow::Error::from)
        .flatten()
        .map_err(|failure| document_unreadable(&deployment.id, &failure))?
        .filter(|(release, _, _, _)| !release.is_empty())
        .ok_or_else(document_missing)?;
    let rule = serde_json::from_str::<crate::ActionDefinition>(&stored_rule)
        .ok()
        .filter(|rule| rule.kind == "query" && rule.access == "authenticated")
        .ok_or_else(rule_unavailable)?;
    let params = crate::resolve_bindings(&rule, &serde_json::json!({"issueKey": key}), Some(&actor.user_id))
        .map_err(|_| rule_unavailable())?;
    let permit =
        state.guards.statement_permit(&deployment.id).await.map_err(crate::integrations::http::rate_limited)?;
    let answer = app_lock
        .run_sql(state, &rule, params, permit, crate::actions::SqlExecution::Standard)
        .await
        .map_err(|failure| document_unreadable(&deployment.id, &failure))?
        .answer;
    let allowed = answer.as_array().is_some_and(|rows| !rows.is_empty());
    if !allowed {
        return Err(document_missing());
    }
    let size = u64::try_from(size).map_err(|_| document_missing())?;
    Ok(IssuedPdf { app: deployment.id, file, size, _lock: UntilOpened::hold(state.files.store.as_ref(), app_lock) })
}

impl IssuedPdf {
    async fn open(self, state: &crate::AppState) -> Result<(Blob, Option<String>), Response> {
        let digest = state.app_recovery.confirmed_blob_digest(&self.app, &self.file, self.size).await;
        let blob = state
            .files
            .store
            .get(&self.app, &self.file, None)
            .await
            .map_err(|failure| document_unreadable(&self.app, &failure))?
            .ok_or_else(document_missing)?;
        if blob.length != self.size || blob.length > MAX_PDF_BYTES {
            return Err(
                (StatusCode::INTERNAL_SERVER_ERROR, "Stored document size does not match its record.").into_response()
            );
        }
        Ok((blob, digest.map_err(|_| unverified_document())?))
    }
}

fn document_unreadable(app: &str, failure: &anyhow::Error) -> Response {
    eprintln!("Could not read an issued document of {app}: {failure:#}");
    (StatusCode::SERVICE_UNAVAILABLE, "The document could not be read. Try again.").into_response()
}

fn unverified_document() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, "Could not verify the stored document.").into_response()
}

async fn download(
    State(state): State<crate::AppState>,
    AxumPath(key): AxumPath<String>,
    request: Request,
) -> Result<Response, Response> {
    let (blob, digest) = authorize(&state, key, request.headers()).await?.open(&state).await?;
    let mut bytes = Vec::with_capacity(blob.length as usize);
    if blob.reader.take(MAX_PDF_BYTES + 1).read_to_end(&mut bytes).await.is_err() || bytes.len() as u64 != blob.length {
        return Err((StatusCode::INTERNAL_SERVER_ERROR, "Could not read the stored document.").into_response());
    }
    if digest.is_some_and(|expected| expected != crate::digest(&bytes)) {
        return Err(unverified_document());
    }
    Ok((
        [
            (header::CONTENT_TYPE, "application/pdf"),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"document.pdf\""),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        bytes,
    )
        .into_response())
}

pub fn pending(database: &Path) -> Result<bool> {
    has_job(database, "pending", Some("rendering"))
}

fn has_job(database: &Path, state: &str, other: Option<&str>) -> Result<bool> {
    let Some(db) = crate::app_db::read_optional(database)? else { return Ok(false) };
    if !table_exists(&db)? {
        return db.verified_read(false);
    }
    let pending = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM __konae_documents WHERE state IN (?1,?2))",
        params![state, other],
        |row| row.get(0),
    )?;
    db.verified_read(pending)
}

fn table_exists(db: &Connection) -> rusqlite::Result<bool> {
    crate::exact_table_exists(db, "__konae_documents")
}

pub fn blob_references_in(directory: &Path) -> Result<Vec<(String, u64)>> {
    let database = directory.join("database.sqlite");
    if !crate::app_db::database_entry_present(&database)? {
        return Ok(Vec::new());
    }
    let db = crate::app_recovery::open_database(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .with_context(|| format!("Could not read document references from {}.", database.display()))?;
    blob_references_from_view(&db)
}

pub(crate) fn blob_references_from_view(db: &Connection) -> Result<Vec<(String, u64)>> {
    if !table_exists(db)? {
        return Ok(Vec::new());
    }
    let sql = "SELECT pdf_blob,pdf_size FROM __konae_documents WHERE state='ready' AND pdf_blob IS NOT NULL ORDER BY pdf_blob";
    Ok(crate::query_rows(db, sql, [], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64)))?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FunctionRender {
    template: String,
    snapshot: Value,
    #[serde(default)]
    resources: std::collections::BTreeMap<String, String>,
    name: Option<String>,
}

pub(crate) async fn render_for_function(
    state: &crate::AppState,
    args: Value,
    budget: &konae_functions_executor::Budget,
) -> std::result::Result<crate::files::OpenFile, String> {
    static SLOTS: std::sync::LazyLock<tokio::sync::Semaphore> =
        std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(2));
    let _slot = SLOTS.try_acquire().map_err(|_| "function.document-limit")?;
    let request: FunctionRender = serde_json::from_value(args).map_err(|_| "function.document-input")?;
    let name = request.name.unwrap_or_else(|| "document.pdf".into());
    if !request.snapshot.is_object()
        || name.is_empty()
        || name.chars().count() > 180
        || name.chars().any(|character| character.is_control() || matches!(character, '/' | '\\'))
        || request.resources.keys().any(|key| {
            key.split('/').next().is_some_and(|part| matches!(part, "document.typ" | "typst.log" | "result.pdf"))
        })
    {
        return Err("function.document-input".into());
    }
    let input = RenderInput {
        template: request.template,
        snapshot: request.snapshot,
        resources: request.resources,
        typst_version: DEFAULT_TYPST_VERSION.into(),
    };
    let deadline = tokio::time::Instant::from_std(budget.deadline());
    let pdf = state.documents.execute(input, deadline).await.map_err(|error| match error {
        RenderError::Deadline => "deadline_exceeded",
        RenderError::Failed(_) => "function.document-render-failed",
    })?;
    let blob = crate::file_store::Blob {
        length: pdf.length(),
        reader: pdf.into_reader().await.map_err(|_| "function.document-render-failed")?,
    };
    let id = uuid::Uuid::new_v4().to_string();
    Ok(crate::files::OpenFile::from_blob(id, name, "application/pdf".into(), None, blob))
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct IssueDeclaration {
    pub key: String,
    pub download: String,
    pub snapshot: Vec<String>,
    pub template: String,
    #[serde(default)]
    pub resources: std::collections::BTreeMap<String, String>,
    #[serde(default = "default_typst_version")]
    pub typst_version: String,
}

fn default_typst_version() -> String {
    DEFAULT_TYPST_VERSION.to_owned()
}

#[derive(Clone)]
pub struct MutationContext {
    pub app: String,
    pub release: String,
    pub action: String,
    pub input: Value,
    pub at: u64,
    pub read_rule: String,
}

impl IssueEffect {
    pub fn from_mutation(
        action: &crate::ActionDefinition,
        context: MutationContext,
        ran: &crate::Ran,
    ) -> Result<Option<Self>> {
        let Some(declaration) = &action.issue else {
            return Ok(None);
        };
        if ran.answer["changes"].as_u64().unwrap_or_default() == 0 {
            return Ok(None);
        }
        let key = context
            .input
            .get(&declaration.key)
            .and_then(Value::as_str)
            .context("The document issue key input must be a string.")?
            .to_owned();
        ensure!(
            !key.is_empty()
                && key.len() <= 200
                && key.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte)),
            "Document issue key must contain 1 to 200 URL-safe characters."
        );
        ensure!(ran.rows.len() == 1, "A document issue mutation must change exactly one row.");
        let row = &ran.rows[0];
        let mut snapshot = serde_json::Map::new();
        for column in &declaration.snapshot {
            snapshot.insert(
                column.clone(),
                row.get(column).cloned().context("The document issue snapshot column was not returned.")?,
            );
        }
        Ok(Some(Self {
            key,
            release: context.release,
            read_rule_json: context.read_rule,
            input: RenderInput {
                snapshot: Value::Object(snapshot),
                template: declaration.template.clone(),
                resources: declaration.resources.clone(),
                typst_version: declaration.typst_version.clone(),
            },
            created_at: context.at,
        }))
    }
}

#[derive(Clone)]
struct RenderAttempt {
    key: String,
    number: i64,
    token: String,
}

struct RenderJob {
    attempt: RenderAttempt,
    input: serde_json::Result<RenderInput>,
}

fn stored_input(
    snapshot: &str,
    template: String,
    resources: &str,
    typst_version: String,
) -> serde_json::Result<RenderInput> {
    Ok(RenderInput {
        snapshot: serde_json::from_str(snapshot)?,
        template,
        resources: serde_json::from_str(resources)?,
        typst_version,
    })
}

fn claim_render(db: &Connection) -> rusqlite::Result<Option<RenderJob>> {
    ensure_schema(db)?;
    let tx = db.unchecked_transaction()?;
    let token = uuid::Uuid::new_v4().to_string();
    let job = tx
        .query_row(
            "UPDATE __konae_documents
         SET state='rendering',attempt=attempt+1,attempt_token=?1,error=NULL
         WHERE issue_key=COALESCE(
           (SELECT issue_key FROM (
             SELECT issue_key,created_at FROM __konae_documents WHERE state='pending'
             UNION ALL
             SELECT issue_key,created_at FROM __konae_documents WHERE state='rendering'
             ORDER BY created_at,issue_key LIMIT 1
           )),
           (SELECT issue_key FROM __konae_documents WHERE state='failed'
            ORDER BY attempt,created_at,issue_key LIMIT 1)
         )
         RETURNING issue_key,attempt,attempt_token,snapshot_json,template,resources_json,typst_version",
            [token],
            |row| {
                let snapshot: String = row.get("snapshot_json")?;
                let resources: String = row.get("resources_json")?;
                Ok(RenderJob {
                    attempt: RenderAttempt {
                        key: row.get("issue_key")?,
                        number: row.get("attempt")?,
                        token: row.get("attempt_token")?,
                    },
                    input: stored_input(&snapshot, row.get("template")?, &resources, row.get("typst_version")?),
                })
            },
        )
        .optional()?;
    tx.commit()?;
    Ok(job)
}

pub fn complete(
    db: &Connection,
    key: &str,
    attempt: i64,
    token: &str,
    blob: &str,
    size: u64,
) -> rusqlite::Result<bool> {
    let changed = db.execute("UPDATE __konae_documents SET state='ready',pdf_blob=?4,pdf_size=?5,error=NULL WHERE issue_key=?1 AND attempt=?2 AND attempt_token=?3 AND state='rendering'",
        params![key,attempt,token,blob,size as i64])?;
    Ok(changed == 1)
}

impl RenderAttempt {
    fn is_current(&self, db: &Connection) -> rusqlite::Result<bool> {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM __konae_documents WHERE issue_key=?1 AND attempt=?2 AND attempt_token=?3 AND state='rendering')",
            params![self.key, self.number, self.token],
            |row| row.get(0),
        )
    }

    fn complete(&self, db: &Connection, blob: &str, size: u64) -> rusqlite::Result<bool> {
        complete(db, &self.key, self.number, &self.token, blob, size)
    }

    fn fail(&self, db: &Connection, error: &anyhow::Error) -> rusqlite::Result<usize> {
        db.execute(
            "UPDATE __konae_documents SET state='failed',error=?4 WHERE issue_key=?1 AND attempt=?2 AND attempt_token=?3 AND state='rendering'",
            params![self.key, self.number, self.token, format!("{error:#}")],
        )
    }
}

pub(crate) fn check_pending_on_connection(db: &Connection) -> Result<()> {
    if table_exists(db)? {
        let mut query = db.prepare("SELECT snapshot_json,template,resources_json,typst_version FROM __konae_documents WHERE state IN ('pending','rendering','failed')")?;
        let rows = query.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?))
        })?;
        for row in rows {
            let (snapshot, template, resources, version) = row?;
            let input = stored_input(&snapshot, template, &resources, version)?;
            ensure!(
                serde_json::to_vec(&input)?.len() <= MAX_RENDER_INPUT_BYTES,
                "A pending Documents issue exceeds the render input limit."
            );
        }
    }
    Ok(())
}

pub(crate) fn prepare_transfer(_state: &crate::AppState, _app: &str) -> Result<()> {
    Ok(())
}

pub(crate) fn pause_export(database: &Path) -> Result<()> {
    let db = crate::app_recovery::open_read_write(database)?;
    if table_exists(&db)? {
        db.execute("UPDATE __konae_documents SET state='paused' WHERE state IN ('pending','rendering','failed')", [])?;
    }
    Ok(())
}

pub(crate) fn resume_import(database: &Path) -> Result<()> {
    let db = Connection::open(database)?;
    if table_exists(&db)? {
        db.execute("UPDATE __konae_documents SET state='pending' WHERE state='paused'", [])?;
    }
    Ok(())
}

pub(crate) fn spawn_worker(state: crate::AppState) {
    use crate::execution::{AppTimers, WorkResource};
    use std::time::Instant;
    use tokio::task::JoinSet;

    const RESOURCE: WorkResource = WorkResource::Documents;

    tokio::spawn(async move {
        let mut timers = AppTimers::default();
        let mut renders = JoinSet::new();
        use crate::installation::app_wakes;
        if !matches!(app_wakes::recover_timers(&state, RESOURCE, &mut timers).await, Ok(true)) {
            match app_wakes::deadlines(&state, RESOURCE).await {
                Ok(entries) => {
                    for (app, at) in entries {
                        timers.schedule(app, app_wakes::instant(at));
                    }
                }
                Err(error) => eprintln!("Could not restore pending document timers: {error:#}"),
            }
            let mut apps = crate::deployments::deployment_ids(&state).await;
            let after = match app_wakes::backfill_after(&state, RESOURCE).await {
                Ok(after) => after,
                Err(error) => {
                    eprintln!("Could not read document backfill progress: {error:#}");
                    None
                }
            };
            let mut failed = false;
            for batch in app_wakes::backfill_batches(&mut apps, after.as_deref()) {
                for app in batch {
                    let _app_handle = match state.open_app(app).await {
                        Ok(handle) => handle,
                        Err(error) => {
                            failed = true;
                            eprintln!("Could not open app {app} to backfill document deadlines: {error:#}");
                            state.dispatcher.wake(RESOURCE, app);
                            break;
                        }
                    };
                    if let Err(error) = state.app_recovery.allow_store_change(app, "backfill document deadlines") {
                        failed = true;
                        eprintln!("Document deadline backfill for {app} was refused: {error:#}");
                        state.dispatcher.wake(RESOURCE, app);
                        break;
                    }
                    match render_deadline_held(&state, app).await {
                        Ok(deadline) => {
                            if let Err(error) = app_wakes::record_backfill(&state, RESOURCE, app, deadline).await {
                                failed = true;
                                eprintln!("Could not save document deadline for {app}: {error:#}");
                                state.dispatcher.wake(RESOURCE, app);
                                break;
                            }
                            if let Some(at) = deadline {
                                timers.schedule(app.clone(), app_wakes::instant(at));
                            }
                        }
                        Err(error) => {
                            failed = true;
                            eprintln!("Could not recover document deadlines for {app}: {error:#}");
                            state.dispatcher.wake(RESOURCE, app);
                            break;
                        }
                    }
                }
                if failed {
                    break;
                }
                tokio::task::yield_now().await;
            }
            if !failed && let Err(error) = app_wakes::finish_migration(&state, RESOURCE).await {
                eprintln!("Could not finish migrating document deadlines: {error:#}");
            }
        }
        loop {
            tokio::select! {
                turn = state.dispatcher.next_due_turn(RESOURCE, &mut timers) => {
                    let state = state.clone();
                    renders.spawn(async move {
                        let result = run_one(&state, turn.app()).await;
                        (turn, result) });
                }
                Some(finished) = renders.join_next(), if !renders.is_empty() => {
                    match finished {
                        Ok((turn, result)) => {
                            let app = turn.app();
                            match result {
                                Ok(true) => state.dispatcher.wake(RESOURCE, app),
                                Ok(false) => match render_deadline(&state, app).await {
                                    Ok(Some(at)) => timers.schedule(app.to_owned(), app_wakes::instant(at)),
                                    Ok(None) => timers.remove(app),
                                    Err(error) => {
                                        eprintln!("Could not reconcile document deadline for {app}: {error:#}");
                                        timers.schedule_retry(app.to_owned(), Instant::now());
                                    }
                                },
                                Err(error) => {
                                    eprintln!("Documents worker failed for {app}: {error:#}");
                                    timers.schedule_retry(app.to_owned(), Instant::now());
                                }
                            }
                        }
                        Err(error) => eprintln!("Documents worker task failed: {error}"),
                    }
                }
            }
        }
    });
}

async fn render_deadline(state: &crate::AppState, app: &str) -> Result<Option<i64>> {
    let _app_handle = state.open_app(app).await?;
    render_deadline_held(state, app).await
}

async fn render_deadline_held(state: &crate::AppState, app: &str) -> Result<Option<i64>> {
    if !crate::deployments::deployment_exists(state, app).await {
        return Ok(None);
    }
    let _operation = state.copies.operations.read().await;
    crate::installation::app_wakes::reconcile(state, crate::execution::WorkResource::Documents, app, async || {
        let path = crate::layout::database(&state.data_root, app);
        let paused = crate::maintenance::pause(&state.data_root, app).is_some();
        let pending = tokio::task::spawn_blocking(move || -> Result<bool> {
            Ok(pending(&path)? || has_job(&path, "failed", None)?)
        })
        .await??;
        Ok(pending.then(|| crate::now_ms() as i64 + if paused { 60_000 } else { 0 }))
    })
    .await
}

async fn run_one(state: &crate::AppState, app: &str) -> Result<bool> {
    let _app_handle = state.open_app(app).await?;
    state.app_recovery.ensure_available(app)?;
    let database = crate::layout::database(&state.data_root, app);
    let job = {
        let _operation = state.copies.operations.read().await;
        let _lock = crate::database_lock(state, app).await;
        if !database.is_file()
            || crate::maintenance::pause(&state.data_root, app).is_some()
            || !crate::deployments::deployment_exists(state, app).await
        {
            return Ok(false);
        }
        let database = database.clone();
        tokio::task::spawn_blocking(move || -> Result<_> {
            let db = crate::app_recovery::open_read_write(&database)?;
            if table_exists(&db)? { Ok(claim_render(&db)?) } else { Ok(None) }
        })
        .await??
    };
    let Some(RenderJob { attempt, input }) = job else {
        return Ok(false);
    };
    let deadline = tokio::time::Instant::now() + RENDER_TIMEOUT;
    let rendered = match input {
        Ok(input) => state.documents.execute(input, deadline).await.map_err(anyhow::Error::from),
        Err(damaged) => Err(anyhow::Error::from(damaged).context("The document's saved input is damaged")),
    };
    let _operation = state.copies.operations.read().await;
    let _lock = crate::database_lock(state, app).await;
    if !database.is_file() || crate::maintenance::pause(&state.data_root, app).is_some() {
        return Ok(false);
    }
    let db = crate::app_recovery::open_read_write(&database)?;
    if !table_exists(&db)? || !attempt.is_current(&db)? {
        return Ok(true);
    }
    drop(db);

    let result = match rendered {
        Ok(ref pdf) => store_rendered(state, app, &database, &attempt, pdf).await,
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        state.app_recovery.ensure_available(app)?;
        let db = crate::app_recovery::open_read_write(&database)?;
        attempt.fail(&db, &error)?;
        return Err(error);
    }
    Ok(true)
}

async fn store_rendered(
    state: &crate::AppState,
    app: &str,
    database: &Path,
    attempt: &RenderAttempt,
    pdf: &RenderedPdf,
) -> Result<()> {
    let size = pdf.length();
    let file_limit = MAX_PDF_BYTES.min(state.files.limits.max_file_bytes);
    ensure!(size <= file_limit, "Rendered PDF exceeds the app's {file_limit} per-file limit.");
    let used = crate::modules::blob_bytes(&state.data_root, app)?;
    ensure!(used.saturating_add(size) <= state.files.limits.quota_bytes, "The app's shared file quota is full.");

    let blob = uuid::Uuid::new_v4().to_string();
    state.files.store.put(app, &blob, pdf.path()).await?;
    if state.app_recovery.protects(app) {
        let change = crate::app_recovery::repository::BlobChange {
            new_blob: Some(crate::modules::BlobReference { id: blob.clone(), size, module: "documents".to_owned() }),
            files_index: None,
            staged: crate::app_recovery::repository::Staged::File(&blob, pdf.path()),
        };
        let attempt = attempt.clone();
        let blob = blob.clone();
        return state
            .app_recovery
            .commit_blob_change(&state.data_root, app, state.files.store.as_ref(), change, move |tx| {
                ensure!(attempt.complete(tx, &blob, size)?, "The document render attempt no longer owns this issue.");
                Ok(())
            })
            .await;
    }
    let committed =
        crate::app_recovery::open_read_write(database).and_then(|db| Ok(attempt.complete(&db, &blob, size)?));
    if !matches!(committed, Ok(true)) {
        if let Err(error) = state.files.store.delete(app, &blob).await {
            eprintln!("Could not remove uncommitted document blob {blob} for {app}: {error:#}");
        }
        ensure!(committed?, "The document render attempt no longer owns this issue.");
    }
    Ok(())
}

pub(crate) async fn record_issue(state: &crate::AppState, deployment: &crate::Deployment) {
    state.dispatcher.wake(crate::execution::WorkResource::Documents, deployment.id.clone());
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn effect(total: i64, release: &str) -> IssueEffect {
        IssueEffect {
            key: "invoice-17".into(), release: release.into(),
            read_rule_json: r#"{"kind":"query","access":"authenticated","statement":"SELECT id FROM invoices WHERE id=? AND owner_id=? LIMIT 1","bindings":[{"source":"input","key":"issueKey","type":"string"},{"source":"actor","field":"id"}]}"#.into(),
            input: RenderInput { snapshot: json!({"id":"invoice-17","total":total}),
                template: "#text(issue.id)\n#text(str(issue.total))".into(), resources: Default::default(), typst_version: DEFAULT_TYPST_VERSION.into() },
            created_at: 1,
        }
    }

    #[test]
    fn the_issue_effect_rolls_back_and_keeps_one_immutable_key() {
        let root = std::env::temp_dir().join(format!("konae-documents-tx-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("database.sqlite");
        let db = Connection::open(&path).unwrap();
        assert!(crate::execution::prepare_effect(&db, &effect(1700, "r1")).is_err());
        assert!(!table_exists(&db).unwrap());
        {
            let tx = db.unchecked_transaction().unwrap();
            crate::execution::prepare_effect(&tx, &effect(1700, "r1")).unwrap();
        }
        assert!(!table_exists(&db).unwrap());
        let tx = db.unchecked_transaction().unwrap();
        crate::execution::prepare_effect(&tx, &effect(1700, "r1")).unwrap();
        tx.commit().unwrap();
        let replay = db.unchecked_transaction().unwrap();
        crate::execution::prepare_effect(&replay, &effect(1700, "r1")).unwrap();
        replay.commit().unwrap();
        let conflict = db.unchecked_transaction().unwrap();
        assert!(crate::execution::prepare_effect(&conflict, &effect(1800, "r2")).is_err());
        drop(conflict);
        let (count, snapshot): (i64, String) = db
            .query_row(
                "SELECT COUNT(*),MAX(snapshot_json) FROM __konae_documents WHERE issue_key='invoice-17'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(serde_json::from_str::<Value>(&snapshot).unwrap(), json!({"id":"invoice-17","total":1700}));
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_app_at_capacity_can_replay_existing_issues() {
        use crate::execution::prepare_effect;
        let db = Connection::open_in_memory().unwrap();
        let tx = db.unchecked_transaction().unwrap();
        let first = effect(1700, "r1");
        prepare_effect(&tx, &first).unwrap();
        tx.execute(
            "WITH RECURSIVE queue(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM queue WHERE n+1 < ?1)
             INSERT INTO __konae_documents(issue_key,release,read_rule_json,snapshot_json,template,resources_json,typst_version,state,created_at)
             SELECT 'queued-' || n, release,read_rule_json,snapshot_json,template,resources_json,typst_version,'pending',created_at
             FROM queue, __konae_documents WHERE issue_key = ?2",
            params![MAX_PENDING_PER_APP, first.key],
        ).unwrap();
        prepare_effect(&tx, &first).unwrap();
        let mut next = effect(1700, "r1");
        next.key = "new-issue".into();
        assert!(prepare_effect(&tx, &next).unwrap_err().to_string().contains("1000 pending issues"));
    }

    #[test]
    fn a_server_action_commits_its_snapshot_with_the_row_change() {
        let root = std::env::temp_dir().join(format!("konae-documents-action-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("database.sqlite");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE invoices(id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, total INTEGER NOT NULL, issued INTEGER NOT NULL DEFAULT 0); INSERT INTO invoices VALUES('invoice-17','account-a',1700,0);").unwrap();
        let cases: Vec<Value> = serde_json::from_str(include_str!("documents-cases.json")).unwrap();
        let source = json!({"version":1,"actions":cases[0]["actions"]});
        let program = crate::action_shape::read(&source.to_string()).unwrap();
        let action = &program.actions["documents.issue"];
        let context = || crate::notify::MutationContext {
            app: "app".into(),
            release: "r1".into(),
            action: "documents.issue".into(),
            input: json!({"id":"invoice-17"}),
            account: Some("account-a".into()),
            actor_id: Some("account-a".into()),
            at: 1,
            documents_rule: Some(cases[0]["actions"]["documents.read"].to_string()),
        };
        let first = crate::run_mutation(
            &path,
            action,
            vec![rusqlite::types::Value::Text("invoice-17".into())],
            Some(context()),
        )
        .unwrap();
        assert_eq!(first.answer["changes"], 1);
        let db = Connection::open(&path).unwrap();
        let stored: String = db
            .query_row("SELECT snapshot_json FROM __konae_documents WHERE issue_key='invoice-17'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&stored).unwrap(), json!({"id":"invoice-17","total":1700}));
        db.execute("UPDATE invoices SET total=1800,issued=0 WHERE id='invoice-17'", []).unwrap();
        drop(db);
        assert!(
            crate::run_mutation(
                &path,
                action,
                vec![rusqlite::types::Value::Text("invoice-17".into())],
                Some(context())
            )
            .is_err()
        );
        let db = Connection::open(&path).unwrap();
        let (issued, total, count): (i64, i64, i64) = db
            .query_row(
                "SELECT issued,total,(SELECT COUNT(*) FROM __konae_documents) FROM invoices WHERE id='invoice-17'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (issued, total, count),
            (0, 1800, 1),
            "the conflicting action change rolls back and the old issue stays intact"
        );
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn render_claims_share_one_queue_and_retry_failures_last() {
        let db = Connection::open_in_memory().unwrap();
        ensure_schema(&db).unwrap();
        for (key, state, created) in [
            ("paused", "paused", 0),
            ("ready", "ready", 0),
            ("b", "failed", 1),
            ("a", "failed", 1),
            ("z", "rendering", 2),
            ("d", "rendering", 3),
            ("c", "pending", 3),
            ("f", "pending", 4),
            ("e", "rendering", 4),
        ] {
            db.execute(
                "INSERT INTO __konae_documents(issue_key,release,read_rule_json,snapshot_json,
                 template,resources_json,typst_version,state,created_at)
                 VALUES(?1,'r1','{}','{}','invoice','{}',?2,?3,?4)",
                params![key, DEFAULT_TYPST_VERSION, state, created],
            )
            .unwrap();
        }
        for key in ["z", "c", "d", "e", "f", "a", "b"] {
            let job = claim_render(&db).unwrap().unwrap();
            assert_eq!(job.attempt.key, key);
            assert!(job.attempt.complete(&db, "blob", 1).unwrap());
        }
        assert!(claim_render(&db).unwrap().is_none());
    }

    #[test]
    #[ignore]
    fn bench_round4_renderqueue() {
        const WARMUPS: usize = 5;
        const N: usize = 31;
        for (case, rows, active) in [
            ("small", 8, true),
            ("at_capacity", MAX_PENDING_PER_APP, true),
            ("stress_10000", 10_000, true),
            ("inactive_10000", 10_000, false),
        ] {
            let db = Connection::open_in_memory().unwrap();
            ensure_schema(&db).unwrap();
            db.execute(
                "WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<?1)
                 INSERT INTO __konae_documents(issue_key,release,read_rule_json,snapshot_json,
                 template,resources_json,typst_version,state,created_at)
                 SELECT 'doc-' || i,'r1','{}',json_object('id',i),'invoice','{}',?2,
                   CASE WHEN NOT ?3 THEN CASE i%2 WHEN 0 THEN 'ready' ELSE 'paused' END
                        WHEN i=3 THEN 'rendering'
                        WHEN i%5=1 THEN 'failed'
                        ELSE 'pending' END,i FROM seq",
                params![rows, DEFAULT_TYPST_VERSION, active],
            )
            .unwrap();
            let mut samples = Vec::with_capacity(N);
            let mut last_token = String::new();
            for run in 0..WARMUPS + N {
                let start = std::time::Instant::now();
                let job = claim_render(&db).unwrap();
                let elapsed = start.elapsed().as_nanos();
                if run >= WARMUPS {
                    samples.push(elapsed);
                }
                if active {
                    let job = job.unwrap();
                    assert_eq!(job.attempt.key, "doc-2");
                    assert_eq!(job.input.unwrap().snapshot, json!({"id": 2}));
                    assert_eq!(job.attempt.number, run as i64 + 1);
                    assert_ne!(job.attempt.token, last_token);
                    last_token = job.attempt.token;
                    db.execute("UPDATE __konae_documents SET state='pending' WHERE issue_key='doc-2'", []).unwrap();
                } else {
                    assert!(job.is_none());
                }
            }
            samples.sort_unstable();
            println!(
                "renderqueue case={case} n={N} p50={} p95={} ns",
                samples[N / 2],
                samples[(N * 95).div_ceil(100) - 1]
            );
        }
    }

    #[test]
    fn a_render_that_keeps_failing_does_not_hold_back_another() {
        let db = Connection::open_in_memory().unwrap();
        ensure_schema(&db).unwrap();
        let tx = db.unchecked_transaction().unwrap();
        crate::execution::prepare_effect(&tx, &effect(1700, "r1")).unwrap();
        tx.commit().unwrap();
        db.execute_batch(
            "CREATE TEMP TABLE another AS SELECT * FROM __konae_documents;
             UPDATE another SET issue_key='newer',created_at=created_at+1;
             INSERT INTO __konae_documents SELECT * FROM another;",
        )
        .unwrap();
        let failed = std::iter::repeat_with(|| {
            let attempt = claim_render(&db).unwrap().unwrap().attempt;
            attempt.fail(&db, &anyhow::anyhow!("no fonts")).unwrap();
            attempt.key
        })
        .take(4)
        .collect::<Vec<_>>();
        assert_eq!(failed.iter().filter(|key| *key == "newer").count(), 2, "{failed:?}");
    }

    #[test]
    fn restored_attempt_counters_cannot_authorize_an_old_render() {
        let root = std::env::temp_dir().join(format!("konae-documents-attempt-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let live = root.join("live.sqlite");
        let backup = root.join("backup.sqlite");
        let db = Connection::open(&live).unwrap();
        ensure_schema(&db).unwrap();
        let tx = db.unchecked_transaction().unwrap();
        crate::execution::prepare_effect(&tx, &effect(1700, "r1")).unwrap();
        tx.commit().unwrap();
        drop(db);
        std::fs::copy(&live, &backup).unwrap();
        let old = claim_render(&Connection::open(&live).unwrap()).unwrap().unwrap().attempt;
        std::fs::copy(&backup, &live).unwrap();
        let imported = Connection::open(&live).unwrap();
        resume_import(&live).unwrap();
        let current = claim_render(&imported).unwrap().unwrap().attempt;
        assert_eq!(old.number, current.number, "the restored counter repeats the same number");
        assert_ne!(old.token, current.token, "each claim receives a random token");
        assert!(!old.is_current(&imported).unwrap());
        assert!(!old.complete(&imported, "old-pdf", 10).unwrap());
        assert_eq!(old.fail(&imported, &anyhow::anyhow!("old render failed")).unwrap(), 0);
        assert!(current.is_current(&imported).unwrap());
        let next = claim_render(&imported).unwrap().unwrap().attempt;
        assert_eq!(next.number, current.number + 1);
        assert!(!current.complete(&imported, "previous-pdf", 10).unwrap());
        assert!(next.complete(&imported, "new-pdf", 10).unwrap());
        drop(imported);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_named_query_separates_two_app_accounts() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("documents-cases.json")).unwrap();
        let program =
            crate::action_shape::read(&json!({"version":1,"actions":cases[0]["actions"]}).to_string()).unwrap();
        let rule = &program.actions["documents.read"];
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE invoices(id TEXT, owner_id TEXT); INSERT INTO invoices VALUES('invoice-17','account-a');",
        )
        .unwrap();
        for (actor, expected) in [("account-a", 1), ("account-b", 0)] {
            let params = crate::resolve_bindings(rule, &json!({"issueKey":"invoice-17"}), Some(actor)).unwrap();
            assert_eq!(crate::run_query_on_connection(&db, rule, params).unwrap().len(), expected);
        }
    }

    #[tokio::test]
    async fn typst_renders_a_portable_issue_to_a_pdf() {
        let root = std::env::temp_dir().join(format!("konae-documents-render-{}", uuid::Uuid::new_v4()));
        let renderer = local_renderer(&root);
        if renderer.check().await.is_err() {
            return;
        }
        let input = RenderInput {
            snapshot: json!({"id":"invoice-17","total":1700}),
            template: "#set page(paper: \"a4\")\n#text(issue.id)\n#text(str(issue.total))".into(),
            resources: Default::default(),
            typst_version: DEFAULT_TYPST_VERSION.into(),
        };
        let pdf = renderer.execute(input, tokio::time::Instant::now() + RENDER_TIMEOUT).await.unwrap();
        let path = pdf.path().to_owned();
        let length = pdf.length();
        let mut reader = pdf.into_reader().await.unwrap();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.unwrap();
        assert!(bytes.starts_with(b"%PDF-"));
        assert_eq!(bytes.len() as u64, length);
        assert!(length <= MAX_PDF_BYTES);
        drop(reader);
        assert!(!path.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn package_snapshot_and_import_keep_pdf_bytes_and_pending_render_inputs() {
        let root = std::env::temp_dir().join(format!("konae-documents-package-{}", uuid::Uuid::new_v4()));
        let data = root.join("apps/app/data");
        let snapshot = root.join("snapshot");
        let imported = root.join("imported/apps/app/data");
        std::fs::create_dir_all(data.join("files")).unwrap();
        std::fs::write(data.join("files/index.json"), b"[]").unwrap();
        let pdf = b"%PDF-1.7\nportable-document\n%%EOF\n";
        let source = root.join("source.pdf");
        std::fs::write(&source, pdf).unwrap();
        let blob = uuid::Uuid::new_v4().to_string();
        let store: std::sync::Arc<dyn crate::file_store::FileStore> =
            std::sync::Arc::new(crate::file_store::LocalFolder::new(&root));
        store.put("app", &blob, &source).await.unwrap();
        let db = Connection::open(data.join("database.sqlite")).unwrap();
        let tx = db.unchecked_transaction().unwrap();
        crate::execution::prepare_effect(&tx, &effect(1700, "r1")).unwrap();
        tx.commit().unwrap();
        db.execute(
            "UPDATE __konae_documents SET state='ready',pdf_blob=?1,pdf_size=?2 WHERE issue_key='invoice-17'",
            params![blob, pdf.len() as i64],
        )
        .unwrap();
        db.execute("INSERT INTO __konae_documents(issue_key,release,read_rule_json,snapshot_json,template,resources_json,typst_version,state,created_at) VALUES('pending-issue','r1',?1,'{\"id\":\"pending-issue\"}','#text(issue.id)','{\"fonts/note.txt\":\"portable\"}','0.14.2','pending',2)", [effect(0,"r1").read_rule_json]).unwrap();
        drop(db);
        let mut modules = crate::modules::defaults();
        modules.get_mut("actions").unwrap()["on"] = json!(true);
        modules.get_mut("documents").unwrap()["on"] = json!(true);
        let snapshot_store = store.clone();
        let snapshot_data = data.clone();
        let snapshot_target = snapshot.clone();
        let parts = tokio::task::spawn_blocking(move || {
            let blobs = crate::file_store::BlockingFiles::new(snapshot_store, "app");
            crate::package::snapshot(&snapshot_data, &snapshot_target, &blobs, &modules)
        })
        .await
        .unwrap()
        .unwrap();
        assert!(parts.iter().any(|(name, _)| *name == "database"));
        assert!(parts.iter().any(|(name, _)| *name == "files"));
        let refs = crate::modules::blob_references_in_data_dir(&snapshot).unwrap();
        assert_eq!(
            refs,
            vec![crate::modules::BlobReference {
                module: "documents".into(),
                id: blob.clone(),
                size: pdf.len() as u64
            }]
        );
        std::fs::create_dir_all(&imported).unwrap();
        std::fs::copy(snapshot.join("database.sqlite"), imported.join("database.sqlite")).unwrap();
        crate::modules::resume_imported_work(&imported.join("database.sqlite"), "app").unwrap();
        let imported_store: std::sync::Arc<dyn crate::file_store::FileStore> =
            std::sync::Arc::new(crate::file_store::LocalFolder::new(&root.join("imported")));
        let import_store = imported_store.clone();
        let archive = snapshot.join("files.tar");
        let destination = imported.join("files");
        tokio::task::spawn_blocking(move || {
            let imported_blobs = crate::file_store::BlockingFiles::new(import_store, "app");
            crate::package::unpack_files_with_references(
                &archive,
                None,
                Some((&destination, &imported_blobs)),
                &Default::default(),
                &refs,
            )
        })
        .await
        .unwrap()
        .unwrap();
        let mut original = store.get("app", &blob, None).await.unwrap().unwrap();
        let mut imported_pdf = imported_store.get("app", &blob, None).await.unwrap().unwrap();
        let mut original_bytes = Vec::new();
        original.reader.read_to_end(&mut original_bytes).await.unwrap();
        let mut imported_bytes = Vec::new();
        imported_pdf.reader.read_to_end(&mut imported_bytes).await.unwrap();
        assert_eq!(original_bytes, pdf);
        assert_eq!(imported_bytes, pdf);
        let imported_db = Connection::open(imported.join("database.sqlite")).unwrap();
        let recovered = claim_render(&imported_db).unwrap().unwrap();
        let input = recovered.input.unwrap();
        assert_eq!(recovered.attempt.key, "pending-issue");
        assert_eq!(input.template, "#text(issue.id)");
        assert_eq!(input.resources["fonts/note.txt"], "portable");
        imported_db
            .execute("UPDATE __konae_documents SET snapshot_json='{' WHERE issue_key='pending-issue'", [])
            .unwrap();
        assert!(claim_render(&imported_db).unwrap().unwrap().input.is_err());
        drop(imported_db);
        std::fs::remove_dir_all(root).unwrap();
    }
}
