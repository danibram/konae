use super::runtime::*;
use super::transfers::{ADMIN_CHUNK, ADMIN_MCP_BODY_BYTES, MAX_TRANSFER, transfer, transfer_call, transfer_path};
use super::*;
use kernel::{CookieSameSite, http_only_cookie};
use rusqlite::params;

mod audit;
pub(crate) use audit::record_audit_on;
mod builds;
mod design;
pub(super) use audit::runtime_sink as runtime_audit;
#[cfg(test)]
use audit::{AUDIT_MAX_ROWS, AUDIT_PRUNE_INTERVAL, audit_partition};

mod catalog;
#[cfg(test)]
use catalog::check_restored_catalog;
pub(super) use catalog::{check_storage_catalog, initialize_store, installation};

#[path = "function_candidate.rs"]
mod function_candidate;
use crate::conversations::{AgentExecution, NothingWritten};
use crate::database::store;
#[cfg(test)]
use crate::projects::release::restore_import_after_release_failure;
#[cfg(test)]
use crate::projects::release::source_revision_refusal;
#[cfg(test)]
use crate::projects::sources::merge_source_delta;
use crate::projects::sources::{ensure_no_component, validate_sources};
use anyhow::Context;

fn admin_body_refused() -> String {
    format!(
        "MCP request exceeds {ADMIN_MCP_BODY_BYTES} bytes. Write a transfer in blocks of at most chunkBytes ({ADMIN_CHUNK} bytes)."
    )
}

pub(super) fn owner_cookie_name(state: &Konae) -> &'static str {
    let mcp_https =
        kernel::runtime::configured_request_origin(state).is_some_and(|origin| origin.starts_with("https://"));
    if state.public_origin.starts_with("https://") || mcp_https {
        "__Host-konae_owner_session"
    } else {
        "konae_owner_session"
    }
}
pub fn routes() -> Router<Konae> {
    Router::new()
        .route("/mcp", post(admin))
        .route("/mcp/server-card", get(server_card))
        .route("/_konae/owner/login", get(owner_page).post(owner_login))
        .route("/_konae/owner/signup", post(owner_signup))
        .route("/_konae/owner/logout", post(owner_logout))
        .route("/_konae/owner/config", get(owner_config))
        .route("/_konae/owner/passkeys", post(owner_passkeys))
        .route("/_konae/owner/session", get(owner_session))
        .route("/_konae/owner/clerk", post(owner_clerk))
}

async fn server_card(State(state): State<Konae>, headers: HeaderMap) -> Response {
    if !super::owners::oauth::on_owner_host(&state, &headers).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let base = kernel::runtime::configured_request_origin(&state).unwrap_or(&state.public_origin).trim_end_matches('/');
    let card = json!({
        "$schema": "https://static.modelcontextprotocol.io/schemas/v1/server-card.schema.json",
        "name": "es.konae/owner",
        "title": "Konae",
        "version": env!("CARGO_PKG_VERSION"),
        "description": "Create, check and publish Konae apps with an owner account.",
        "remotes": [{"type": "streamable-http", "url": format!("{base}/mcp")}]
    });
    (
        [
            (header::CONTENT_TYPE, "application/mcp-server-card+json"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        Json(card),
    )
        .into_response()
}

const TOOLS_ALLOWED_WITHOUT_DEPLOYMENT_WRITES: [&str; 23] = [
    "platform_guide",
    "platform_describe",
    "mail_status",
    "session_inspect",
    "projects_list",
    "project_create",
    "project_inspect",
    "project_sources_read",
    "project_sources_save",
    "project_build",
    "project_build_cancel",
    "project_build_review",
    "project_dependencies_edit",
    "tokens_list",
    "token_create",
    "token_revoke",
    "secrets_list",
    "api_keys_list",
    "project_files_list",
    "usage_summary",
    "signals_read",
    "project_export",
    "release_plan",
];
const OWNER_INITIALIZE_INSTRUCTIONS: &str = "A delegated credential can access only projects that already exist; it cannot create a project. Managed installations accept build jobs through project_build. Run konae init and konae dev, then konae login --browser and konae publish. After a write, read its effect through the door named by platform_guide rules.";

const TOOLS_ALLOWED_DURING_MAINTENANCE: [&str; 3] = ["maintenance_set", "project_delete", "project_import"];
const READ_TOOLS_SUFFIX: [&str; 2] = ["_list", "_read"];

pub(super) fn database_read_operation(operation: &str) -> bool {
    matches!(operation, "inspect" | "browse" | "query" | "list-backups")
}

fn admin_guard(state: &Konae, name: &str, a: &Value, app: Option<&str>) -> Result<()> {
    if TOOLS_ALLOWED_WITHOUT_DEPLOYMENT_WRITES.contains(&name)
        || READ_TOOLS_SUFFIX.iter().any(|suffix| name.ends_with(suffix))
        || (name == "database_execute" && database_read_operation(a["operation"].as_str().unwrap_or("")))
    {
        return Ok(());
    }
    if let Some(message) = super::recovery::hold(&state.data_root) {
        anyhow::bail!(message);
    }
    if TOOLS_ALLOWED_DURING_MAINTENANCE.contains(&name) {
        return Ok(());
    }
    if let Some(message) = app.and_then(|id| super::maintenance::pause(&state.data_root, id)) {
        anyhow::bail!(message);
    }
    Ok(())
}

#[derive(Clone)]
pub(super) struct Owner {
    pub(super) id: String,
    pub(super) display: Option<String>,
    pub(super) scopes: Vec<String>,
    pub(super) projects: Vec<String>,
    pub(super) session: bool,
}

impl Owner {
    fn require_scope(&self, scope: &str) -> Result<()> {
        if !self.scopes.iter().any(|s| s == scope) {
            return Err(NothingWritten::mark(anyhow::anyhow!("Permission denied for {scope}.")));
        }
        Ok(())
    }

    pub(super) fn require(&self, scope: &str, project: Option<&str>) -> Result<()> {
        self.require_scope(scope)?;
        if !self.projects.is_empty() {
            anyhow::ensure!(
                project.is_some_and(|p| self.projects.iter().any(|id| id == p)),
                "Project is outside this token's grants."
            );
        }
        Ok(())
    }
}

pub(super) fn authenticate_owner(state: &Konae, headers: &HeaderMap) -> Result<Option<Owner>> {
    let clerk = super::owners::clerk::ClerkConfig::from_env()?;
    if let Some(token) = bearer(headers) {
        let record: Option<(String, String, String, u64, Option<String>)> = store(state)?
            .query_row(
                "SELECT owner,scopes,projects,expires,audience FROM credentials WHERE hash=?1",
                [digest(token.as_bytes())],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        return record
            .filter(|r| {
                r.3 > now_ms()
                    && r.4.as_ref().is_none_or(|audience| audience == &format!("{}/mcp", origin(state, headers)))
            })
            .map(|r| {
                let allowed = if let Some(config) = &clerk {
                    let db = kernel::installation::database::open_path(state.data_root.join("konae.sqlite"))?;
                    super::owners::clerk::owner_allowed(&db, config, &r.0)?
                } else {
                    super::owners::creator_store(state)?.is_active(&r.0)?
                };
                if !allowed {
                    return Ok(None);
                }
                Ok(Some(Owner {
                    id: r.0,
                    display: None,
                    scopes: serde_json::from_str(&r.1)?,
                    projects: serde_json::from_str(&r.2)?,
                    session: false,
                }))
            })
            .transpose()
            .map(Option::flatten);
    }
    let cookie = cookie_value(headers, owner_cookie_name(state));
    let user = if let Some(config) = &clerk {
        let db = kernel::installation::database::open_path(state.data_root.join("konae.sqlite"))?;
        super::owners::clerk::authenticate(&db, config, cookie.as_deref(), (now_ms() / 1000) as i64)?
    } else {
        super::owners::creator_store(state)?.authenticate(cookie.as_deref())?
    };
    Ok(user.map(|user| Owner {
        id: user.user_id,
        display: Some(if clerk.is_some() { "Google account".to_owned() } else { user.name }),
        scopes: vec![
            "read".into(),
            "write".into(),
            "publish".into(),
            "manage_users".into(),
            "tokens".into(),
            "export_data".into(),
        ],
        projects: vec![],
        session: true,
    }))
}

fn owner_unavailable(failure: &anyhow::Error) -> Response {
    eprintln!("The owner of a request could not be read: {failure:#}");
    error(StatusCode::SERVICE_UNAVAILABLE, "Owner identity is not available.")
}

fn owner_unauthorized(state: &Konae, headers: &HeaderMap) -> Response {
    let refused = unauthorized(state, headers);
    let Some(token) = bearer(headers) else { return refused };
    let record: Option<(u64, Option<String>, Option<String>)> = store(state)
        .and_then(|db| {
            Ok(db
                .query_row(
                    "SELECT expires,audience,client FROM credentials WHERE hash=?1",
                    [digest(token.as_bytes())],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?)
        })
        .ok()
        .flatten();
    let resource = format!("{}/mcp", origin(state, headers));
    let Some((expires, _, client)) = record.filter(|(expires, audience, _)| {
        *expires <= now_ms() && audience.as_ref().is_none_or(|audience| audience == &resource)
    }) else {
        return refused;
    };
    let login = format!("{}{}", origin(state, headers), super::owners::oauth::owner_login_path());
    let when = kernel::notify::format_now(expires);
    let message = if client.is_some() {
        format!(
            "This Konae sign-in expired at {when}. Run konae login --browser for the CLI, or reconnect your MCP client; either opens {login}."
        )
    } else {
        format!(
            "This Konae token expired at {when}. Run konae login for a new CLI credential, reconnect the MCP client, or sign in as the owner at {login}."
        )
    };
    let mut response = error(StatusCode::UNAUTHORIZED, &message);
    if let Some(value) = refused.headers().get(header::WWW_AUTHENTICATE) {
        response.headers_mut().insert(header::WWW_AUTHENTICATE, value.clone());
    }
    response
}

pub(super) fn owned_project(state: &Konae, owner: &Owner, id: &str, scope: &str) -> Result<(Value, u64)> {
    owner.require(scope, Some(id))?;
    let record: Option<(String, u64)> = store(state)?
        .query_row("SELECT body,revision FROM projects WHERE id=?1 AND owner=?2", params![id, owner.id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let (body, revision) = record.ok_or_else(|| anyhow::anyhow!("Project not found or access denied."))?;
    Ok((serde_json::from_str(&body)?, revision))
}

pub(super) const DELETE_NAME_MISMATCH: &str =
    "The name does not match this project. Type the project's name exactly to delete it.";
pub(super) const DELETED_PROJECT_ID: &str =
    "This ID belonged to a deleted project, whose data this installation keeps. Choose another project ID.";

async fn delete_project(state: &Konae, owner: &Owner, id: &str, expected_name: &Value) -> Result<Vec<String>> {
    owner.require("write", Some(id))?;
    let _project_effects = super::conversations::guard_project_deletion(state, &owner.id, id)
        .await
        .map_err(|message| anyhow::anyhow!(message))?;
    let mut project_lock = kernel::AppLock::Project.acquire(state, id, true).await;
    let (project, _) = owned_project(state, owner, id, "write")?;
    let named = &project["name"] == expected_name
        || crate::sources::read_metadata(&state.data_root, id)
            .await?
            .is_some_and(|draft| &draft["name"] == expected_name);
    anyhow::ensure!(named, "{}", DELETE_NAME_MISMATCH);
    let deployment = find_project_deployment(&*state.deployments.read().await, id);
    let app = deployment.as_ref().map_or(id, |app| app.id.as_str());
    let protected = state.kernel.app_recovery.protects(app);
    let stored = kernel::installation::stored_in_bucket(&state.kernel, app)?;
    if protected {
        {
            let _generation = state.copies.generations.read().await;
            state.kernel.mark_app_deleted(app).await?;
        }
        drop(project_lock);
        // Existing handles can still need the project, publication, or serving lock.
        state.kernel.drain_deleted_app(app).await?;
        project_lock = kernel::AppLock::Project.acquire(state, id, true).await;
    }
    let _project_lock = project_lock;
    let _generation = state.copies.generations.read().await;
    // The durable tombstone already excludes this app from a complete cut.
    // Create a local operation record only once cleanup can actually start.
    let pending =
        crate::copies::Pending::begin(&state.data_root, id, "removing the project folder and catalogue entry")?;
    let _publication = kernel::AppLock::Publication.acquire(state, app, true).await;
    let _serve = kernel::AppLock::Serving.acquire(state, app, true).await;
    let published = {
        let mut deployments = state.deployments.write().await;
        let previous_count = deployments.len();
        deployments.retain(|_, deployment| deployment.id != app);
        deployments.len() != previous_count
    };
    let ids = if published || protected || tokio::fs::try_exists(crate::layout::record(&state.data_root, app)).await? {
        vec![app.to_owned()]
    } else {
        Vec::new()
    };
    let trash = state.data_root.join("deleted");
    tokio::fs::create_dir_all(&trash).await?;
    let folder = crate::layout::folder(&state.data_root, id);
    for deployment in &ids {
        let _data = database_lock(state, deployment).await;
        let _identity = database_lock(state, &format!("identity:{deployment}")).await;
        super::domain::forget(state, deployment).await?;
        super::path::forget(state, deployment).await?;
        super::hostname::forget(state, deployment).await?;
        park(&crate::layout::folder(&state.data_root, deployment), &trash, deployment, stored).await?;
    }

    park(&folder, &trash, id, stored).await?;
    let mut db = store(state)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    crate::builds::forget_project(&state.data_root, &owner.id, id)?;
    super::conversations::delete_project_tx(&tx, &owner.id, id, now_ms() as i64)?;
    for (table, column) in [("plans", "project"), ("package_imports", "project")] {
        let present: bool = kernel::exact_table_exists(&tx, table)?;
        if present {
            tx.execute(&format!("DELETE FROM {table} WHERE {column}=?1"), [id])?;
        }
    }
    kernel::installation::keep_deleted_project(&tx, id, app, &owner.id, &project)?;
    kernel::installation::delete_app_records(&tx, app)?;
    if app != id {
        kernel::installation::delete_app_records(&tx, id)?;
    }
    tx.execute("DELETE FROM projects WHERE id=?1", [id])?;
    tx.commit()?;
    pending.finish()?;
    if protected {
        state.kernel.app_recovery.mark_unavailable(app);
    }
    Ok(ids)
}

fn route_secret_reused(state: &Konae, owner: &str, project: &str, value: &str) -> Result<bool> {
    let db = store(state)?;
    let others = kernel::query_rows(
        &db,
        "SELECT id FROM projects WHERE owner = ?1 AND id <> ?2",
        params![owner, project],
        |row| row.get::<_, String>(0),
    )?;
    for other in others {
        if crate::layout::secrets(&state.data_root, &other).is_file()
            && super::http::holds_route_secret(&*super::http::read_secrets(&state.data_root, &other)?, value)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The folder is the only copy of the data unless installation storage confirmed it.
async fn park(folder: &Path, trash: &Path, id: &str, stored: bool) -> Result<()> {
    let parked = trash.join(format!("{id}-{}", Uuid::new_v4().simple()));
    match tokio::fs::rename(folder, &parked).await {
        Ok(()) => {
            if !stored {
                return Ok(());
            }
            if let Err(error_value) = tokio::fs::remove_dir_all(&parked).await {
                eprintln!("Could not remove deleted app {}: {error_value}", parked.display());
            }
            Ok(())
        }
        Err(error_value) if error_value.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error_value) => Err(error_value.into()),
    }
}

pub(super) async fn owned_deployment(state: &Konae, owner: &Owner, id: &str, scope: &str) -> Result<Deployment> {
    let deployment = kernel::deployment_by_id(&state.kernel, id)
        .await
        .ok_or_else(|| anyhow::anyhow!("Deployment not found or access denied."))?;
    owned_project(state, owner, &deployment.project_id, scope)?;
    Ok(deployment)
}

#[derive(Clone, Copy)]
pub(super) enum OwnerToolAccess {
    Authenticated,
    Scope(&'static str),
    Any(&'static [&'static str]),
    ModuleConfiguration,
    BrowserSession,
    BrowserSessionWithScope(&'static str),
}

impl OwnerToolAccess {
    pub(super) fn is_listed_for(self, owner: &Owner) -> bool {
        let has_scope = |scope: &str| owner.scopes.iter().any(|held| held == scope);
        match self {
            Self::Authenticated => true,
            Self::Scope(scope) => has_scope(scope),
            Self::Any(scopes) => scopes.iter().copied().any(has_scope),
            Self::ModuleConfiguration => kernel::modules::switchable_permissions().any(has_scope),
            Self::BrowserSession => owner.session,
            Self::BrowserSessionWithScope(scope) => owner.session && has_scope(scope),
        }
    }
}

type OwnerToolGroup = (OwnerToolAccess, Vec<Value>);

fn owner_tool_catalogue() -> &'static [OwnerToolGroup] {
    static TOOLS: std::sync::LazyLock<Vec<OwnerToolGroup>> = std::sync::LazyLock::new(build_owner_tool_catalogue);
    &TOOLS
}

pub(super) fn admin_tools(owner: &Owner) -> Vec<Value> {
    owner_tool_catalogue()
        .iter()
        .filter(|(access, _)| access.is_listed_for(owner))
        .flat_map(|(_, definitions)| definitions.iter().cloned())
        .collect()
}

pub(super) fn owner_tool(name: &str) -> Option<(OwnerToolAccess, &'static Value)> {
    owner_tool_catalogue().iter().find_map(|(access, definitions)| {
        definitions.iter().find(|tool| tool["name"] == name).map(|tool| (*access, tool))
    })
}

fn sha256() -> Value {
    json!({"type":"string","minLength":64,"maxLength":64})
}

fn build_owner_tool_catalogue() -> Vec<OwnerToolGroup> {
    use OwnerToolAccess::*;
    let text = json!({"type":"string","minLength":1});
    let mut groups = vec![(
        Authenticated,
        vec![
            tool(
                "platform_describe",
                "Read Konae capabilities and local development instructions.",
                json!({}),
                &[],
                true,
            ),
            tool(
                "session_inspect",
                "Read the authenticated owner's grants and a can map of the scopes this credential holds.",
                json!({}),
                &[],
                true,
            ),
            tool(
                "mail_status",
                "Read whether this installation sends email, account email and notices: transport, sender preflight, queue depth, notice counts, last failure and limits. Set refresh to check the sender again.",
                json!({"refresh":{"type":"boolean"}}),
                &[],
                true,
            ),
            tool(
                "platform_guide",
                "Read a guide topic. Start with rules (yardstick, first run, read-back, divergences), then pieces (app declarations and setup for Documents, App MCP, File intake and FTPS). Also design (app styles and accent), credentials, development, actions, sdk, publishing, users, portability and refusals.",
                json!({"topic":{"type":"string","enum":super::guide::TOPICS}}),
                &["topic"],
                true,
            ),
            tool(
                "projects_list",
                "List projects this credential can access. Set includeMetadata to include saved source metadata and deployments for a project list in one call.",
                json!({"includeMetadata":{"type":"boolean"}}),
                &[],
                true,
            ),
            tool(
                "project_inspect",
                "Inspect a project and its deployed revision. Set includeAssets to read the published assets map of relative paths to SHA-256. Set includeSavedCandidate to compute the saved candidate digest for a draft without a recorded digest.",
                json!({"projectId":text,"includeSavedCandidate":{"type":"boolean"},"includeAssets":{"type":"boolean"}}),
                &["projectId"],
                true,
            ),
            tool(
                "release_read",
                "Read the receipt for a specific release plan. It remains readable after another publication. A null receipt means the plan has no confirmed release.",
                json!({"projectId":text,"planId":text}),
                &["projectId", "planId"],
                true,
            ),
            tool(
                "project_sources_read",
                "Download the saved project sources, or cancel a pending source read with cancelRequestId. metadataOnly returns id, name, slug and manifest without creating a source transfer. Pass requestId to make an in-progress download cancelable on page departure.",
                json!({"projectId":text,"metadataOnly":{"type":"boolean"},"requestId":text,"cancelRequestId":text}),
                &["projectId"],
                true,
            ),
            tool(
                "database_execute",
                "Work on the published app's SQLite database. With read permission, inspect lists tables, browse takes input.tableName, and query takes input.sql with one SELECT and a numeric LIMIT from 1 to 1000. Query returns columns and rows up to 2 MiB. Select only the fields needed. General sql and mutations require write permission. To correct fields after owner approval, use update-cell with input.tableName and input.edits containing rowId, columnName, expected and value for each cell. Use query to verify the affected rows before reporting success.",
                json!({"projectId":text,"operation":{"type":"string","enum":["inspect","browse","query","sql","update-cell","insert-row","delete-row","list-backups","create-backup","restore-backup"]},"input":{"type":"object"}}),
                &["projectId", "operation"],
                false,
            ),
        ],
    )];
    groups.push((Scope("write"), vec![
        tool("function_candidate_check", "Check a completed candidate Server Artifact before Apply. The upload must belong to projectId, fit its write grant and match buildFingerprint, the SHA-256 of the exact uploaded bytes. This changes no project or Deployment.", json!({"projectId":text,"transferId":text,"scratchRevision":text,"buildFingerprint":{"type":"string","pattern":"^[0-9a-f]{64}$"}}), &["projectId","transferId","scratchRevision","buildFingerprint"], false),
        tool("project_create", "Register a project and return a template's files, the ones konae init writes: template is tasks, notes (the default), members, form, webhook, digest or gallery, and without a manifest the project takes the template's visibility. Choose designSystem and optional #RRGGBB accent for template files (platform_guide design). Write the files into the folder and keep id, slug and manifest in konae.json. To save the editor's files with it, upload the project JSON without a projectId and pass sourcesTransferId to create the project and its files atomically. Repeating the same initial files is safe; existing saved files cannot be replaced here.", json!({"projectId":text,"name":text,"slug":text,"manifest":{"type":"object"},"sourcesTransferId":text,"designSystem":{"type":"string","enum":["neutral","refugio","linear","pasaje"]},"accent":{"type":"string","pattern":"^#[0-9A-Fa-f]{6}$"},"template":{"type":"string","enum":["tasks","notes","members","form","webhook","digest","gallery"]}}), &["name"], false),
        tool("project_sources_save", "Save project sources if expectedRevision still matches. Upload the full document for compatibility, or { format: \"delta\", metadata: { name, slug, directories, manifest, updatedAt }, files: { changedPath: contents }, encodings, removedPaths } to send changed files only. Base64 files use encodings: { path: \"base64\" }.", json!({"projectId":text,"transferId":text,"expectedRevision":{"type":"integer","minimum":0}}), &["projectId","transferId","expectedRevision"], false),
        tool("project_delete", "Delete a project: it leaves the owner's list and, when it is published, its addresses stop answering at once and are free for another app. No tool can open it again. The installation keeps its stored rows, accounts and uploaded files, which only the operator can reach. name must equal the project's name. Read back with projects_list.", json!({"projectId":text,"name":text}), &["projectId","name"], false),
    ]));
    groups.push((Authenticated, vec![
        project_read_tool("secrets_list", "List a project's signing secrets: each one's name, use and svixKey, which says whether its value decodes as a svix whsec_ key. Values are never returned."),
        project_read_tool("api_keys_list", "List a deployment's API keys without their secrets."),
        tool("project_files_list", "List the files people uploaded to a published app, newest first, with who uploaded each one and who can read it. It returns no contents. uploadedByEmail is null without manage_users. Pass nextCursor back as cursor for the next page.",
            json!({"projectId":{"type":"string","minLength":1},"limit":{"type":"integer","minimum":1,"maximum":kernel::files::OWNER_FILES_PAGE},"cursor":{"type":"string","minLength":1,"maxLength":80}}), &["projectId"], true),
        project_read_tool("domain_read", "Read a deployment's custom domain: the hostname, whether it serves yet, and the TXT record that proves control of it."),
        project_read_tool("path_read", "Read a deployment's path address: whether it is on, its name, whether the owner accepted the shared origin, and the addresses it answers on."),
        project_read_tool("maintenance_read", "Read whether a deployment is in maintenance and since when. installation names a hold of the whole installation that the app's own state cannot lift."),
        project_read_tool("contact_email_read", "Read the app's contact email, where \"notify\": { \"to\": \"owner\" } sends, and ownerNotices, the actions that send there. A contact email of null with ownerNotices listed means those notices are not sent."),
        project_read_tool("modules_read", "Read every module's state and options. Read back module_set with this tool."),
    ]));
    groups.push((ModuleConfiguration, vec![
        tool("module_set", "Turn a module on or off, or change its options. Pass the state returned by modules_read as expected. Read the result back with modules_read.", json!({"projectId":text,"module":text,"on":{"type":"boolean"},"options":{"type":"object"},"expected":{"type":"object"}}), &["projectId", "module"], false),
    ]));
    groups.push((Scope("export_data"), vec![
        tool(
            "project_export",
            "Export the app as its folder: konae.json, app/ and dist/ in the folder download, and a consistent copy of data/ (database, accounts without sessions or links, files, Usage) as one download per component that the manifest lists. Never secrets, owners or the installation's records. Requires export_data.",
            json!({"projectId":text}),
            &["projectId"],
            true,
        ),
    ]));
    groups.push((Authenticated, usage_tools()));
    groups.push((Scope("manage_users"), invitations_tools()));
    groups.push((Scope("manage_users"), vec![
        project_read_tool("ftps_credentials_list", "List this deployment's FTP / FTPS destinations and credentials without passwords."),
        tool("ftps_device_create", "Issue a permanent FTP / FTPS credential for one device destination. The password appears once in this answer. transport names the destination policy; tlsAvailable and plainFtpAvailable name usable transports. Read back with ftps_credentials_list.", json!({"projectId":text,"destination":{"type":"string","minLength":1,"maxLength":100},"label":{"type":"string","minLength":1,"maxLength":80}}), &["projectId","destination","label"], false),
        tool("ftps_device_rotate", "Replace a device FTPS password. The new password appears once in this answer. Read back with ftps_credentials_list.", json!({"projectId":text,"credentialId":{"type":"string","minLength":1,"maxLength":100}}), &["projectId","credentialId"], false),
        tool("ftps_credential_revoke", "Revoke an FTPS credential. Read back with ftps_credentials_list.", json!({"projectId":text,"credentialId":{"type":"string","minLength":1,"maxLength":100}}), &["projectId","credentialId"], false),
    ]));
    groups.push((BrowserSessionWithScope("manage_users"), vec![
        tool(
            "app_user_verify",
            "Verify an app account as its owner without sending email. For a pending user, privately share the one-time setupUrl. Use replaceSetupLink only while needsPassword is true. Read back with app_users_list.",
            json!({"projectId":text,"userId":text,"email":text,"replaceSetupLink":{"type":"boolean"}}),
            &["projectId", "userId", "email"],
            false,
        ),
        tool(
            "app_user_send_verification",
            "Send a link so an unverified app user can choose a password. Active accounts use password recovery. A development mailbox returns the link once. Read verificationId and verified with app_users_list.",
            json!({"projectId":text,"userId":text,"email":text}),
            &["projectId", "userId", "email"],
            false,
        ),
        tool(
            "app_user_enter",
            "Enter a deployment as one of its active app accounts. Returns a link on the app's own address that works once, for two minutes, and signs the browser that opens it in as that account. The owner's audit log records who entered as whom, and Usage and Signals do not count what that session does. Needs manage_users and the owner's own browser session; a delegated token cannot call it.",
            json!({"projectId":text,"userId":text}),
            &["projectId", "userId"],
            false,
        ),
    ]));
    let mut publish_tools = vec![
        tool(
            "secret_set",
            "Set a signing secret an action's http signature names, or, with use call, one a call action signs with or an API key it sends, or, with use google, the app's Google OAuth client as google_client_id and google_client_secret. The value is never returned. Read back with secrets_list, and read Google client state with modules_read.",
            json!({"projectId":text,"name":{"type":"string","minLength":1,"maxLength":64},"value":{"type":"string","minLength":16,"maxLength":512},"use":{"type":"string","enum":["route","call","google"]}}),
            &["projectId", "name", "value"],
            false,
        ),
        tool(
            "secret_delete",
            "Delete a signing secret no published action uses. A Google client secret is refused while Google sign-in is on.",
            json!({"projectId":text,"name":{"type":"string","minLength":1,"maxLength":64}}),
            &["projectId", "name"],
            false,
        ),
        tool(
            "api_keys_create",
            "Issue an API key for one deployment, scoped to named actions with an HTTP route and to file visibilities. The key appears only in this answer.",
            json!({"projectId":text,"name":{"type":"string","minLength":1,"maxLength":80},"actions":{"type":"array","items":{"type":"string","minLength":1,"maxLength":100}},"files":{"type":"array","items":{"type":"string","enum":["public","private"]}}}),
            &["projectId", "name"],
            false,
        ),
        tool(
            "api_keys_revoke",
            "Revoke a deployment's API key by its ID.",
            json!({"projectId":text,"keyId":text}),
            &["projectId", "keyId"],
            false,
        ),
        tool(
            "release_plan",
            "Plan a managed release with projectId, buildRef, candidateDigest, reviewedArtifactDigest and observedSourcesRevision. A legacy release uses an upload. Validate against the source revision this caller read. Existing apps need observedSourcesRevision from project_inspect or project_sources_read. If sources changed, run konae pull --dir <folder> and publish again. Repeating an initial package already applied to this project returns its saved receipt even with the original source revision. transferId is the release JSON; sourcesTransferId is app/ as { files, encodings }. For a managed release attach assets to project_build before review. For a legacy release, to replace assets/, pass assetsTransferId from a completed project transfer with component assets. Send one UTF-8 JSON array of {path,size,sha256,reuse?}, LF, then each file in order as raw bytes. For reuse:true omit its bytes and match project_inspect with includeAssets. Omit assetsTransferId to keep assets. An empty array plus LF clears them. Limit 256 MiB and 50000 files.",
            json!({"projectId":text,"buildRef":text,"candidateDigest":sha256(),"reviewedArtifactDigest":sha256(),
                "transferId":text,"sourcesTransferId":text,"assetsTransferId":text,"observedSourcesRevision":{"type":"integer","minimum":0}}),
            &[],
            false,
        ),
        tool(
            "release_apply",
            "Apply a current release plan. Repeating an applied plan returns its receipt. When the plan's schema change loses data, pass its schema.confirmation as confirmSchema.",
            json!({"planId":text,"confirmSchema":{"type":"string","minLength":64,"maxLength":64}}),
            &["planId"],
            false,
        ),
    ];
    publish_tools.extend(domain_tools());
    publish_tools.extend(path_tools());
    publish_tools.push(tool(
        "project_import",
        "Replace an existing deployment's sources, data or both with those of an exported app folder. It backs up what it replaces first; database_execute list-backups shows it. restore-backup accepts data-only backups for apps with S3 storage protection. Rows are never merged. replace sources or both takes transferId, the release JSON, and may take sourcesTransferId for app/ and artifactTransferId for { version, entrypoint, files, encodings }. Pass assetsTransferId with sources or both to replace assets/. The app keeps its sign-in methods, address, secrets and existing API keys. Only active email accounts without passkey history keep sessions. A private app stays private whatever the release says. A release that takes a public app private changes an Open Signup Policy to Invitation only. When the schema change loses data, the answer is { imported: false, schema } and nothing changed; call again with schema.confirmation as confirmSchema after the owner agrees. Works in maintenance. Requires publish. Read back with project_inspect and database_execute list-backups.",
        json!({"projectId":text,"replace":{"type":"string","enum":["sources","data","both"]},"transferId":text,"sourcesTransferId":text,"artifactTransferId":text,"assetsTransferId":text,"package":{"type":"object"},"confirmSchema":{"type":"string","minLength":64,"maxLength":64}}),
        &["projectId", "replace"],
        false,
    ));
    publish_tools.push(tool(
        "contact_email_set",
        "Set the app's contact email in konae.json, where \"notify\": { \"to\": \"owner\" } sends, or clear it with email null. A publish of an app with none fills it with the owner's email when Konae knows it; an owner who signs in through Clerk sets it here. A later publish keeps it. Pass expected from contact_email_read to refuse a change made since that read. Requires publish. Read back with contact_email_read.",
        json!({"projectId":text,"email":{"type":["string","null"],"maxLength":254},"expected":{"type":["string","null"],"maxLength":254}}),
        &["projectId", "email"],
        false,
    ));
    publish_tools.push(tool(
        "maintenance_set",
        "Put a deployment in maintenance (on true) or take it out (on false). In maintenance the app serves a maintenance page, refuses writes, signups and sign-ins, holds its email, calls and schedule, and refuses every administrative tool that would change it except maintenance_set, project_import and project_delete. Moving an app with no lost write is maintenance, project_export, then an import on the other installation. Pass expected from maintenance_read to refuse a change made since that read. Requires publish. Read back with maintenance_read.",
        json!({"projectId":text,"on":{"type":"boolean"},"expected":{"type":"boolean"}}),
        &["projectId", "on"],
        false,
    ));
    groups.push((Scope("publish"), publish_tools));
    groups.push((BrowserSession, vec![
        tool("tokens_list", "List active delegated credentials without exposing their secrets.", json!({}), &[], true),
        tool("token_create", "Issue a revocable agent credential with selected scopes and project grants.", json!({"scopes":{"type":"array","items":{"type":"string","enum":super::guide::SCOPES},"minItems":1},"projectIds":{"type":"array","items":text},"ttlSeconds":{"type":"integer","minimum":60,"maximum":2592000}}), &["scopes"], false),
        tool("token_revoke", "Revoke an agent credential using its returned ID.", json!({"tokenId":text}), &["tokenId"], false),
    ]));
    groups.extend(builds::definitions());
    groups.push((Authenticated, transfer_tools(false)));
    groups
}

fn domain_tools() -> Vec<Value> {
    vec![
        tool(
            "domain_set",
            "Serve a deployment from a hostname you control as well as its generated one. The first call returns a TXT record, _konae.<hostname>, and the token it must hold; add it at your DNS provider, point the hostname at this installation's proxy, and call domain_set again with the same hostname. The Kernel looks the record up itself and the alias serves once it holds the token. The proxy terminates TLS and must forward Host unchanged. For a passkey app, verification keeps sign-in on the generated address. After testing HTTPS, call domain_set separately with passkeyHost custom to move sign-in. Only passkeys registered on the chosen hostname will work there. Choose generated to switch back before removal. Pass expected from domain_read to refuse a change made since that read. Requires publish.",
            json!({"projectId":{"type":"string","minLength":1},"hostname":{"type":"string","minLength":1,"maxLength":260},"passkeyHost":{"type":"string","enum":["custom","generated"]},"expected":{"type":["string","null"],"maxLength":260}}),
            &["projectId", "hostname"],
            false,
        ),
        tool(
            "domain_clear",
            "Stop serving a deployment from its custom domain. Pass expected from domain_read to refuse a change made since that read. Switch passkey sign-in to the generated hostname first with domain_set if the custom domain handles passkeys. Requires publish.",
            json!({"projectId":{"type":"string","minLength":1},"expected":{"type":["string","null"],"maxLength":260}}),
            &["projectId"],
            false,
        ),
        tool(
            "hostname_set",
            "Move a deployment to another generated hostname, <name>.<app suffix>, that no other app on this installation holds or held. The names it held before answer with a permanent redirect to the new one and stay reserved for it. The new name is a new origin: users need new passkeys if their sign-in hostname changes, and an app with Google sign-in needs the googleCallback the answer names registered in its Google client. Pass expected from project_inspect's deployment.hostname to refuse a change made since that read. Requires publish.",
            json!({"projectId":{"type":"string","minLength":1},"name":{"type":"string","minLength":1,"maxLength":260},"expected":{"type":"string","minLength":1,"maxLength":260}}),
            &["projectId", "name"],
            false,
        ),
    ]
}

fn invitations_tools() -> Vec<Value> {
    let text = json!({"type": "string", "minLength": 1});
    let key = json!({"type": "string", "minLength": 8, "maxLength": 128});
    let page = json!({"type": "integer", "minimum": 1, "maximum": super::invitations::MAX_PAGE});
    vec![
        tool(
            "app_users_list",
            "List a deployment's app accounts with their state and email verification and owner approval, ordered by email or by account ID for passkey users. Pass nextCursor back as cursor for the next page.",
            json!({"projectId": text, "userId": text, "limit": page, "cursor": text, "state": {"type": "string", "enum": ["pending", "active", "suspended"]}}),
            &["projectId"],
            true,
        ),
        tool(
            "app_user_suspend",
            "Suspend an app account. Its sessions and open links end at once; its ID, password and rows stay.",
            json!({"projectId": text, "userId": text}),
            &["projectId", "userId"],
            false,
        ),
        tool(
            "app_user_resume",
            "Lift a suspension. The account is active again if it ever verified its email, otherwise pending until it does.",
            json!({"projectId": text, "userId": text}),
            &["projectId", "userId"],
            false,
        ),
        tool(
            "app_invitations_create",
            "Invite people to a deployment by email. For one new account you can include displayName. Each recipient gets an email with a link valid for seven days, so call this only when the owner asked for those invitations. Up to 50 recipients, each with its own result. Retrying with the same idempotencyKey returns the first answer and sends nothing.",
            json!({"projectId": text, "displayName": {"type":"string","maxLength":100}, "emails": {"type": "array", "items": {"type": "string", "minLength": 1, "maxLength": 254}, "minItems": 1}, "idempotencyKey": key}),
            &["projectId", "emails", "idempotencyKey"],
            false,
        ),
        tool(
            "app_invitations_list",
            "List a deployment's invitations, newest first, with status (pending, expired, needs-resend, already-member, accepted, revoked), expiry and whether the mail transport took the message. Pass nextCursor back as cursor for the next page.",
            json!({"projectId": text, "limit": page, "cursor": text}),
            &["projectId"],
            true,
        ),
        tool(
            "app_invitation_resend",
            "Email a pending, expired or imported invitation again with a new seven-day link. The earlier link stops working. Retrying with the same idempotencyKey sends nothing more.",
            json!({"projectId": text, "invitationId": text, "idempotencyKey": key}),
            &["projectId", "invitationId", "idempotencyKey"],
            false,
        ),
        tool(
            "app_invitation_revoke",
            "Revoke a pending invitation so its link stops working.",
            json!({"projectId": text, "invitationId": text}),
            &["projectId", "invitationId"],
            false,
        ),
    ]
}

fn path_tools() -> Vec<Value> {
    vec![
        tool(
            "path_set",
            "Answer a deployment on <domain>/p/<id>, and on <domain>/p/<name> when it has a name. The path shares its origin with the home and every other path on this installation, so an app with accounts or a private app needs acceptSharedOrigin true before its path turns on. A name is 3 to 40 letters, digits and hyphens, and no other Deployment may hold it. An omitted name or acceptSharedOrigin keeps the stored value, a null name removes the name, and path_clear turns the path off and removes both. Pass expected from path_read as { enabled, name, acceptSharedOrigin } to refuse a change made since that read. Requires publish.",
            json!({
                "projectId":{"type":"string","minLength":1},
                "enabled":{"type":"boolean"},
                "name":{"type":["string","null"],"minLength":1,"maxLength":260},
                "acceptSharedOrigin":{"type":"boolean"},
                "expected":{"type":"object","properties":{"enabled":{"type":"boolean"},"name":{"type":["string","null"]},"acceptSharedOrigin":{"type":"boolean"}},"required":["enabled","name","acceptSharedOrigin"],"additionalProperties":false}
            }),
            &["projectId", "enabled"],
            false,
        ),
        tool(
            "path_clear",
            "Turn off a deployment's path address and forget its name. Pass expected from path_read as { enabled, name, acceptSharedOrigin } to refuse a change made since that read. The generated hostname and any custom domain keep answering. Requires publish.",
            json!({"projectId":{"type":"string","minLength":1},"expected":{"type":"object","properties":{"enabled":{"type":"boolean"},"name":{"type":["string","null"]},"acceptSharedOrigin":{"type":"boolean"}},"required":["enabled","name","acceptSharedOrigin"],"additionalProperties":false}}),
            &["projectId"],
            false,
        ),
    ]
}

fn project_read_tool(name: &str, description: &str) -> Value {
    tool(name, description, json!({"projectId":{"type":"string","minLength":1}}), &["projectId"], true)
}

fn project_page_tool(name: &str, description: &str, mut properties: Value) -> Value {
    properties["projectId"] = json!({"type":"string","minLength":1});
    properties["cursor"] = json!({"type":"string","minLength":1,"maxLength":20});
    tool(name, description, properties, &["projectId"], true)
}

fn usage_tools() -> Vec<Value> {
    let text = json!({"type": "string", "minLength": 1});
    let date = json!({"type": "string", "minLength": 10, "maxLength": 10});
    vec![
        tool(
            "usage_summary",
            "Read daily runtime totals, guard refusals, signed-in account activity, retained scheduled runs, Signals, storage, published settings and coverage for this project. It includes the newest 500 scheduled runs in the inclusive date range. Dates use YYYY-MM-DD, both are required, the range can span at most 400 days, and the answer contains all range results without a cursor. Owner read permission required.",
            json!({"projectId": text, "from": date, "to": date}),
            &["projectId", "from", "to"],
            true,
        ),
        tool(
            "usage_overview",
            "Read usage for this account projects only, including external and unpublished apps, 50 per page. Pass nextCursor back as cursor.",
            json!({"from": date, "to": date, "cursor": {"type": "string", "maxLength": 100}}),
            &["from", "to"],
            true,
        ),
        project_page_tool(
            "signals_read",
            "Read a deployment's Signals, newest first, 100 at a time, optionally of one name. Pass nextCursor back as cursor for the next page.",
            json!({"name": {"type": "string", "minLength": 1, "maxLength": 64}}),
        ),
        project_page_tool(
            "calls_read",
            "Read a deployment's outbox: the calls its call actions queued, newest first, 50 at a time, with state (pending, delivered or failed), attempts, method, URL, HTTP status, error kind, the first 1 KiB of the answer and what the then mutation did. Pass nextCursor back as cursor for the next page.",
            json!({}),
        ),
        project_page_tool(
            "notices_read",
            "Read the email notices a deployment's mutations queued, newest first, 50 at a time: the action, state (pending, accepted, delivered or failed), attempts, failure kind and times. Names no recipient. Notices the Kernel did not queue are counted under notify by usage_summary. Pass nextCursor back as cursor for the next page.",
            json!({}),
        ),
    ]
}

async fn admin(State(state): State<Konae>, request: Request) -> Result<Response, Response> {
    let headers = request.headers().clone();
    if super::security::from_app_origin(&state, &headers).await {
        return Err(error(StatusCode::FORBIDDEN, "Administration refuses requests from app origins."));
    }
    if !same_origin(&headers) || !valid_host(&state, &headers) {
        return Err(error(StatusCode::FORBIDDEN, "Cross-origin or unrecognized-host MCP request rejected."));
    }
    if !super::owners::oauth::valid_owner_host(&state, &headers).await {
        return Err(error(StatusCode::FORBIDDEN, "Administration is unavailable on app hosts."));
    }
    let owner = match authenticate_owner(&state, &headers) {
        Ok(Some(owner)) => owner,
        Ok(None) => return Err(owner_unauthorized(&state, &headers)),
        Err(failure) => return Err(owner_unavailable(&failure)),
    };
    if headers.get("x-konae-owner-id").is_some_and(|expected| expected.as_bytes() != owner.id.as_bytes()) {
        return Err(error(StatusCode::CONFLICT, "The signed-in owner changed. Reload before continuing."));
    }
    let principal = format!("owner:{}", owner.id);

    let bytes = read_body_up_to(request, ADMIN_MCP_BODY_BYTES, &admin_body_refused()).await?;
    let call = match parse_call(&bytes) {
        Ok(call)
            if bytes.len() <= MCP_BODY_BYTES
                || (call["method"] == "tools/call" && call["params"]["name"] == "transfer_write") =>
        {
            call
        }
        Ok(_) => return Err(error(StatusCode::PAYLOAD_TOO_LARGE, MCP_BODY_REFUSED)),
        Err(_) if bytes.len() > MCP_BODY_BYTES => return Err(error(StatusCode::PAYLOAD_TOO_LARGE, MCP_BODY_REFUSED)),
        Err(response) => return Err(response),
    };
    let (id, name) =
        match dispatch(&call, env!("CARGO_PKG_VERSION"), OWNER_INITIALIZE_INSTRUCTIONS, || admin_tools(&owner)) {
            McpDispatch::Tool { id, name } => (id, name),
            McpDispatch::Reply(response) => return Ok(response),
        };
    let tool = owner_tool(name);
    let Some((_, definition)) = tool.filter(|(access, _)| access.is_listed_for(&owner)) else {
        let module = call["params"]["arguments"]["module"].as_str();
        let hint = super::guide::unlisted_tool_hint(name, tool.map(|(access, _)| access), module);
        return Err(rpc_error(
            id,
            -32602,
            &hint.map_or("Unknown tool or insufficient permission.".to_owned(), |hint| {
                format!("Unknown tool or insufficient permission. {hint}")
            }),
        ));
    };
    let mut arguments =
        tool_arguments(&call, definition).map_err(|error| rpc_error(id.clone(), -32602, &error.to_string()))?;
    let execution_headers = [
        "x-konae-execution-project",
        "x-konae-execution-conversation",
        "x-konae-execution-id",
        "x-konae-execution-generation",
        "x-konae-execution-call",
    ];
    let any_execution = execution_headers.iter().any(|name| headers.contains_key(*name));
    if any_execution && matches!(name, "app_user_verify" | "app_user_send_verification") {
        return Err(rpc_error(id, -32000, "Verify users from the owner's Users view."));
    }
    if any_execution && matches!(name, "ftps_device_create" | "ftps_device_rotate") {
        return Err(rpc_error(
            id,
            -32000,
            "Issue FTPS device passwords from Integrations or a direct owner MCP client.",
        ));
    }
    let execution = if any_execution {
        let get = |name: &str| kernel::server::header_text(&headers, name);
        let [Some(project), Some(conversation), Some(executor), Some(generation), Some(call_id)] =
            execution_headers.map(get)
        else {
            return Err(rpc_error(id, -32602, "Incomplete agent execution identity."));
        };
        let generation = generation
            .parse::<i64>()
            .map_err(|_| rpc_error(id.clone(), -32602, "Invalid agent execution generation."))?;
        if name == "transfer_begin" {
            arguments["agentBuildConversation"] = json!(conversation);
        }
        let requested = AgentExecution {
            project,
            conversation,
            executor,
            generation,
            call_id,
            observes: get("x-konae-execution-observes"),
        };
        let admitted = match requested.admit(&state, &owner.id, name, &arguments).await {
            Ok(v) => v,
            Err(message) => return Err(rpc_error(id, -32000, &message)),
        };
        Some(admitted)
    } else {
        None
    };
    let (mut result, transfer) = if name.starts_with("transfer_") {
        owner_transfer(&state, &owner, &principal, name, &arguments).await
    } else {
        let result = admin_call(&state, &owner, &principal, name, arguments.clone()).await;
        (result, None)
    };
    let mut nothing_written = false;
    result = result.map_err(|error| {
        let (error, marked) = NothingWritten::unmark(error);
        nothing_written = marked;
        error
    });
    if let Some(admitted) = execution {
        let definitive_refusal = nothing_written
            || result.as_ref().err().is_some_and(|error| {
                // These operations return success directly from their single catalog transaction.
                // Leave a storage error pending so the client can reconcile it by job or request ID.
                matches!(name, "project_build" | "project_dependencies_edit" | "project_build_cancel")
                    && !error.is::<rusqlite::Error>()
            });
        let observed = result.as_ref().is_ok_and(|value| name != "release_read" || value["receipt"].is_object());
        if let Err(message) = admitted.finish(&state, observed, definitive_refusal) {
            result = Err(anyhow::anyhow!(message));
        }
    }
    audit::tool_call(&state, &principal, name, &arguments, transfer.as_ref(), &result);
    Ok(answer(id, Ok(tool_result(result))))
}

async fn owner_transfer(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    name: &str,
    arguments: &Value,
) -> (Result<Value>, Option<Value>) {
    let transfer = if name == "transfer_begin" {
        None
    } else {
        match super::transfers::owned_transfer(state, principal, arguments) {
            Ok(transfer) => transfer,
            Err(error) => return (Err(error), None),
        }
    };
    let result = async {
        if name == "transfer_cancel" {
            return cancel_owner_transfer(state, owner, principal, arguments, transfer.as_ref()).await;
        }
        let project = if name == "transfer_begin" {
            arguments["projectId"].as_str()
        } else {
            transfer.as_ref().and_then(|record| record["projectId"].as_str())
        };
        let scope =
            if arguments["component"] == "assets" || transfer.as_ref().is_some_and(|t| t["component"] == "assets") {
                anyhow::ensure!(project.is_some(), "An assets upload needs projectId.");
                "publish"
            } else if transfer.as_ref().is_some_and(|record| record["exportData"] == true) {
                "export_data"
            } else if transfer.as_ref().is_some_and(|record| {
                (record["buildDownload"] == true && matches!(name, "transfer_status" | "transfer_read"))
                    || (record["direction"] == "upload" && name == "transfer_status")
            }) {
                first_granted_scope(owner, builds::READ)
            } else if matches!(name, "transfer_read" | "transfer_status") {
                "read"
            } else {
                first_granted_scope(owner, &["publish", "write"])
            };
        if let Some(id) = project {
            owned_project(state, owner, id, scope)?;
        } else {
            owner.require(scope, None)?;
        }
        transfer_call(state, principal, name, arguments, false).await
    }
    .await;
    (result, transfer)
}

fn first_granted_scope(owner: &Owner, scopes: &[&'static str]) -> &'static str {
    scopes.iter().copied().find(|scope| owner.scopes.iter().any(|held| held == scope)).unwrap_or(scopes[0])
}

async fn cancel_owner_transfer(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    arguments: &Value,
    transfer: Option<&Value>,
) -> Result<Value> {
    let id = arguments["transferId"].as_str().unwrap_or_default();
    let retained_project = if transfer.is_none() {
        match super::projects::sources::retained_read_project(state, owner, id)? {
            Some(project) => Some(project),
            None => super::projects::release::retained_release_upload_project(state, owner, id)?,
        }
    } else {
        None
    };
    let project = transfer.and_then(|record| record["projectId"].as_str()).or(retained_project.as_deref());
    let scope = first_granted_scope(owner, &["read", "publish", "write", "export_data"]);
    if transfer.is_some() || project.is_some() {
        owner.require(scope, project)?;
    } else {
        owner.require_scope(scope)?;
    }

    let result = transfer_call(state, principal, "transfer_cancel", arguments, false).await?;
    if let Some(project) = project {
        super::projects::sources::forget_cancelled_read(state, owner, project, id);
    }
    Ok(result)
}

fn receipt_with_maintenance(state: &Konae, deployment: &kernel::Deployment) -> Result<Value> {
    let mut receipt = serde_json::to_value(deployment)?;
    if kernel::maintenance::read(&state.data_root, &deployment.id)["maintenance"] == true {
        receipt["maintenance"] = json!(true);
    }
    Ok(receipt)
}

async fn list_projects(state: &Konae, owner: &Owner, include_metadata: bool) -> Result<Value> {
    owner.require_scope("read")?;
    let rows = {
        let db = store(state)?;
        kernel::query_rows(
            &db,
            "SELECT id,body,revision FROM projects WHERE owner=?1 ORDER BY id",
            [&owner.id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, u64>(2)?)),
        )?
    };
    let rows =
        rows.into_iter().filter(|row| owner.projects.is_empty() || owner.projects.contains(&row.0)).collect::<Vec<_>>();
    if !include_metadata {
        let projects = rows
            .into_iter()
            .map(|(_, body, revision)| Ok(json!({"project":serde_json::from_str::<Value>(&body)?,"revision":revision})))
            .collect::<Result<Vec<_>>>()?;
        return Ok(json!({"projects":projects}));
    }

    let visible_ids = rows.iter().map(|row| row.0.as_str()).collect::<std::collections::HashSet<_>>();
    let hosts = {
        let guard = state.deployments.read().await;
        guard
            .iter()
            .filter(|(_, deployment)| visible_ids.contains(deployment.project_id.as_str()))
            .map(|(host, deployment)| (deployment.project_id.clone(), host.clone()))
            .collect::<HashMap<_, _>>()
    };

    let mut projects = Vec::with_capacity(rows.len());
    for (id, _, _) in rows {
        let _project_lock = kernel::AppLock::Project.acquire(state, &id, true).await;
        let record = {
            let db = store(state)?;
            db.query_row(
                "SELECT body,revision,sources FROM projects WHERE id=?1 AND owner=?2",
                params![id, owner.id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?, row.get::<_, u64>(2)?)),
            )
            .optional()?
        };
        let Some((body, revision, sources_revision)) = record else { continue };
        let deployment = if let Some(host) = hosts.get(&id) {
            state
                .deployments
                .read()
                .await
                .get(host)
                .filter(|deployment| deployment.project_id == id)
                .map(|deployment| receipt_with_maintenance(state, deployment))
                .transpose()?
        } else {
            None
        };
        let sources = crate::sources::read_metadata(&state.data_root, &id).await?;
        let sources_revision = if sources.is_some() { sources_revision } else { 0 };
        let project = serde_json::from_str::<Value>(&body)?;
        projects.push(json!({
            "project": project,
            "revision": revision,
            "sources": sources,
            "sourcesRevision": sources_revision,
            "deployment": deployment }));
    }
    Ok(json!({"projects":projects}))
}

fn admin_call<'a>(
    state: &'a Konae,
    owner: &'a Owner,
    principal: &'a str,
    name: &'a str,
    arguments: Value,
) -> futures_util::future::BoxFuture<'a, Result<Value>> {
    Box::pin(dispatch_admin_call(state, owner, principal, name, arguments))
}

async fn dispatch_admin_call(state: &Konae, owner: &Owner, principal: &str, name: &str, a: Value) -> Result<Value> {
    let admitted = async {
        let target = admin_app(state, owner, principal, name, &a).await?;
        admin_guard(state, name, &a, target.as_deref())?;
        let Some(app) = target.as_deref().filter(|_| name != "project_delete") else { return Ok(None) };
        let handle = state.kernel.open_app(app).await?;
        let recovery = &state.kernel.app_recovery;
        if recovery.protects(app) {
            admin_guard(state, name, &a, Some(app))?;
            match protected_write(name, &a) {
                Some(ProtectedWrite::Available) => recovery.ensure_available(app)?,
                Some(ProtectedWrite::Store) => recovery.allow_store_change(app, "change app state")?,
                Some(ProtectedWrite::Cut) => recovery.reject_cut_change(app, "change app state")?,
                None => {}
            }
        }
        anyhow::Ok(handle)
    };
    let _app_handle = admitted.await.map_err(NothingWritten::mark)?;
    match name {
        "platform_guide" => super::guide::topic(a["topic"].as_str().unwrap()),
        "platform_describe" => Ok(json!({
            "name":"Konae",
            "protocolVersion":VERSION,
            "runtimeEndpoint":"/_konae/mcp",
            "chunkBytes":ADMIN_CHUNK,
            "maxTransferBytes":MAX_TRANSFER,
            "files":{"quotaBytes":state.files.limits.quota_bytes,"maxFileBytes":state.files.limits.max_file_bytes},
            "yardstick":"A person who does not write code, and a person who does, make the same small app and take it to another machine with its accounts, its data and its rules unchanged.",
            "firstRun":"Run konae init and konae dev, then konae login --browser and konae publish. Read the published configuration with project_inspect, open the Deployment URL, sign in if the app is private, and call a real Server Action through its runtime MCP endpoint with the appropriate app session.",
            "workflow":[
                "konae init and konae dev",
                "konae login --browser",
                "konae publish",
                "project_inspect",
                "open the Deployment URL and sign in if the app is private",
                "call a real Server Action through the runtime MCP endpoint with the appropriate app session"
            ],
            "credentialScope":"A project-scoped credential can act only on the existing project IDs it names, within its permissions. It cannot create projects.",
            "guideTopics":super::guide::TOPICS,
            "runtimeTools":runtime_tools().iter().filter_map(|tool| tool["name"].as_str()).collect::<Vec<_>>(),
            "anonymousRuntimeTools":anonymous_runtime_tools().iter().filter_map(|tool| tool["name"].as_str()).collect::<Vec<_>>(),
            "localDevelopment":"Use bun run konae -- init, dev, build, contract, login, publish, pull, sql, events, tool, conform or export; the development topic of platform_guide lists them. Development uses an isolated local Kernel. All platform operations use authenticated MCP. On a public app, actions declared anonymous run without a session, and visitors can list and read files uploaded as public. Uploads and private files require sign-in. Private apps require sign-in for everything."
        })),
        "mail_status" => super::mail::status_tool(state, a["refresh"].as_bool().unwrap_or(false)).await,
        "session_inspect" => Ok(json!({
            "ownerId":owner.id,
            "displayName":owner.display,
            "scopes":owner.scopes,
            "can":super::guide::session_can(owner),
            "projectIds":owner.projects,
            "managedBuilds":crate::builds::managed(),
            "buildWorkerAvailable":crate::builds::available(state),
            "browserSession":owner.session
        })),
        "projects_list" => list_projects(state, owner, a["includeMetadata"] == true).await,
        "project_create" => {
            let template = design::project_template(&a)?;
            let id = a["projectId"].as_str().map(str::to_owned).unwrap_or_else(|| format!("app_{}", Uuid::new_v4()));
            if kernel::app_recovery::StorageConfig::from_env()?.is_some() {
                anyhow::ensure!(
                    kernel::app_recovery::storage::valid_app_identity(&id),
                    "This app ID is reserved by installation storage."
                );
            }
            owner.require("write", Some(&id))?;
            anyhow::ensure!(valid_app_id(&id), "Invalid project ID. Use lowercase letters, digits, \"_\" and \"-\".");
            let initial_sources = if let Some(transfer_id) = a["sourcesTransferId"].as_str() {
                let upload = transfer(state, principal, &json!({"transferId":transfer_id}))?;
                anyhow::ensure!(
                    upload["complete"] == true
                        && upload["direction"] == "upload"
                        && (upload["projectId"].is_null() || upload["projectId"] == id),
                    "Completed upload for this project required."
                );
                ensure_no_component(&upload)?;
                let bytes = tokio::fs::read(transfer_path(state, transfer_id)?).await?;
                let source = super::sources::normalize_document(&serde_json::from_slice::<Value>(&bytes)?)?;
                validate_sources(&source, &id)?;
                anyhow::ensure!(
                    source["name"] == a["name"]
                        && a.get("slug").is_none_or(|slug| *slug == source["slug"])
                        && a.get("manifest").is_none_or(
                            |manifest| super::sources::manifest_without_runtime(manifest) == source["manifest"]
                        ),
                    "Initial files must match the project metadata."
                );
                Some(source)
            } else {
                None
            };
            let _guard = kernel::AppLock::Project.acquire(state, &id, true).await;
            let db = store(state)?;
            let existing: Option<String> =
                db.query_row("SELECT owner FROM projects WHERE id=?1", [&id], |r| r.get(0)).optional()?;
            drop(db);
            if let Some(existing) = existing {
                anyhow::ensure!(existing == owner.id, "Project not found or access denied.");
                let mut project = owned_project(state, owner, &id, "read")?.0;
                if let Some(source) = initial_sources {
                    let revision = crate::projects::catalog::sources_revision(&store(state)?, &id)?;
                    let revision = if revision > 0 {
                        let saved = super::sources::read(&state.data_root, &id).await?;
                        anyhow::ensure!(
                            saved.as_ref() == Some(&source),
                            "This project already has saved sources. Reload before saving."
                        );
                        revision
                    } else {
                        let confirm = crate::projects::catalog::confirm_draft(state, &id, |tx| {
                            tx.execute("UPDATE projects SET sources=1 WHERE id=?1", [&id])?;
                            Ok(())
                        });
                        super::sources::write_with_confirmation(&state.data_root, &id, &source, Box::pin(confirm))
                            .await?;
                        1
                    };
                    project["sourcesRevision"] = json!(revision);
                }
                return Ok(project);
            }
            anyhow::ensure!(!kernel::installation::was_deleted(&state.kernel, &id).await?, "{}", DELETED_PROJECT_ID);
            anyhow::ensure!(
                !state.deployments.read().await.values().any(|d| d.project_id == id),
                "Existing deployments must be claimed by their original operator."
            );
            anyhow::ensure!(
                !crate::layout::folder(&state.data_root, &id).exists(),
                "An app folder with this ID already exists on this installation. Choose another project ID."
            );
            let mut project = json!({"id":id,"name":a["name"],"slug":a["slug"].as_str().map(str::to_owned).unwrap_or_else(||safe_slug(a["name"].as_str().unwrap())),"manifest":a.get("manifest").map(super::sources::manifest_without_runtime).unwrap_or(json!({"version":1,"visibility":template["visibility"]}))});

            let pending = crate::copies::Pending::begin(
                &state.data_root,
                &id,
                "creating the project folder and catalogue entry",
            )?;
            let created = async {
                super::Settings::new(
                    &id,
                    project["name"].as_str().unwrap_or_default(),
                    project["slug"].as_str().unwrap_or_default(),
                    &project["manifest"],
                )
                .write(&state.data_root)
                .await?;
                if let Some(source) = initial_sources.as_ref() {
                    super::sources::write(&state.data_root, &id, source).await?;
                }
                crate::projects::catalog::confirm_draft(state, &id, |tx| {
                    tx.execute(
                        "INSERT INTO projects(id,owner,body,sources) VALUES(?1,?2,?3,?4)",
                        params![id, owner.id, project.to_string(), u64::from(initial_sources.is_some())],
                    )?;
                    Ok(())
                })
                .await
            }
            .await;
            if let Err(error_value) = created {
                match tokio::fs::remove_dir_all(crate::layout::folder(&state.data_root, &id)).await {
                    Ok(()) => pending.finish()?,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => pending.finish()?,
                    Err(e) => return Err(error_value.context(format!("Could not remove the incomplete project: {e}"))),
                }
                return Err(error_value);
            }
            pending.finish()?;
            project["files"] = template["files"].clone();
            if initial_sources.is_some() {
                project["sourcesRevision"] = json!(1);
            }
            Ok(project)
        }
        "project_inspect" => {
            let id = a["projectId"].as_str().unwrap();
            let inventory_guard = if a["includeAssets"] == true {
                Some(kernel::AppLock::Project.acquire(state, id, false).await)
            } else {
                None
            };
            let (project, revision) = owned_project(state, owner, id, "read")?;
            let deployment = find_project_deployment(&*state.deployments.read().await, id);
            let (mut sources_revision, mut saved_candidate) =
                crate::projects::sources::saved_candidate(state, owner, id)?;
            let assets = if inventory_guard.is_some() {
                Some(match &deployment {
                    Some(d) => json!(
                        kernel::app_folders::assets::inventory(kernel::layout::assets(&state.data_root, &d.id)).await?
                    ),
                    None => json!({}),
                })
            } else {
                None
            };
            drop(inventory_guard);
            if a["includeSavedCandidate"] == true
                && crate::builds::managed()
                && deployment.is_none()
                && sources_revision > 0
                && saved_candidate.is_none()
            {
                (sources_revision, saved_candidate) =
                    crate::projects::sources::inspect_draft_candidate(state, owner, id).await?;
            }
            let mut result = json!({"project":project,"revision":revision,"sourcesRevision":sources_revision,"savedCandidateDigest":saved_candidate,"deployment":deployment.as_ref().map(|app| receipt_with_maintenance(state, app)).transpose()?});
            if let Some(assets) = assets {
                result["assets"] = assets;
            }
            Ok(result)
        }
        "project_build"
        | "project_build_cancel"
        | "project_dependencies_edit"
        | "project_build_read"
        | "project_build_review" => builds::call(state, owner, principal, name, &a).await,
        "project_sources_read" => crate::projects::sources::read(state, owner, principal, &a).await,
        "project_sources_save" => crate::projects::sources::save(state, owner, principal, &a).await,
        "project_delete" => {
            let id = a["projectId"].as_str().unwrap();
            let deleted = delete_project(state, owner, id, &a["name"]).await?;
            Ok(json!({"deleted":true,"projectId":id,"deployments":deleted}))
        }
        "tokens_list" => {
            anyhow::ensure!(owner.session, "Only owner browser sessions may list credentials.");
            let db = store(state)?;
            let mut query=db.prepare("SELECT hash,scopes,projects,expires FROM credentials WHERE owner=?1 AND expires>?2 ORDER BY expires DESC")?;
            let credentials=query.query_map(params![owner.id,now_ms()],|r|Ok(json!({"tokenId":r.get::<_,String>(0)?,"scopes":r.get::<_,String>(1)?,"projectIds":r.get::<_,String>(2)?,"expiresAt":r.get::<_,u64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!({"credentials":credentials}))
        }
        "token_create" => {
            anyhow::ensure!(owner.session, "Only owner browser sessions may delegate credentials.");
            let projects: Vec<String> = serde_json::from_value(a.get("projectIds").cloned().unwrap_or(json!([])))?;
            for id in &projects {
                owned_project(state, owner, id, "read")?;
            }
            let token = format!("lb_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            let hash = digest(token.as_bytes());
            let ttl = a["ttlSeconds"].as_u64().unwrap_or(86400);
            let ttl = if super::owners::clerk::ClerkConfig::from_env()?.is_some() { ttl.min(3600) } else { ttl };
            let expires = now_ms() + ttl * 1000;
            store(state)?.execute(
                "INSERT INTO credentials(hash,owner,scopes,projects,expires) VALUES(?1,?2,?3,?4,?5)",
                params![hash, owner.id, a["scopes"].to_string(), serde_json::to_string(&projects)?, expires],
            )?;
            Ok(json!({"token":token,"tokenId":hash,"expiresAt":expires}))
        }
        "token_revoke" => {
            anyhow::ensure!(owner.session, "Only owner browser sessions may revoke credentials.");
            store(state)?.execute(
                "DELETE FROM credentials WHERE hash=?1 AND owner=?2",
                params![a["tokenId"].as_str().unwrap(), owner.id],
            )?;
            Ok(json!({"ok":true}))
        }
        "secrets_list" | "secret_set" | "secret_delete" => {
            let id = a["projectId"].as_str().unwrap();
            owned_project(state, owner, id, if name == "secrets_list" { "read" } else { "publish" })?;

            let _guard = kernel::AppLock::Project.acquire(state, id, true).await;
            let deployment = find_project_deployment(&*state.deployments.read().await, id);
            if name == "secret_set" && super::http::sets_route_secret(&a) {
                anyhow::ensure!(
                    !route_secret_reused(state, &owner.id, id, a["value"].as_str().unwrap_or(""))?,
                    super::http::SECRET_REUSED
                );
            }
            let db = if name == "secrets_list"
                || (name == "secret_delete" && !crate::layout::secrets(&state.data_root, id).try_exists()?)
            {
                super::http::read_secrets(&state.data_root, id)?
            } else {
                super::http::secrets_store(&state.data_root, id)?
            };
            super::http::secrets_call(&db, id, deployment.as_ref(), name, &a)
        }
        "project_files_list" => {
            let deployment = owned_deployment(state, owner, a["projectId"].as_str().unwrap(), "read").await?;
            let with_emails = owner.require("manage_users", Some(&deployment.project_id)).is_ok();
            kernel::files::owner_files(
                state,
                &deployment,
                a["limit"].as_u64().unwrap_or(50) as usize,
                a["cursor"].as_str(),
                with_emails,
            )
            .await
        }
        "api_keys_list" | "api_keys_create" | "api_keys_revoke" => {
            let id = a["projectId"].as_str().unwrap();
            let deployment =
                owned_deployment(state, owner, id, if name == "api_keys_list" { "read" } else { "publish" }).await?;
            super::http::api_keys_call(state, &deployment, name, &a).await
        }
        "ftps_credentials_list" | "ftps_device_create" | "ftps_device_rotate" | "ftps_credential_revoke" => {
            let id = a["projectId"].as_str().unwrap_or_default();
            let deployment = owned_deployment(state, owner, id, "manage_users").await?;
            kernel::ftps::owner_credentials_call(state, &deployment, name, &a).await
        }
        "notices_read" => {
            let deployment = owned_deployment(state, owner, a["projectId"].as_str().unwrap(), "read").await?;
            super::mail::notices_tool(state, &deployment, &a).await
        }
        "calls_read" => {
            let deployment = owned_deployment(state, owner, a["projectId"].as_str().unwrap(), "read").await?;
            super::calls::admin_call(state, &deployment, &a).await
        }
        "usage_overview" => {
            anyhow::ensure!(owner.scopes.iter().any(|s| s == "read"), "Permission denied for read.");
            let cursor = a["cursor"].as_str().unwrap_or("");
            let rows = {
                let db = store(state)?;
                kernel::query_rows(
                    &db,
                    "SELECT id, body FROM projects WHERE owner = ?1 AND id > ?2
                    AND (?3 = '[]' OR id IN (SELECT value FROM json_each(?3))) ORDER BY id LIMIT 51",
                    params![owner.id, cursor, serde_json::to_string(&owner.projects)?],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )?
            };
            let next = if rows.len() > 50 { rows.get(49).map(|r| r.0.clone()) } else { None };
            let deployments = state.deployments.read().await;
            let items = rows
                .into_iter()
                .take(50)
                .map(|(id, body)| {
                    let project: Value = serde_json::from_str(&body)?;
                    let deployment = find_project_deployment(&deployments, &id);
                    Ok((id, project["name"].clone(), deployment))
                })
                .collect::<Result<Vec<_>>>()?;
            drop(deployments);
            let from = a["from"].as_str().unwrap_or("").to_owned();
            let to = a["to"].as_str().unwrap_or("").to_owned();
            super::usage::validate_range(&from, &to)?;
            let flushed = tokio::task::spawn_blocking(super::usage::flush_status).await?;
            let mut apps = Vec::with_capacity(items.len());
            for (id, name, deployment) in items {
                let Some(deployment) = deployment else {
                    apps.push(json!({"projectId": id, "name": name, "summary": null}));
                    continue;
                };
                let result = match state.kernel.open_app(&deployment.id).await {
                    Ok(handle) => {
                        let deployment =
                            kernel::deployment_by_id(&state.kernel, &deployment.id).await.unwrap_or(deployment);
                        let root = state.data_root.clone();
                        let from = from.clone();
                        let to = to.clone();
                        tokio::task::spawn_blocking(move || {
                            let _handle = handle;
                            super::usage::read_summary(&root, &deployment, &from, &to, flushed)
                        })
                        .await?
                    }
                    Err(error) => Err(error),
                };
                apps.push(match result {
                    Ok(summary) => json!({"projectId": id, "name": name, "summary": super::usage::compact_overview(summary)}),
                    Err(_) => json!({"projectId": id, "name": name, "summary": null, "error": "Usage could not be read. Try again."}),
                });
            }
            Ok(json!({"apps": apps, "nextCursor": next, "from": from, "to": to}))
        }
        "signals_read" | "usage_summary" => {
            let deployment = owned_deployment(state, owner, a["projectId"].as_str().unwrap(), "read").await?;
            super::usage::admin_call(&state.data_root, &deployment, name, &a).await
        }
        "maintenance_read" => {
            let deployment =
                owned_deployment(state, owner, a["projectId"].as_str().unwrap_or_default(), "read").await?;
            Ok(super::maintenance::read(&state.data_root, &deployment.id))
        }
        "contact_email_read" => {
            let deployment =
                owned_deployment(state, owner, a["projectId"].as_str().unwrap_or_default(), "read").await?;
            Ok(super::notify::contact_view(&deployment))
        }
        "modules_read" => {
            let deployment =
                owned_deployment(state, owner, a["projectId"].as_str().unwrap_or_default(), "read").await?;
            let mut value = kernel::modules::read(state, &deployment);
            value["modules"]["auth"]["current"] = sign_in_methods_value(state, &deployment)?;
            Ok(value)
        }
        "module_set" => {
            let id = a["projectId"].as_str().unwrap_or_default();
            let module = a["module"].as_str().unwrap_or_default();
            let scope = kernel::modules::configuration_permission(module).ok_or_else(|| {
                anyhow::Error::new(kernel::refusal::refuse("module.unknown", format!("Unknown module {module}.")))
            })?;
            let deployment = owned_deployment(state, owner, id, scope).await?;
            let on = a
                .get("on")
                .map(|value| {
                    value.as_bool().ok_or_else(|| {
                        kernel::refusal::refuse(
                            "module.option-invalid",
                            format!("Module {module} option on must be a boolean."),
                        )
                    })
                })
                .transpose()?;
            let result = kernel::modules::set_for_app(
                &state.kernel,
                &deployment.id,
                module,
                on,
                a.get("options"),
                a.get("expected"),
            )
            .await?;
            Ok(result)
        }
        "contact_email_set" => {
            let id = a["projectId"].as_str().unwrap_or_default();
            let deployment = owned_deployment(state, owner, id, "publish").await?;

            let _publication =
                kernel::AppLock::lock_project_publication(state, &deployment.project_id, &deployment.id, true).await;
            let current = owned_deployment(state, owner, id, "publish").await?;
            super::refusal::check_setting_expected(
                a.get("expected"),
                json!(current.contact_email),
                owner.scopes.iter().any(|scope| scope == "read"),
            )?;
            super::notify::set_contact_email(state, &current, a["email"].as_str()).await
        }
        "maintenance_set" => {
            let id = a["projectId"].as_str().unwrap_or_default();
            let found = owned_deployment(state, owner, id, "publish").await?;
            let _guard = kernel::AppLock::Project.acquire(state, &found.project_id, true).await;
            let deployment = owned_deployment(state, owner, id, "publish").await?;
            let _release = kernel::AppLock::Publication.acquire(state, &deployment.id, true).await;
            let on = a["on"].as_bool().ok_or_else(|| anyhow::anyhow!("on must be true or false."))?;
            let current = super::maintenance::read(&state.data_root, &deployment.id)["maintenance"].clone();
            super::refusal::check_setting_expected(
                a.get("expected"),
                current,
                owner.scopes.iter().any(|scope| scope == "read"),
            )?;
            super::maintenance::set_for_app(state, &deployment.id, on).await
        }
        "database_execute" => {
            let id = a["projectId"].as_str().unwrap();
            let op = a["operation"].as_str().unwrap();
            let scope = if database_read_operation(op) { "read" } else { "write" };
            let deployment = owned_deployment(state, owner, id, scope).await?;
            let mut input = a.get("input").cloned().unwrap_or(json!({}));
            anyhow::ensure!(input.is_object(), "Input must be an object.");
            input["operation"] = json!(op);
            let before_sources_change = || {
                store(state)?.execute("UPDATE projects SET sources=sources+1 WHERE id=?1", [&deployment.project_id])?;
                Ok(())
            };
            response_value(admin_database_with(state, id, input.to_string().as_bytes(), before_sources_change).await)
                .await
        }
        "project_export" => crate::projects::release::export(state, owner, principal, &a).await,
        "function_candidate_check" => function_candidate::check(state, owner, principal, &a).await,
        "release_plan" => Box::pin(crate::projects::release::plan(state, owner, principal, &a)).await,
        "release_apply" => Box::pin(crate::projects::release::apply(state, owner, principal, &a)).await,
        "release_read" => {
            crate::projects::release::read_receipt(
                state,
                owner,
                a["projectId"].as_str().unwrap(),
                a["planId"].as_str().unwrap(),
            )
            .await
        }
        "project_import" => Box::pin(crate::projects::release::import(state, owner, principal, &a)).await,
        "app_user_enter" => {
            anyhow::ensure!(
                owner.session,
                "app_user_enter signs a browser in to the app, so it takes the owner's own browser session. A delegated token cannot call it."
            );
            let deployment =
                owned_deployment(state, owner, a["projectId"].as_str().unwrap_or_default(), "manage_users").await?;
            super::enter::issue(state, &deployment, a["userId"].as_str().unwrap_or_default(), principal).await
        }
        name if name.starts_with("app_") => {
            let deployment =
                owned_deployment(state, owner, a["projectId"].as_str().unwrap_or_default(), "manage_users").await?;
            let inviter = super::invitations::Inviter { id: owner.id.clone(), email: inviter_email(state, &owner.id) };
            super::invitations::run(state, &deployment, &inviter, name, &a).await
        }
        name if name.starts_with("domain_") || name.starts_with("path_") || name.starts_with("hostname_") => {
            let scope = if name.ends_with("_read") { "read" } else { "publish" };
            let id = a["projectId"].as_str().unwrap_or_default();
            let found = owned_deployment(state, owner, id, scope).await?;
            let _guard = if scope == "publish" && !name.starts_with("hostname_") {
                Some(kernel::AppLock::Project.acquire(state, &found.project_id, true).await)
            } else {
                None
            };
            let deployment = owned_deployment(state, owner, id, scope).await?;
            let can_read = owner.scopes.iter().any(|scope| scope == "read");
            if a.get("expected").is_some() && name != "hostname_set" {
                let current = if name == "domain_set" || name == "domain_clear" {
                    json!(super::domain::admin_call(state, &deployment, "domain_read", &a).await?["hostname"])
                } else if name == "path_set" || name == "path_clear" {
                    let view = super::path::admin_call(state, &deployment, "path_read", &a).await?;
                    json!({"enabled":view["enabled"],"name":view["name"],"acceptSharedOrigin":view["acceptSharedOrigin"]})
                } else {
                    Value::Null
                };
                super::refusal::check_setting_expected(a.get("expected"), current, can_read)?;
            }
            if name.starts_with("domain_") {
                super::domain::admin_call(state, &deployment, name, &a).await
            } else if name.starts_with("hostname_") {
                super::hostname::admin_call(state, &deployment, name, &a, can_read).await
            } else {
                super::path::admin_call(state, &deployment, name, &a).await
            }
        }
        _ => anyhow::bail!("Unknown tool."),
    }
}

async fn admin_app(state: &Konae, owner: &Owner, principal: &str, name: &str, a: &Value) -> Result<Option<String>> {
    let Some((access, _)) = owner_tool(name) else { return Ok(None) };
    if matches!(name, "app_user_verify" | "app_user_send_verification") {
        anyhow::ensure!(owner.session, "Verifying users requires the owner's browser session.");
    }
    if name == "app_user_enter" {
        anyhow::ensure!(
            owner.session,
            "app_user_enter signs a browser in to the app, so it takes the owner's own browser session. A delegated token cannot call it."
        );
    }
    let scope = match (name, access) {
        ("database_execute", _) => {
            if database_read_operation(a["operation"].as_str().unwrap_or_default()) {
                "read"
            } else {
                "write"
            }
        }
        (_, OwnerToolAccess::Scope(scope) | OwnerToolAccess::BrowserSessionWithScope(scope)) => scope,
        (_, OwnerToolAccess::Any(scopes)) => first_granted_scope(owner, scopes),
        (_, OwnerToolAccess::ModuleConfiguration) => {
            let module = a["module"].as_str().unwrap_or_default();
            kernel::modules::configuration_permission(module)
                .ok_or_else(|| kernel::refusal::refuse("module.unknown", format!("Unknown module {module}.")))?
        }
        _ => "read",
    };
    let project = match name {
        "release_apply" => {
            let (project, applied): (String, bool) = store(state)?
                .query_row(
                    "SELECT project, receipt IS NOT NULL FROM plans WHERE id=?1 AND owner=?2",
                    params![a["planId"].as_str().unwrap_or_default(), owner.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .context("Release plan not found or access denied.")?;
            owned_project(state, owner, &project, scope)?;
            if applied {
                return Ok(None);
            }
            project
        }
        "release_plan" if a.get("buildRef").is_none() => {
            let Some(id) = a["transferId"].as_str() else { return Ok(None) };
            let upload = transfer(state, principal, &json!({"transferId":id}))?;
            let Some(project) = upload["projectId"].as_str() else { return Ok(None) };
            project.to_owned()
        }
        _ => {
            let Some(project) = a["projectId"].as_str() else { return Ok(None) };
            project.to_owned()
        }
    };
    let by_project = matches!(
        name,
        "release_apply" | "release_plan" | "release_read" | "secrets_list" | "secret_set" | "secret_delete"
    ) || (name.starts_with("project_") && !matches!(name, "project_import" | "project_export"))
        || name == "function_candidate_check";
    let deployment = if by_project {
        find_project_deployment(&*state.deployments.read().await, &project)
    } else {
        kernel::deployment_by_id(&state.kernel, &project).await
    };
    if let Some(app) = deployment {
        owned_project(state, owner, &app.project_id, scope)?;
        return Ok(Some(app.id));
    }
    if by_project && state.app_recovery.protects(&project) {
        owned_project(state, owner, &project, scope)?;
        return Ok(Some(project));
    }
    Ok(None)
}

enum ProtectedWrite {
    Available,
    Store,
    Cut,
}

fn protected_write(name: &str, a: &Value) -> Option<ProtectedWrite> {
    use ProtectedWrite::*;
    Some(match name {
        "module_set"
        | "release_apply"
        | "project_import"
        | "contact_email_set"
        | "maintenance_set"
        | "domain_set"
        | "domain_clear"
        | "path_set"
        | "path_clear"
        | "hostname_set"
        | "hostname_clear"
        | "project_sources_save" => Available,
        "project_create" => {
            if a["sourcesTransferId"].is_null() {
                Available
            } else {
                Cut
            }
        }
        "database_execute" => match a["operation"].as_str() {
            Some(operation) if database_read_operation(operation) => return None,
            Some("sql" | "update-cell" | "insert-row" | "delete-row" | "create-backup" | "restore-backup") => Store,
            _ => Cut,
        },
        "secret_set"
        | "secret_delete"
        | "api_keys_create"
        | "api_keys_revoke"
        | "app_user_verify"
        | "app_user_send_verification"
        | "app_user_enter"
        | "app_user_suspend"
        | "app_user_resume"
        | "app_invitations_create"
        | "app_invitation_resend"
        | "app_invitation_revoke" => Store,
        _ => return None,
    })
}

#[cfg(test)]
mod recovery_write_tests {
    use super::{ProtectedWrite, protected_write};
    use serde_json::json;

    #[test]
    fn protected_apps_reject_unpublished_owner_writes_and_keep_reads_open() {
        for tool in ["release_apply", "project_import", "module_set", "project_sources_save"] {
            assert!(matches!(protected_write(tool, &json!({})), Some(ProtectedWrite::Available)), "{tool}");
        }
        for tool in ["secret_set", "app_user_suspend", "app_user_verify", "app_user_send_verification"] {
            assert!(matches!(protected_write(tool, &json!({})), Some(ProtectedWrite::Store)), "{tool}");
        }
        assert!(matches!(
            protected_write("database_execute", &json!({"operation":"sql"})),
            Some(ProtectedWrite::Store)
        ));
        assert!(protected_write("database_execute", &json!({"operation":"inspect"})).is_none());
        assert!(protected_write("database_execute", &json!({"operation":"query"})).is_none());
        for tool in [
            "project_delete",
            "project_inspect",
            "release_plan",
            "ftps_device_create",
            "ftps_device_rotate",
            "ftps_credential_revoke",
        ] {
            assert!(protected_write(tool, &json!({})).is_none(), "{tool}");
        }
    }
}

pub(super) fn inviter_email(state: &Konae, owner_id: &str) -> Option<String> {
    let db = kernel::installation::database::open_with_flags(
        state.data_root.join("konae.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    db.query_row("SELECT email FROM app_users WHERE id = ?1", [owner_id], |row| row.get(0)).optional().ok().flatten()
}

fn sign_in_methods_value(state: &Konae, deployment: &Deployment) -> Result<Value> {
    let client = super::google::client_set(state, deployment)?;
    let mut offered = deployment.sign_in_methods.clone();
    if !super::google::offered(state, deployment) {
        offered.retain(|method| *method != SignInMethod::Google);
    }
    let mut value = json!({
        "deploymentId": deployment.id,
        "visibility": if kernel::is_private(deployment) { "private" } else { "public" },
        "methods": deployment.sign_in_methods,
        "offered": offered,
        "passkeyOrigin": kernel::domain::passkey_url(state,deployment),
        "googleClient": {"clientIdSet": client.id, "clientSecretSet": client.secret},
        "redirectUris": super::google::redirect_uris(state, deployment),
    });
    if deployment.sign_in_methods.contains(&SignInMethod::Google) && !client.complete() {
        value["notice"] = json!(GOOGLE_CLIENT_MISSING);
    }
    Ok(value)
}

const GOOGLE_CLIENT_MISSING: &str = "This app asks for Google sign-in, but its Google client ID and client secret are not set on this installation, so its sign-in page omits Google. Set both, and add this app's redirect URIs to the Google client. Until then, people who signed in with Google sign in with a password, or set one with Forgot your password.";

async fn owner_config(State(state): State<Konae>, headers: HeaderMap) -> Response {
    if !super::owners::oauth::valid_owner_host(&state, &headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    match super::owners::clerk::ClerkConfig::from_env() {
        Ok(Some(config)) => Json(json!({"mode":"clerk","publishableKey":config.publishable_key})).into_response(),
        Ok(None) => {
            let editor = state.serves_editor_on(&headers);

            let mail = std::env::var("KONAE_MAIL_TRANSPORT").unwrap_or_default();

            let local = url::Url::parse(&state.public_origin)
                .ok()
                .and_then(|u| u.host_str().map(crate::is_local_host))
                .unwrap_or(false);
            let default_key = local && state.setup_key == crate::DEFAULT_SETUP_KEY;
            Json(json!({"mode":"local","passkeyOrigin":super::owners::passkeys::editor_origin(&state),"admission":super::owners::admission::mode(&state).as_str(),"emailVerificationRequired":state.accounts.verification == auth::Verification::Required,"editor":editor,"mailToFile":mail == "development","defaultSetupKey":default_key.then_some(crate::DEFAULT_SETUP_KEY)})).into_response()
        }
        Err(_) => error(StatusCode::SERVICE_UNAVAILABLE, "Owner identity is not configured."),
    }
}

pub(super) async fn owner_session(State(state): State<Konae>, headers: HeaderMap) -> Response {
    if !super::owners::oauth::valid_owner_host(&state, &headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let owner = match authenticate_owner(&state, &headers) {
        Ok(owner) => owner,
        Err(failure) => return owner_unavailable(&failure),
    };
    let body = match owner {
        Some(owner) => json!({"signedIn": true, "ownerId": owner.id, "displayName": owner.display}),
        None => json!({"signedIn": false}),
    };
    kernel::security::no_store(Json(body))
}

async fn owner_clerk(State(state): State<Konae>, request: Request) -> Result<Response, Response> {
    let headers = request.headers().clone();
    if !same_origin(&headers) || !super::owners::oauth::valid_owner_host(&state, &headers).await {
        return Err(error(StatusCode::FORBIDDEN, "Cross-origin sign-in rejected."));
    }
    let origin = kernel::server::header_text(&headers, header::ORIGIN)
        .ok_or_else(|| error(StatusCode::FORBIDDEN, "Sign-in origin is required."))?;
    let unconfigured = || error(StatusCode::SERVICE_UNAVAILABLE, "Clerk sign-in is not configured.");
    let config = super::owners::clerk::ClerkConfig::from_env().ok().flatten().ok_or_else(unconfigured)?;
    let client = state.guards.client_ip(kernel::request_peer(&request), &headers);
    state.guards.auth_attempt("owner", client, "clerk").map_err(too_many_attempts)?;
    let (body, _): (Value, _) = kernel::server::read_json_payload(
        request,
        20_000,
        || StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        || error(StatusCode::BAD_REQUEST, "Invalid sign-in request."),
    )
    .await?;
    let token = body["token"].as_str().ok_or_else(|| error(StatusCode::BAD_REQUEST, "Sign-in token required."))?;
    let mut db = kernel::installation::database::open_path(state.data_root.join("konae.sqlite"))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    let session = super::owners::clerk::exchange(&mut db, &config, token, origin, (now_ms() / 1000) as i64).map_err(
        |failure| {
            if failure.is::<rusqlite::Error>() {
                return owner_unavailable(&failure);
            }
            error(StatusCode::UNAUTHORIZED, "Sign-in failed or this account has not been admitted to the beta.")
        },
    )?;
    Ok(owner_cookie_response(&state, session, 3600))
}

pub(super) async fn owner_login(State(state): State<Konae>, request: Request) -> Response {
    owner_auth(state, request, false).await.into_response()
}
pub(super) async fn owner_signup(State(state): State<Konae>, request: Request) -> Response {
    owner_auth(state, request, true).await.into_response()
}

async fn owner_passkeys(State(state): State<Konae>, request: Request) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let forbidden = || error(StatusCode::FORBIDDEN, "Use your own Konae session on the editor host.");
    if !headers.contains_key(header::ORIGIN)
        || !same_origin(&headers)
        || !super::owners::oauth::valid_owner_host(&state, &headers).await
        || bearer(&headers).is_some()
    {
        return Err(forbidden());
    }
    let peer = kernel::request_peer(&request);
    let owner = authenticate_owner(&state, &headers).ok().flatten().filter(|o| o.session).ok_or_else(forbidden)?;
    let (a, _): (Value, _) = kernel::server::read_json_payload(request, 4096, forbidden, forbidden).await?;
    let text = |field: &str| a[field].as_str().unwrap_or_default();
    let app = owned_deployment(&state, &owner, text("projectId"), "manage_users").await.map_err(|_| forbidden())?;
    if let Some(message) = kernel::maintenance::pause(&state.data_root, &app.id) {
        return Err(error(StatusCode::SERVICE_UNAVAILABLE, &message));
    }
    if text("action") == "reset" {
        if text("confirm") != text("target") {
            return Err(error(StatusCode::BAD_REQUEST, "Confirm the account ID."));
        }
        let client = state.guards.client_ip(peer, &headers);
        state.guards.auth_attempt("owner", client, &owner.id).map_err(too_many_attempts)?;
        if super::owners::clerk::ClerkConfig::from_env().map_err(|_| forbidden())?.is_some() {
            let cookie = cookie_value(&headers, owner_cookie_name(&state)).ok_or_else(forbidden)?;
            let fresh = store(&state)
                .and_then(|db| super::owners::clerk::recently_authenticated(&db, &cookie, auth::now_seconds()))
                .unwrap_or(false);
            if !fresh {
                return Err(error(StatusCode::FORBIDDEN, "Sign in to Konae again and return within five minutes."));
            }
        } else {
            let password = text("password").to_owned();
            let id = owner.id.clone();
            let auth = super::owners::creator_store(&state);
            blocking(move || auth?.confirm_password(&id, &password)).await.map_err(auth_error)?;
        }
    }
    let result = kernel::passkeys::manage(
        &state,
        &app,
        &owner.id,
        text("action"),
        text("target"),
        text("key"),
        a["email"].as_str().filter(|email| !email.trim().is_empty()),
    )
    .await
    .map_err(|e| error(StatusCode::BAD_REQUEST, &e.to_string()))?;
    Ok(kernel::security::no_store(Json(result)))
}

async fn owner_auth(state: Konae, request: Request, signup: bool) -> Result<Response, Response> {
    match super::owners::clerk::ClerkConfig::from_env() {
        Ok(None) => {}
        Ok(Some(_)) => {
            return Err(error(StatusCode::FORBIDDEN, "Local owner sign-in is disabled on this installation."));
        }
        Err(_) => return Err(error(StatusCode::SERVICE_UNAVAILABLE, "Owner identity is not configured.")),
    }
    let headers = request.headers().clone();
    let peer = kernel::request_peer(&request);
    if !same_origin(&headers) || !super::owners::oauth::valid_owner_host(&state, &headers).await {
        return Err(error(StatusCode::FORBIDDEN, "Owner authentication is unavailable on this origin."));
    }
    let (a, _): (Value, _) = kernel::server::read_json_payload(
        request,
        4096,
        || error(StatusCode::BAD_REQUEST, "Authentication request exceeds limit."),
        || error(StatusCode::BAD_REQUEST, "Expected JSON."),
    )
    .await?;
    let client = state.guards.client_ip(peer, &headers);
    state.guards.auth_attempt("owner", client, a["email"].as_str().unwrap_or("")).map_err(too_many_attempts)?;

    let admission = if signup { Some(super::owners::admission::read(&state, &a).map_err(auth_error)?) } else { None };
    let email = a["email"].as_str().unwrap_or("").to_owned();
    let password = a["password"].as_str().unwrap_or("").to_owned();
    if let Some(admission) = admission.clone().filter(|_| state.accounts.verification == auth::Verification::Required) {
        let page = super::owners::admission::account_link_page(&origin(&state, &headers), a["returnTo"].as_str());
        if let Some(user_id) =
            super::owners::signup_creator(&state, &email, &page, admission, client).await.map_err(auth_error)?
        {
            claim_for_first_owner(&state, &user_id).await;
        }
        return Ok(super::accounts::link_sent());
    }

    let (result, _guard) = if let Some(admission) = admission {
        match blocking(move || auth::NewAccount::prepare(&email, &password)).await {
            Ok(account) => {
                let guard = database_lock(&state, "owner-auth").await;
                let auth = super::owners::creator_store(&state);
                let admit = super::owners::admission::admit(admission);
                (blocking(move || auth?.create_account_admitted(account, admit)).await, Some(guard))
            }
            Err(error_value) => (Err(error_value), None),
        }
    } else {
        let failed_email = email.clone();
        let auth = super::owners::creator_store(&state);
        let result = blocking(move || auth?.login(&email, &password)).await;
        if matches!(result, Err(AuthError::InvalidCredentials)) {
            state.guards.auth_failed("owner", client, &failed_email);
        }
        (result, None)
    };
    match result {
        Ok(session) => {
            if signup {
                claim_for_first_owner(&state, &session.user.user_id).await;
            }
            Ok(owner_session_response(&state, session))
        }
        Err(AuthError::AccountPending) => {
            Err(error(StatusCode::FORBIDDEN, &super::accounts::pending_message(&state, false)))
        }
        Err(e) => Err(auth_error(e)),
    }
}

async fn claim_for_first_owner(state: &Konae, user_id: &str) {
    if let Err(failure) = claim_deployments(state, user_id).await {
        eprintln!("The first owner did not receive the apps already on this installation: {failure:#}");
    }
}

async fn claim_deployments(state: &Konae, user_id: &str) -> Result<()> {
    let deployments = state.deployments.read().await.values().cloned().collect::<Vec<_>>();
    let user_id = user_id.to_owned();
    kernel::installation::database::transaction(state, move |tx| {
        let owners: u64 = tx.query_row("SELECT COUNT(*) FROM app_users", [], |r| r.get(0))?;
        if owners == 1 {
            for d in &deployments {
                tx.execute(
                    "INSERT OR IGNORE INTO projects(id,owner,body) VALUES(?1,?2,?3)",
                    params![
                        d.project_id,
                        user_id,
                        json!({"id":d.project_id,"name":d.project_name,"manifest":d.manifest}).to_string()
                    ],
                )?;
            }
        }
        Ok(())
    })
    .await
}

pub(super) fn owner_session_response(state: &Konae, session: auth::AuthSession) -> Response {
    owner_cookie_response(state, session, 604800)
}

fn owner_cookie_response(state: &Konae, session: auth::AuthSession, max_age: i64) -> Response {
    let cookie = http_only_cookie(owner_cookie_name(state), &session.token, max_age, CookieSameSite::Strict).unwrap();
    kernel::accounts::session_response(session, cookie)
}

fn revoke_owner_session(state: &Konae, token: Option<&str>) -> Result<()> {
    if super::owners::clerk::ClerkConfig::from_env()?.is_some() {
        let db = kernel::installation::database::open_path(state.data_root.join("konae.sqlite"))?;
        super::owners::clerk::revoke(&db, token)?;
    }
    Ok(super::owners::creator_store(state)?.logout(token)?)
}

async fn owner_logout(State(state): State<Konae>, headers: HeaderMap) -> Response {
    if !same_origin(&headers) || !super::owners::oauth::valid_owner_host(&state, &headers).await {
        return error(StatusCode::FORBIDDEN, "Cross-origin logout rejected.");
    }
    let cookie_name = owner_cookie_name(&state);
    let mut response = match revoke_owner_session(&state, cookie_value(&headers, cookie_name).as_deref()) {
        Ok(()) => Json(json!({"result":{"ok":true}})).into_response(),
        Err(failure) => {
            eprintln!("An owner session could not be revoked: {failure:#}");
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "This browser signed out, but the session could not be revoked. Sign in and sign out again.",
            )
        }
    };
    response
        .headers_mut()
        .insert(header::SET_COOKIE, http_only_cookie(cookie_name, "", 0, CookieSameSite::Strict).unwrap());
    kernel::security::no_store(response)
}

async fn owner_page(State(state): State<Konae>, headers: HeaderMap) -> Response {
    if !super::owners::oauth::valid_owner_host(&state, &headers).await {
        return error(StatusCode::FORBIDDEN, "Owner authentication is unavailable on this origin.");
    }
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")],
        super::owners::owner_page::LOGIN.as_str(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_revision_conflicts_match_the_shared_case() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../../kernel/src/source-revision-cases.json")).unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            let refusal = source_revision_refusal(case["observed"].as_u64().unwrap());
            let refusal = refusal.downcast_ref::<super::super::refusal::Refusal>().unwrap();
            assert_eq!(refusal.code, case["code"].as_str().unwrap());
            assert_eq!(refusal.message, case["error"].as_str().unwrap());
        }
    }

    #[tokio::test]
    async fn restored_catalog_requires_the_app_and_its_local_or_hosted_owner() {
        let root = std::env::temp_dir().join(format!("konae-catalog-{}", Uuid::new_v4()));
        crate::Settings::new("notes", "Notes", "notes", &json!({})).write(&root).await.unwrap();
        check_restored_catalog(&root).unwrap();
        assert!(!root.join("konae.sqlite").exists());
        initialize_store(&root).unwrap();
        let db = kernel::installation::database::open(&root).unwrap();
        db.execute("INSERT INTO projects(id,owner,body) VALUES('notes','fixture','{}')", []).unwrap();
        let owners = Connection::open(root.join("konae.sqlite")).unwrap();
        super::super::owners::clerk::install(&owners).unwrap();
        assert!(check_restored_catalog(&root).unwrap_err().to_string().contains("no matching owner"));
        owners
            .execute("INSERT INTO creator_identities(owner,provider,subject) VALUES('fixture','lab','person')", [])
            .unwrap();
        check_restored_catalog(&root).unwrap();
        let suspended = crate::recovery::Entry::new("clerk-owner", None, "fixture", "suspended");
        assert_eq!(crate::recovery::reconcile(&root, &installation(), &[suspended]).unwrap(), 1);
        assert!(owners.query_row("SELECT suspended FROM creator_identities", [], |row| row.get::<_, bool>(0)).unwrap());
        db.execute("UPDATE projects SET id='missing'", []).unwrap();
        assert!(check_restored_catalog(&root).unwrap_err().to_string().contains("no matching app folder"));
        drop((db, owners));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn saved_sources_from_an_older_project_revision_remain_readable() {
        let root = std::env::temp_dir().join(format!("konae-old-sources-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&root).await.unwrap();
        Connection::open(root.join("konae.sqlite")).unwrap().execute_batch(
            "CREATE TABLE projects(id TEXT PRIMARY KEY, owner TEXT NOT NULL, body TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 0);
             INSERT INTO projects(id,owner,body) VALUES('app_existing','o','{}');",
        ).unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        store(&state)
            .unwrap()
            .execute("INSERT INTO projects(id,owner,body,revision,sources) VALUES('app_legacy','o','{}',0,0)", [])
            .unwrap();
        let source = json!({
            "id":"app_legacy", "name":"Legacy", "slug":"legacy", "files":{"index.html":"<main>old source</main>"},
            "directories":[], "manifest":{"version":1,"visibility":"private","runtime":{"database":{"mode":"declared-actions","actions":[]},"auth":{"mode":"required"},"files":{"access":"deployment"}}}, "updatedAt":1
        });
        crate::Settings::new("app_legacy", "Legacy", "legacy", &source["manifest"])
            .write(&state.data_root)
            .await
            .unwrap();
        super::super::sources::write(&state.data_root, "app_legacy", &source).await.unwrap();
        let owner =
            Owner { id: "o".into(), display: None, scopes: vec!["read".into()], projects: vec![], session: false };
        let answer = admin_call(&state, &owner, "owner:o", "project_sources_read", json!({"projectId":"app_legacy"}))
            .await
            .unwrap();
        assert_eq!(answer["revision"], 0);
        assert!(
            answer["transfer"].is_object(),
            "a saved v0.8 source document remains available for the editor to migrate"
        );
        assert_eq!(
            store(&state)
                .unwrap()
                .query_row("SELECT sources FROM projects WHERE id='app_existing'", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn projects_list_batches_saved_metadata_after_project_scope_filtering() {
        let root = std::env::temp_dir().join(format!("konae-project-list-batch-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&root).await.unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let db = store(&state).unwrap();
        for id in ["app_visible", "app_hidden"] {
            db.execute(
                "INSERT INTO projects(id,owner,body,revision,sources) VALUES(?1,'o',?2,3,2)",
                params![id, json!({"id":id,"name":"Registry","slug":id}).to_string()],
            )
            .unwrap();
            let source = json!({
                "id":id,"name":format!("Saved {id}"),"slug":id,
                "files":{"index.html":"<main></main>"},"directories":[],
                "manifest":{"version":1,"visibility":"private"},"updatedAt":9 });
            crate::Settings::new(id, "Settings", id, &source["manifest"]).write(&state.data_root).await.unwrap();
            super::super::sources::write(&state.data_root, id, &source).await.unwrap();
        }
        let owner = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into()],
            projects: vec!["app_visible".into()],
            session: false,
        };

        let legacy = admin_call(&state, &owner, "owner:o", "projects_list", json!({})).await.unwrap();
        assert_eq!(legacy["projects"].as_array().unwrap().len(), 1);
        assert_eq!(legacy["projects"][0]["project"]["id"], "app_visible");
        assert_eq!(
            legacy["projects"][0].as_object().unwrap().len(),
            2,
            "the default response keeps the existing project and revision fields"
        );

        let batched =
            admin_call(&state, &owner, "owner:o", "projects_list", json!({"includeMetadata":true})).await.unwrap();
        assert_eq!(batched["projects"].as_array().unwrap().len(), 1);
        let item = &batched["projects"][0];
        assert_eq!(item["project"]["id"], "app_visible");
        assert_eq!(item["sources"]["name"], "Saved app_visible");
        assert_eq!(item["sourcesRevision"], 2);
        assert!(item["deployment"].is_null());

        let guard = database_lock(&state, "project:app_visible").await;
        let pending = list_projects(&state, &owner, true);
        tokio::pin!(pending);
        tokio::select! {
            biased;
            answer = &mut pending => panic!("list returned before the project lock was released: {answer:?}"),
            _ = std::future::ready(()) => {}
        }
        db.execute("UPDATE projects SET owner='next-owner' WHERE id='app_visible'", []).unwrap();
        drop(guard);
        assert_eq!(pending.await.unwrap()["projects"], json!([]));
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn a_failed_import_release_restores_the_old_sources_and_rows() {
        let root = std::env::temp_dir().join(format!("konae-import-release-failure-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let id = "app_import_failure";
        let deployment: Deployment = serde_json::from_value(json!({
            "id":id,"projectId":id,"projectName":"Import failure","slug":"import-failure","url":"http://import-failure.localhost",
            "createdAt":1,"releasedAt":1,"manifest":{"version":1,"visibility":"private"},"hostname":"import-failure.localhost",
            "actions":"{}","artifactVersion":"v1","signupPolicy":{"mode":"invitation","allowlist":[]},"signInMethods":["password"]
        })).unwrap();
        let old_source = json!({
            "id":id,"name":"Import failure","slug":"import-failure","files":{"index.html":"old source"},"directories":[],
            "manifest":{"version":1,"visibility":"private","runtime":{"database":{"mode":"declared-actions","actions":[]},"auth":{"mode":"required"},"files":{"access":"deployment"}}},"updatedAt":1
        });
        kernel::write_record_for_test(&root, &deployment);
        let dist = crate::layout::dist(&root, id);
        tokio::fs::create_dir_all(&dist).await.unwrap();
        tokio::fs::write(dist.join("index.html"), "published artifact").await.unwrap();
        super::super::sources::write(&state.data_root, id, &old_source).await.unwrap();
        let database = kernel::database_path(&state.kernel, id);
        tokio::fs::create_dir_all(database.parent().unwrap()).await.unwrap();
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch("CREATE TABLE notes(body TEXT); INSERT INTO notes VALUES('old row');")
            .unwrap();

        let backup_id = "injected-release-failure";
        let key = "backup-data-and-sources";
        let backup_root = crate::layout::backups(&state.data_root, id);
        let backup_folder = backup_root.join(key);
        tokio::fs::create_dir_all(&backup_folder).await.unwrap();
        tokio::fs::copy(&database, backup_folder.join("database.sqlite")).await.unwrap();
        tokio::fs::write(backup_folder.join("sources.json"), serde_json::to_vec(&old_source).unwrap()).await.unwrap();
        let record = super::DatabaseBackup {
            id: backup_id.into(),
            label: "Before import".into(),
            created_at: 1,
            size_bytes: 0,
            key: key.into(),
            holds: vec!["data".into(), "sources".into()],
        };
        tokio::fs::write(backup_root.join(format!("{backup_id}.json")), serde_json::to_vec(&record).unwrap())
            .await
            .unwrap();

        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch("DELETE FROM notes; INSERT INTO notes VALUES('imported row');")
            .unwrap();
        let imported_source = json!({"id":id,"name":"Import failure","slug":"import-failure","files":{"index.html":"imported source"},"directories":[],"manifest":old_source["manifest"],"updatedAt":2});
        super::super::sources::write(&state.data_root, id, &imported_source).await.unwrap();
        let backup = record.view();
        state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
        let locks = kernel::import::ProjectImport::lock(&state.kernel, &deployment).await.unwrap();
        let result = crate::copies::Pending::through_catalogue(Box::pin(restore_import_after_release_failure(
            &locks,
            true,
            &backup,
            anyhow::anyhow!("Injected release failure"),
        )))
        .await
        .unwrap();
        let error = result.into_answer().unwrap_err();
        assert_eq!(std::fs::read_dir(root.join(".copy-operations")).unwrap().count(), 0);
        assert!(error.to_string().contains("Injected release failure"));
        let row: String = rusqlite::Connection::open(&database)
            .unwrap()
            .query_row("SELECT body FROM notes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(row, "old row");
        let restored = super::super::sources::read(&state.data_root, id).await.unwrap().unwrap();
        assert_eq!(restored["files"]["index.html"], "old source");

        rusqlite::Connection::open(&database).unwrap().execute("UPDATE notes SET body='new row'", []).unwrap();
        tokio::fs::write(backup_folder.join("release.json"), "{}").await.unwrap();
        let failed = crate::copies::Pending::through_catalogue(Box::pin(restore_import_after_release_failure(
            &locks,
            true,
            &backup,
            anyhow::anyhow!("Injected release failure"),
        )))
        .await;
        let error = match failed {
            Err(error) => error.to_string(),
            Ok(_) => panic!("The damaged publication should stop the restore."),
        };
        assert!(error.contains("Injected release failure"), "{error}");
        assert!(error.contains("Restoring its backup failed"), "{error}");
        let row: String = rusqlite::Connection::open(&database)
            .unwrap()
            .query_row("SELECT body FROM notes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(row, "old row");
        assert!(std::fs::read_dir(root.join(".copy-operations")).unwrap().count() > 0);
        drop(locks);
        let target = root.with_extension("copy");
        let error =
            crate::copies::run_copy(&state, &[crate::copies::Target::Directory(target.clone())]).await.unwrap_err();
        assert!(format!("{error:#}").contains("Unfinished operation"), "{error:#}");
        let _ = tokio::fs::remove_dir_all(target).await;
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn the_path_host_refuses_administration() {
        use tower::ServiceExt;
        let root = std::env::temp_dir().join(format!("konae-path-admin-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let mut state = AppState::for_test(&root);
        state.public_origin = "https://app.konae.es".into();
        state.host_suffix = "konae.es".into();
        state.path_origin = Some("https://konae.es".into());
        let konae = Konae::for_test(state.clone());
        for (path, body) in [
            ("/mcp", json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string()),
            ("/_konae/owner/login", "{}".to_owned()),
        ] {
            let request = Request::builder()
                .method("POST")
                .uri(path)
                .header(header::HOST, "konae.es")
                .header(header::ORIGIN, "https://konae.es")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap();
            let response =
                crate::stack(state.clone(), crate::owner_routes(konae.clone())).oneshot(request).await.unwrap();
            assert_eq!(response.status(), 403, "{path}");
        }
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn an_expired_token_says_it_expired() {
        use tower::ServiceExt;
        let root = std::env::temp_dir().join(format!("konae-expired-token-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let mut state = AppState::for_test(&root);
        state.public_origin = "https://app.konae.es".into();
        state.host_suffix = "konae.es".into();
        let konae = Konae::for_test(state.clone());
        let expired = 1_700_000_000_000u64;
        let db = store(&konae).unwrap();
        for (token, audience, client) in [
            ("lb_cli", None, None),
            ("lb_oauth", Some("https://app.konae.es/mcp"), Some("client-1")),
            ("lb_elsewhere", Some("https://other.example/mcp"), Some("client-1")),
        ] {
            db.execute(
                "INSERT INTO credentials(hash,owner,scopes,projects,expires,audience,client) VALUES(?1,'o','[\"read\"]','[]',?2,?3,?4)",
                params![digest(token.as_bytes()), expired, audience, client],
).unwrap();
        }
        let call = |token: &'static str| {
            let request = Request::builder()
                .method("POST")
                .uri("/mcp")
                .header(header::HOST, "app.konae.es")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .body(Body::from(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string()))
                .unwrap();
            crate::stack(state.clone(), crate::owner_routes(konae.clone())).oneshot(request)
        };
        let read = |response: Response| async move {
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            let challenge = response.headers()[header::WWW_AUTHENTICATE].to_str().unwrap().to_owned();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
            (challenge, serde_json::from_slice::<Value>(&body).unwrap()["error"].as_str().unwrap().to_owned())
        };
        let (challenge, unknown) = read(call("lb_unknown").await.unwrap()).await;
        assert_eq!(challenge, "Bearer resource_metadata=\"https://app.konae.es/.well-known/oauth-protected-resource\"");
        assert_eq!(unknown, "Sign in to use Konae MCP.");
        assert_eq!(read(call("lb_elsewhere").await.unwrap()).await, (challenge.clone(), unknown.clone()));
        let (cli_challenge, cli) = read(call("lb_cli").await.unwrap()).await;
        assert_eq!(cli_challenge, challenge);
        assert_eq!(
            cli,
            "This Konae token expired at 2023-11-14 22:13 UTC. Run konae login for a new CLI credential, reconnect the MCP client, or sign in as the owner at https://app.konae.es/_konae/owner/login."
        );
        assert!(!cli.contains("last 24 hours"));
        let (oauth_challenge, oauth) = read(call("lb_oauth").await.unwrap()).await;
        assert_eq!(oauth_challenge, challenge);
        assert_eq!(
            oauth,
            "This Konae sign-in expired at 2023-11-14 22:13 UTC. Run konae login --browser for the CLI, or reconnect your MCP client; either opens https://app.konae.es/_konae/owner/login."
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    /// A domain or path tool reads with read and changes with publish.
    #[tokio::test]
    async fn a_reader_reads_but_cannot_set_a_domain_or_a_path() {
        let root = std::env::temp_dir().join(format!("konae-tool-scope-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let body = json!({
            "project": {"id": "app_scope", "name": "Scope", "slug": "scope", "manifest": {},
                "files": {"actions.json": "{\"version\":1,\"actions\":{}}", "schema.sql": ""}},
            "visibility": "public",
            "artifact": {"version": 1, "entrypoint": "index.html", "files": {"index.html": "<p>shell</p>"}}
        });
        assert_eq!(deploy(&state, body.to_string().as_bytes()).await.status(), StatusCode::OK);
        store(&state).unwrap().execute("INSERT INTO projects(id,owner,body) VALUES('app_scope','o','{}')", []).unwrap();
        let id = state.deployments.read().await.values().next().unwrap().id.clone();
        let reader =
            Owner { id: "o".into(), display: None, scopes: vec!["read".into()], projects: vec![], session: false };
        for name in ["domain_read", "path_read"] {
            admin_call(&state, &reader, "owner:o", name, json!({"projectId": id})).await.unwrap();
        }
        for (name, arguments) in [
            ("domain_set", json!({"projectId": id, "hostname": "scope.example.org"})),
            ("path_set", json!({"projectId": id, "enabled": true})),
            ("hostname_set", json!({"projectId": id, "name": "scope-two"})),
        ] {
            let refused = admin_call(&state, &reader, "owner:o", name, arguments).await.unwrap_err().to_string();
            assert_eq!(refused, "Permission denied for publish.", "{name}");
        }
        // A publisher moves the generated hostname, and project_inspect reads the new url back.
        let publisher = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into(), "publish".into()],
            projects: vec![],
            session: false,
        };
        let moved =
            admin_call(&state, &publisher, "owner:o", "hostname_set", json!({"projectId": id, "name": "scope-two"}))
                .await
                .unwrap();
        assert_eq!(moved["changed"], true);
        let inspected = admin_call(&state, &publisher, "owner:o", "project_inspect", json!({"projectId": "app_scope"}))
            .await
            .unwrap();
        assert_eq!(inspected["deployment"]["hostname"], moved["hostname"]);
        assert_eq!(inspected["deployment"]["url"], moved["url"]);
        assert!(moved["hostname"].as_str().unwrap().starts_with("scope-two."), "{moved}");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn setting_changed_redacts_current_value_without_read_permission() {
        let root = std::env::temp_dir().join(format!("konae-setting-redaction-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let body = json!({"project":{"id":"app_redact","name":"Redact","slug":"redact","manifest":{},"files":{"actions.json":"{\"version\":1,\"actions\":{}}","schema.sql":""}},"visibility":"public","artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<title>Redact</title>"}}});
        assert_eq!(deploy(&state, body.to_string().as_bytes()).await.status(), StatusCode::OK);
        store(&state)
            .unwrap()
            .execute("INSERT INTO projects(id,owner,body) VALUES('app_redact','o','{}')", [])
            .unwrap();
        let publish =
            Owner { id: "o".into(), display: None, scopes: vec!["publish".into()], projects: vec![], session: false };
        let publish_and_read = Owner { scopes: vec!["publish".into(), "read".into()], ..publish.clone() };
        for (tool, arguments) in [
            (
                "contact_email_set",
                json!({"projectId":"app_redact","email":"new@example.test","expected":"stale@example.test"}),
            ),
            ("hostname_set", json!({"projectId":"app_redact","name":"new-host","expected":"stale.localhost"})),
            ("maintenance_set", json!({"projectId":"app_redact","on":true,"expected":true})),
        ] {
            for (owner, contains_value) in [(&publish, false), (&publish_and_read, true)] {
                let error = admin_call(&state, owner, "owner:o", tool, arguments.clone()).await.unwrap_err();
                let refusal = error.downcast_ref::<crate::refusal::Refusal>().unwrap();
                assert_eq!(refusal.code, "setting.changed", "{tool}");
                assert_eq!(refusal.message.contains("Its current value is "), contains_value, "{tool}");
            }
        }
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn module_tools_read_back_changes_and_refuse_stale_or_unauthorized_writes() {
        let root = std::env::temp_dir().join(format!("konae-module-tools-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let body = json!({
            "project":{"id":"app_modules","name":"Modules","slug":"modules","manifest":{},"files":{"actions.json":"{\"version\":1,\"actions\":{}}","schema.sql":""}},
            "visibility":"public","artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<title>Modules</title>"}}
        });
        assert_eq!(deploy(&state, body.to_string().as_bytes()).await.status(), StatusCode::OK);
        store(&state)
            .unwrap()
            .execute("INSERT INTO projects(id,owner,body) VALUES('app_modules','o','{}')", [])
            .unwrap();
        let publisher = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into(), "publish".into(), "manage_users".into()],
            projects: vec![],
            session: false,
        };
        let reader = Owner { scopes: vec!["read".into()], ..publisher.clone() };
        let before = admin_call(&state, &publisher, "owner:o", "modules_read", json!({"projectId":"app_modules"}))
            .await
            .unwrap();
        admin_call(
            &state,
            &publisher,
            "owner:o",
            "module_set",
            json!({"projectId":"app_modules","module":"auth","on":true}),
        )
        .await
        .unwrap();
        let auth_on = admin_call(&state, &publisher, "owner:o", "modules_read", json!({"projectId":"app_modules"}))
            .await
            .unwrap();
        let file_state = auth_on["modules"]["files"]["state"].clone();
        admin_call(&state, &publisher, "owner:o", "module_set", json!({"projectId":"app_modules","module":"files","on":true,"options":{"fileAccess":"app-users"},"expected":file_state})).await.unwrap();
        let files_after = admin_call(&state, &publisher, "owner:o", "modules_read", json!({"projectId":"app_modules"}))
            .await
            .unwrap();
        assert_eq!(files_after["modules"]["files"]["state"]["on"], true);
        assert_eq!(files_after["modules"]["files"]["state"]["fileAccess"], "app-users");
        assert_eq!(
            state.deployments.read().await.values().find(|item| item.id == "app_modules").unwrap().modules["files"]["fileAccess"],
            "app-users"
        );
        let expected = before["modules"]["seo"]["state"].clone();
        for on in [json!("on"), Value::Null] {
            let failure = admin_call(
                &state,
                &publisher,
                "owner:o",
                "module_set",
                json!({
                    "projectId":"app_modules","module":"seo","on":on,
                    "options":{"canonical":"path"},"expected":expected,
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(failure.downcast_ref::<crate::refusal::Refusal>().unwrap().code, "module.option-invalid");
            let actual = admin_call(&state, &publisher, "owner:o", "modules_read", json!({"projectId":"app_modules"}))
                .await
                .unwrap();
            assert_eq!(actual["modules"]["seo"]["state"], expected);
        }
        admin_call(&state, &publisher, "owner:o", "module_set", json!({"projectId":"app_modules","module":"seo","on":true,"options":{"canonical":"path"},"expected":expected})).await.unwrap();
        let after = admin_call(&state, &publisher, "owner:o", "modules_read", json!({"projectId":"app_modules"}))
            .await
            .unwrap();
        assert_eq!(after["modules"]["seo"]["state"]["on"], true);
        assert_eq!(after["modules"]["seo"]["state"]["canonical"], "path");
        assert_eq!(
            state.deployments.read().await.values().find(|item| item.id == "app_modules").unwrap().modules["seo"]["canonical"],
            "path"
        );
        assert_eq!(after["modules"]["actions"]["state"]["on"], false);
        assert_eq!(after["modules"]["actions"]["switch"], true);
        let stale = admin_call(
            &state,
            &publisher,
            "owner:o",
            "module_set",
            json!({"projectId":"app_modules","module":"seo","on":false,"expected":expected}),
        )
        .await
        .unwrap_err();
        let refusal = stale.downcast_ref::<crate::refusal::Refusal>().unwrap();
        assert_eq!(refusal.code, "module.changed");
        let denied = admin_call(
            &state,
            &reader,
            "owner:o",
            "module_set",
            json!({"projectId":"app_modules","module":"seo","on":false}),
        )
        .await
        .unwrap_err()
        .to_string();
        assert_eq!(denied, "Permission denied for publish.");

        let project = json!({"projectId":"app_modules"});
        let guide =
            admin_call(&state, &publisher, "owner:o", "platform_guide", json!({"topic":"pieces"})).await.unwrap();
        let setup = &guide["moduleSetup"];
        assert!(setup["ftps"]["operator"].as_str().unwrap().contains("ftp.json"));
        assert!(setup["ftps"]["declare"].as_str().unwrap().contains("kind device"));
        assert!(setup["ftps"]["credentials"].as_str().unwrap().contains("ftps_device_rotate"));
        assert!(setup["ftps"]["portable"].as_str().unwrap().contains("konae pull and export"));
        for module in ["documents", "mcp", "file-intake"] {
            let expected = after["modules"][module]["state"].clone();
            let args = json!({"projectId":"app_modules", "module":module, "on":true, "expected":expected});
            let error = admin_call(&state, &publisher, "owner:o", "module_set", args).await.unwrap_err();
            assert_eq!(error.downcast_ref::<crate::refusal::Refusal>().unwrap().code, "module.requires");
        }
        let mut current = after;
        for module in ["actions", "documents", "mcp", "file-intake"] {
            let expected = current["modules"][module]["state"].clone();
            let args = json!({"projectId":"app_modules", "module":module, "on":true, "expected":expected});
            admin_call(&state, &publisher, "owner:o", "module_set", args).await.unwrap();
            current = admin_call(&state, &publisher, "owner:o", "modules_read", project.clone()).await.unwrap();
            assert_eq!(current["modules"][module]["state"]["on"], true, "{module}");
            if module != "actions" {
                assert!(setup[module]["declare"].is_string(), "{module}");
                assert!(setup[module]["verify"].is_string(), "{module}");
            }
        }
        assert!(current["modules"].get("ftps").is_none());
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn file_api_key_creation_requires_files_but_not_http() {
        let root = std::env::temp_dir().join(format!("konae-api-key-http-module-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let owner = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into(), "publish".into(), "manage_users".into()],
            projects: vec![],
            session: false,
        };
        let body = json!({"project":{"id":"api_key_http","name":"API key HTTP","slug":"api-key-http","manifest":{"version":1,"visibility":"public"},"files":{"actions.json":"{\"version\":1,\"actions\":{}}","schema.sql":""}},"visibility":"public","artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<title>Keys</title>"}}});
        assert_eq!(deploy(&state, body.to_string().as_bytes()).await.status(), StatusCode::OK);
        store(&state)
            .unwrap()
            .execute("INSERT INTO projects(id,owner,body) VALUES('api_key_http','o','{}')", [])
            .unwrap();
        let before =
            admin_call(&state, &owner, "owner:o", "modules_read", json!({"projectId":"api_key_http"})).await.unwrap();
        admin_call(
            &state,
            &owner,
            "owner:o",
            "module_set",
            json!({"projectId":"api_key_http","module":"auth","on":true,"expected":before["modules"]["auth"]["state"]}),
        )
        .await
        .unwrap();
        let before =
            admin_call(&state, &owner, "owner:o", "modules_read", json!({"projectId":"api_key_http"})).await.unwrap();
        admin_call(&state, &owner, "owner:o", "module_set", json!({"projectId":"api_key_http","module":"files","on":true,"expected":before["modules"]["files"]["state"]})).await.unwrap();
        let current =
            admin_call(&state, &owner, "owner:o", "modules_read", json!({"projectId":"api_key_http"})).await.unwrap();
        assert_eq!(current["modules"]["http"]["state"]["on"], false);
        let created = admin_call(
            &state,
            &owner,
            "owner:o",
            "api_keys_create",
            json!({"projectId":"api_key_http","name":"Files key","actions":[],"files":["public"]}),
        )
        .await
        .unwrap();
        let current =
            admin_call(&state, &owner, "owner:o", "modules_read", json!({"projectId":"api_key_http"})).await.unwrap();
        admin_call(&state, &owner, "owner:o", "module_set", json!({"projectId":"api_key_http","module":"files","on":false,"expected":current["modules"]["files"]["state"]})).await.unwrap();
        let refused = admin_call(
            &state,
            &owner,
            "owner:o",
            "api_keys_create",
            json!({"projectId":"api_key_http","name":"Blocked","files":["public"]}),
        )
        .await
        .unwrap_err();
        assert!(refused.to_string().contains("Module files is off."));
        assert_eq!(
            admin_call(&state, &owner, "owner:o", "api_keys_list", json!({"projectId":"api_key_http"})).await.unwrap()
                ["keys"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        admin_call(
            &state,
            &owner,
            "owner:o",
            "api_keys_revoke",
            json!({"projectId":"api_key_http","keyId":created["keyId"]}),
        )
        .await
        .unwrap();
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn actions_cannot_be_turned_off_while_an_action_feature_is_declared() {
        let root = std::env::temp_dir().join(format!("konae-actions-in-use-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let owner = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into(), "publish".into()],
            projects: vec![],
            session: false,
        };
        let body = json!({"project":{"id":"app_actions_in_use","name":"Actions in use","slug":"actions-in-use","manifest":{},"files":{"actions.json":"{\"version\":1,\"actions\":{}}","schema.sql":""}},"visibility":"public","initialModules":{"actions":{"on":true}},"artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<title>Actions</title>"}}});
        assert_eq!(deploy(&state, body.to_string().as_bytes()).await.status(), StatusCode::OK);
        store(&state)
            .unwrap()
            .execute("INSERT INTO projects(id,owner,body) VALUES('app_actions_in_use','o','{}')", [])
            .unwrap();
        let cases = [
            ("route", json!({"kind":"query","access":"anonymous","http":{"method":"GET","path":"/route"}})),
            ("call", json!({"kind":"call","method":"POST","url":"https://example.test/hook"})),
            ("schedule", json!({"kind":"mutation","access":"anonymous","schedule":{"every":"5m"}})),
            (
                "notice",
                json!({"kind":"mutation","access":"anonymous","notify":{"to":"owner","subject":"Changed","body":"Changed"}}),
            ),
            (
                "page path",
                json!({"kind":"query","access":"anonymous","page":{"path":"/notes/:slug","file":"note.html"}}),
            ),
            ("authenticated access", json!({"kind":"query","access":"authenticated"})),
        ];
        for (index, (label, action)) in cases.into_iter().enumerate() {
            let name = format!("feature_{index}");
            let actions = json!({"version":1,"actions":{name:action}});
            tokio::fs::write(
                crate::layout::sources(&state.data_root, "app_actions_in_use").join("actions.json"),
                serde_json::to_vec(&actions).unwrap(),
            )
            .await
            .unwrap();
            let record = kernel::layout::record(&state.data_root, "app_actions_in_use");
            let mut installed: Value = serde_json::from_slice(&tokio::fs::read(&record).await.unwrap()).unwrap();
            installed["actions"] = json!(serde_json::to_string(&actions).unwrap());
            tokio::fs::write(&record, serde_json::to_vec(&installed).unwrap()).await.unwrap();
            let current =
                admin_call(&state, &owner, "owner:o", "modules_read", json!({"projectId":"app_actions_in_use"}))
                    .await
                    .unwrap();
            let error = admin_call(&state, &owner, "owner:o", "module_set", json!({"projectId":"app_actions_in_use","module":"actions","on":false,"expected":current["modules"]["actions"]["state"]})).await.unwrap_err();
            let refusal = error.downcast_ref::<kernel::refusal::Refusal>().unwrap();
            assert_eq!(refusal.code, "module.in-use", "{label}");
            assert!(
                refusal.message.contains("Module actions is in use by actions.json"),
                "{label}: {}",
                refusal.message
            );
        }
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn first_release_persists_inferred_files_state_for_missing_and_partial_initial_modules() {
        use base64::Engine;
        use sha2::Digest;
        let root = std::env::temp_dir().join(format!("konae-first-files-release-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let owner = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into(), "write".into(), "publish".into()],
            projects: vec![],
            session: false,
        };
        for (id, initial_modules) in
            [("app_first_files_none", None), ("app_first_files_partial", Some(json!({"seo":{"on":false}})))]
        {
            admin_call(&state, &owner, "owner:o", "project_create", json!({"projectId":id,"name":"Files first release","slug":id,"manifest":{"version":1,"visibility":"public"}})).await.unwrap();
            let mut payload = json!({
                "project":{"id":id,"name":"Files first release","slug":id,"manifest":{"version":1,"visibility":"public"},"files":{"actions.json":"{\"version\":1,\"actions\":{\"notes.list\":{\"kind\":\"query\",\"access\":\"anonymous\",\"statement\":\"SELECT 1 AS n LIMIT 1\",\"bindings\":[]}}}","schema.sql":""}},
                "visibility":"public","artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<script>miniapp.files.upload()</script>"}}
            });
            if let Some(modules) = initial_modules {
                payload["initialModules"] = modules;
            }
            let bytes = serde_json::to_vec(&payload).unwrap();
            let digest = hex::encode(sha2::Sha256::digest(&bytes));
            let transfer = transfer_call(
                &state.kernel,
                "owner:o",
                "transfer_begin",
                &json!({"projectId":id,"size":bytes.len(),"sha256":digest}),
                false,
            )
            .await
            .unwrap();
            let transfer_id = transfer["transferId"].as_str().unwrap();
            transfer_call(&state.kernel, "owner:o", "transfer_write", &json!({"transferId":transfer_id,"offset":0,"data":base64::engine::general_purpose::STANDARD.encode(&bytes)}), false).await.unwrap();
            transfer_call(&state.kernel, "owner:o", "transfer_complete", &json!({"transferId":transfer_id}), false)
                .await
                .unwrap();
            let plan = admin_call(
                &state,
                &owner,
                "owner:o",
                "release_plan",
                json!({"transferId":transfer_id,"observedSourcesRevision":0}),
            )
            .await
            .unwrap();
            admin_call(&state, &owner, "owner:o", "release_apply", json!({"planId":plan["planId"]})).await.unwrap();
            let deployment =
                state.deployments.read().await.values().find(|deployment| deployment.id == id).unwrap().clone();
            assert_eq!(deployment.modules["files"]["on"], true, "{id}");
            assert_eq!(deployment.modules["actions"]["on"], true, "{id}");
            let settings = crate::Settings::read(&state.data_root, id).unwrap();
            assert_eq!(settings.modules["files"]["on"], true, "{id}");
            assert_eq!(settings.modules["actions"]["on"], true, "{id}");
            let reloaded = kernel::load_deployments(&state.data_root, "http://localhost").await.unwrap();
            assert_eq!(
                reloaded.values().find(|deployment| deployment.id == id).unwrap().modules["files"]["on"],
                true,
                "{id}"
            );
            assert_eq!(
                reloaded.values().find(|deployment| deployment.id == id).unwrap().modules["actions"]["on"],
                true,
                "{id}"
            );
            let read = admin_call(&state, &owner, "owner:o", "modules_read", json!({"projectId":id})).await.unwrap();
            let expected = read["modules"]["seo"]["state"].clone();
            admin_call(
                &state,
                &owner,
                "owner:o",
                "module_set",
                json!({"projectId":id,"module":"seo","on":true,"expected":expected}),
            )
            .await
            .unwrap();
        }
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn first_release_persists_inferred_module_state_in_memory_and_on_disk() {
        use base64::Engine;
        use sha2::Digest;
        let root = std::env::temp_dir().join(format!("konae-first-actions-release-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let owner = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into(), "write".into(), "publish".into()],
            projects: vec![],
            session: false,
        };
        for (id, actions, schema, expected_actions, expected_http, expected_calls) in [
            (
                "app_first_actions_on",
                r#"{"version":1,"actions":{"notes.list":{"kind":"query","access":"anonymous","statement":"SELECT 1 AS n LIMIT 1","bindings":[]}}}"#,
                "",
                true,
                false,
                false,
            ),
            ("app_first_actions_off", r#"{"version":1,"actions":{}}"#, "", false, false, false),
            (
                "app_first_http_on",
                r#"{"version":1,"actions":{"hooks.receive":{"kind":"mutation","access":"anonymous","statement":"INSERT INTO events (name) VALUES (?1)","bindings":[{"source":"input","key":"name","type":"string"}],"http":{"method":"POST","path":"/hooks/events"}}}}"#,
                "CREATE TABLE IF NOT EXISTS events(name TEXT);",
                true,
                true,
                false,
            ),
            (
                "app_first_calls_on",
                r#"{"version":1,"actions":{"notice.send":{"kind":"call","access":"anonymous","bindings":[],"method":"POST","url":"https://example.test/hooks/events"}}}"#,
                "",
                true,
                false,
                true,
            ),
        ] {
            admin_call(&state, &owner, "owner:o", "project_create", json!({"projectId":id,"name":"First actions release","slug":id,"manifest":{"version":1,"visibility":"public"}})).await.unwrap();
            let payload = json!({
                "project":{"id":id,"name":"First actions release","slug":id,"manifest":{"version":1,"visibility":"public"},"files":{"actions.json":actions,"schema.sql":schema}},
                "visibility":"public","artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<!doctype html><title>Static</title>"}}
            });
            let bytes = serde_json::to_vec(&payload).unwrap();
            let digest = hex::encode(sha2::Sha256::digest(&bytes));
            let transfer = transfer_call(
                &state.kernel,
                "owner:o",
                "transfer_begin",
                &json!({"projectId":id,"size":bytes.len(),"sha256":digest}),
                false,
            )
            .await
            .unwrap();
            let transfer_id = transfer["transferId"].as_str().unwrap();
            transfer_call(&state.kernel, "owner:o", "transfer_write", &json!({"transferId":transfer_id,"offset":0,"data":base64::engine::general_purpose::STANDARD.encode(&bytes)}), false).await.unwrap();
            transfer_call(&state.kernel, "owner:o", "transfer_complete", &json!({"transferId":transfer_id}), false)
                .await
                .unwrap();
            let plan = admin_call(
                &state,
                &owner,
                "owner:o",
                "release_plan",
                json!({"transferId":transfer_id,"observedSourcesRevision":0}),
            )
            .await
            .unwrap();
            admin_call(&state, &owner, "owner:o", "release_apply", json!({"planId":plan["planId"]})).await.unwrap();
            assert_eq!(
                state.deployments.read().await.values().find(|deployment| deployment.id == id).unwrap().modules["actions"]
                    ["on"],
                expected_actions,
                "memory actions {id}"
            );
            assert_eq!(
                crate::Settings::read(&state.data_root, id).unwrap().modules["actions"]["on"],
                expected_actions,
                "disk actions {id}"
            );
            let reloaded = kernel::load_deployments(&state.data_root, "http://localhost").await.unwrap();
            assert_eq!(
                reloaded.values().find(|deployment| deployment.id == id).unwrap().modules["actions"]["on"],
                expected_actions,
                "reload actions {id}"
            );
            for (module, expected) in [("http", expected_http), ("calls", expected_calls)] {
                assert_eq!(
                    state.deployments.read().await.values().find(|deployment| deployment.id == id).unwrap().modules
                        [module]["on"],
                    expected,
                    "memory {module} {id}"
                );
                assert_eq!(
                    crate::Settings::read(&state.data_root, id).unwrap().modules[module]["on"],
                    expected,
                    "disk {module} {id}"
                );
                assert_eq!(
                    reloaded.values().find(|deployment| deployment.id == id).unwrap().modules[module]["on"],
                    expected,
                    "reload {module} {id}"
                );
            }
            let read = admin_call(&state, &owner, "owner:o", "modules_read", json!({"projectId":id})).await.unwrap();
            let expected = read["modules"]["actions"]["state"].clone();
            admin_call(
                &state,
                &owner,
                "owner:o",
                "module_set",
                json!({"projectId":id,"module":"actions","on":expected_actions,"expected":expected}),
            )
            .await
            .unwrap();
        }
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn project_create_normalizes_legacy_file_access_on_both_metadata_inputs() {
        use base64::Engine;
        use sha2::Digest;
        let root = std::env::temp_dir().join(format!("konae-create-file-access-{}", Uuid::new_v4()));
        let (kernel_state, _) = kernel::tests::login_test_state(&root, "public").await;
        let state = Konae::for_test(kernel_state);
        let owner = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into(), "write".into()],
            projects: vec![],
            session: false,
        };
        let source = json!({"id":"app_legacy_access","name":"Legacy access","slug":"legacy-access","files":{"index.html":"<main>Legacy</main>"},"directories":[],"manifest":{"version":1,"visibility":"public","fileAccess":"app-users"},"updatedAt":1});
        let bytes = serde_json::to_vec(&source).unwrap();
        let digest = hex::encode(sha2::Sha256::digest(&bytes));
        let transfer = transfer_call(
            &state.kernel,
            "owner:o",
            "transfer_begin",
            &json!({"projectId":null,"size":bytes.len(),"sha256":digest}),
            false,
        )
        .await
        .unwrap();
        let transfer_id = transfer["transferId"].as_str().unwrap();
        transfer_call(&state.kernel, "owner:o", "transfer_write", &json!({"transferId":transfer_id,"offset":0,"data":base64::engine::general_purpose::STANDARD.encode(&bytes)}), false).await.unwrap();
        transfer_call(&state.kernel, "owner:o", "transfer_complete", &json!({"transferId":transfer_id}), false)
            .await
            .unwrap();
        admin_call(&state, &owner, "owner:o", "project_create", json!({"projectId":"app_legacy_access","name":"Legacy access","slug":"legacy-access","manifest":{"version":1,"visibility":"public","fileAccess":"app-users"},"sourcesTransferId":transfer_id})).await.unwrap();
        let saved = super::super::sources::read(&state.data_root, "app_legacy_access").await.unwrap().unwrap();
        assert!(saved["manifest"].get("fileAccess").is_none());
        assert_eq!(saved["files"]["index.html"], "<main>Legacy</main>");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn functions_project_import_keeps_draft_and_restores_compiled_source_backups() {
        use base64::Engine;
        use sha2::Digest;
        async fn upload(state: &Konae, payload: &Value, id: &str) -> String {
            let bytes = serde_json::to_vec(payload).unwrap();
            let created = transfer_call(
                &state.kernel,
                "owner:o",
                "transfer_begin",
                &json!({"projectId":id,"size":bytes.len(),"sha256":hex::encode(sha2::Sha256::digest(&bytes))}),
                false,
            )
            .await
            .unwrap();
            let transfer = created["transferId"].as_str().unwrap();
            transfer_call(&state.kernel, "owner:o", "transfer_write", &json!({"transferId":transfer,"offset":0,"data":base64::engine::general_purpose::STANDARD.encode(bytes)}), false).await.unwrap();
            transfer_call(&state.kernel, "owner:o", "transfer_complete", &json!({"transferId":transfer}), false)
                .await
                .unwrap();
            transfer.into()
        }
        let root = std::env::temp_dir().join(format!("konae-functions-import-door-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let owner = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into(), "write".into(), "publish".into()],
            projects: vec![],
            session: false,
        };
        let id = "function_import";
        admin_call(
            &state,
            &owner,
            "owner:o",
            "project_create",
            json!({"projectId":id,"name":"Functions","slug":id,"manifest":{"version":1,"visibility":"public"}}),
        )
        .await
        .unwrap();
        let manifest = json!({"version":1,"functions":{"hello":{"entry":"functions/hello.ts","mount":"/api/hello","methods":["GET"],"access":"anonymous","actions":[]}}});
        let mut payload = json!({"project":{"id":id,"name":"Functions","slug":id,"manifest":{"version":1,"visibility":"public"},"files":{"functions.json":manifest.to_string(),"functions/hello.ts":"export function handle() { return new Response('A'); }"}},"visibility":"public","artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<p>A</p>"}},"serverArtifact":{"version":1,"abi":"konae-functions/1","manifest":manifest,"bundles":{"hello":"export function handle() { return new Response('A'); }"}},"initialModules":{"functions":{"on":true},"auth":{"on":true}}});
        let transfer = upload(&state, &payload, id).await;
        let plan = admin_call(
            &state,
            &owner,
            "owner:o",
            "release_plan",
            json!({"transferId":transfer,"observedSourcesRevision":0}),
        )
        .await
        .unwrap();
        admin_call(&state, &owner, "owner:o", "release_apply", json!({"planId":plan["planId"]})).await.unwrap();
        let a = Settings::read(&root, id).unwrap().released.unwrap();
        let auth = kernel::auth::AuthService::open(kernel::layout::identity(&root, id)).unwrap();
        let session = auth.signup("keep@example.test", "correct horse battery").unwrap();
        let mut imported_payload = payload.clone();
        imported_payload.as_object_mut().unwrap().remove("initialModules");
        imported_payload["initialReleased"] = serde_json::to_value(&a).unwrap();
        imported_payload["project"]["files"] = json!({"functions.json":"invalid saved draft"});
        let normal = kernel::deployments::validate_release(
            &state.kernel,
            &kernel::functions::parse_deploy_input(imported_payload.clone()).unwrap(),
            None,
        )
        .await;
        assert!(normal.err().unwrap().to_string().contains("project_import"));
        payload.as_object_mut().unwrap().remove("initialModules");
        payload["artifact"]["files"]["index.html"] = json!("<p>B</p>");
        payload["serverArtifact"]["bundles"]["hello"] = json!("export function handle() { return new Response('B'); }");
        assert_eq!(kernel::deploy(&state.kernel, payload.to_string().as_bytes()).await.status(), StatusCode::OK);
        let b = Settings::read(&root, id).unwrap().released.unwrap();
        let mut mismatched = imported_payload.clone();
        mismatched["artifact"]["files"]["index.html"] = json!("wrong artifact");
        let transfer = upload(&state, &mismatched, id).await;
        assert!(
            admin_call(
                &state,
                &owner,
                "owner:o",
                "project_import",
                json!({"projectId":id,"replace":"sources","transferId":transfer})
            )
            .await
            .is_err()
        );
        let transfer = upload(&state, &imported_payload, id).await;
        let result = admin_call(
            &state,
            &owner,
            "owner:o",
            "project_import",
            json!({"projectId":id,"replace":"sources","transferId":transfer}),
        )
        .await
        .unwrap();
        assert_eq!(Settings::read(&root, id).unwrap().released.unwrap().server, a.server);
        assert_eq!(
            std::fs::read_to_string(kernel::layout::sources(&root, id).join("functions.json")).unwrap(),
            "invalid saved draft"
        );
        assert!(!kernel::layout::sources(&root, id).join("functions/hello.ts").exists());
        assert!(auth.authenticate(Some(&session.token)).unwrap().is_some());
        let restored = admin_call(
            &state,
            &owner,
            "owner:o",
            "database_execute",
            json!({"projectId":id,"operation":"restore-backup","input":{"backupId":result["backup"]["id"]}}),
        )
        .await
        .unwrap();
        assert!(restored["holds"].as_array().unwrap().iter().any(|value| value == "sources"));
        assert_eq!(Settings::read(&root, id).unwrap().released.unwrap().server, b.server);
        assert_eq!(std::fs::read_to_string(kernel::layout::dist(&root, id).join("index.html")).unwrap(), "<p>B</p>");
        assert!(
            kernel::functions::read_artifact(&kernel::layout::server(&root, id)).unwrap().unwrap().bundles["hello"]
                .contains("'B'")
        );
        assert!(auth.authenticate(Some(&session.token)).unwrap().is_some());

        let live = async || kernel::find_project_deployment(&*state.deployments.read().await, id).unwrap();
        assert!(!kernel::is_private(&live().await));
        kernel::modules::set_for_app(&state.kernel, id, "auth", None, Some(&json!({"visibility":"private"})), None)
            .await
            .unwrap();
        let transfer = upload(&state, &imported_payload, id).await;
        admin_call(
            &state,
            &owner,
            "owner:o",
            "project_import",
            json!({"projectId":id,"replace":"sources","transferId":transfer}),
        )
        .await
        .unwrap();
        assert!(kernel::is_private(&live().await), "an import of a public release leaves the app private");
        admin_call(
            &state,
            &owner,
            "owner:o",
            "database_execute",
            json!({"projectId":id,"operation":"restore-backup","input":{"backupId":result["backup"]["id"]}}),
        )
        .await
        .unwrap();
        assert!(kernel::is_private(&live().await), "a backup from when the app was public leaves it private");
        assert_eq!(Settings::read(&root, id).unwrap().visibility, "private");
        assert_eq!(Settings::read(&root, id).unwrap().released.unwrap().visibility, "private");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn legacy_file_access_survives_release_apply_and_project_import_for_other_users() {
        async fn upload_release(state: &Konae, payload: &Value, project: &str) -> String {
            let bytes = serde_json::to_vec(payload).unwrap();
            let digest = hex::encode(sha2::Sha256::digest(&bytes));
            let transfer = transfer_call(
                &state.kernel,
                "owner:o",
                "transfer_begin",
                &json!({"projectId":project,"size":bytes.len(),"sha256":digest}),
                false,
            )
            .await
            .unwrap();
            let transfer_id = transfer["transferId"].as_str().unwrap();
            transfer_call(&state.kernel, "owner:o", "transfer_write", &json!({"transferId":transfer_id,"offset":0,"data":base64::engine::general_purpose::STANDARD.encode(&bytes)}), false).await.unwrap();
            transfer_call(&state.kernel, "owner:o", "transfer_complete", &json!({"transferId":transfer_id}), false)
                .await
                .unwrap();
            transfer_id.to_owned()
        }
        use axum::{
            Router,
            http::{Request, header},
        };
        use base64::Engine;
        use sha2::Digest;
        use tower::ServiceExt;
        let root = std::env::temp_dir().join(format!("konae-file-access-doors-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let owner = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into(), "write".into(), "publish".into()],
            projects: vec![],
            session: false,
        };
        let id = "app_file_access_doors";
        admin_call(&state, &owner, "owner:o", "project_create", json!({"projectId":id,"name":"File access","slug":"file-access","manifest":{"version":1,"visibility":"public"}})).await.unwrap();
        let payload = json!({"project":{"id":id,"name":"File access","slug":"file-access","manifest":{"version":1,"visibility":"public","fileAccess":"app-users"},"files":{"actions.json":"{\"version\":1,\"actions\":{}}","schema.sql":""}},"visibility":"public","artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<title>File access</title>"}}});
        let transfer_id = upload_release(&state, &payload, id).await;
        let plan = admin_call(
            &state,
            &owner,
            "owner:o",
            "release_plan",
            json!({"transferId":transfer_id,"observedSourcesRevision":0}),
        )
        .await
        .unwrap();
        admin_call(&state, &owner, "owner:o", "release_apply", json!({"planId":plan["planId"]})).await.unwrap();
        let deployment = state.kernel.deployments.read().await.values().find(|item| item.id == id).unwrap().clone();
        assert_eq!(deployment.modules["files"]["fileAccess"], "app-users");

        let auth = kernel::auth::AuthService::open(kernel::layout::identity(&state.data_root, id)).unwrap();
        let uploader = auth.signup("uploader@example.test", "correct horse battery").unwrap();
        let other = auth.signup("other@example.test", "correct horse battery").unwrap();
        let file_id = "018f2b2c-4a10-7a01-8000-000000000001";
        let file_dir = kernel::layout::files(&state.data_root, id);
        tokio::fs::create_dir_all(&file_dir).await.unwrap();
        tokio::fs::write(file_dir.join(format!("{file_id}.blob")), b"door proof\n").await.unwrap();
        let file = json!([{"id":file_id,"name":"proof.txt","type":"text/plain","size":11,"visibility":"private","ownerId":uploader.user.user_id,"createdAt":1}]);
        tokio::fs::write(file_dir.join("index.json"), serde_json::to_vec(&file).unwrap()).await.unwrap();
        let read_as = |token: &str| {
            let request = Request::builder()
                .uri(format!("/_konae/files/{file_id}"))
                .header(header::HOST, deployment.hostname.as_str())
                .header(header::COOKIE, format!("konae_app_session={token}"))
                .body(axum::body::Body::empty())
                .unwrap();
            kernel::stack(state.kernel.clone(), Router::new()).oneshot(request)
        };
        let first_read = read_as(&other.token).await.unwrap();
        assert_eq!(first_read.status(), StatusCode::OK);
        assert_eq!(axum::body::to_bytes(first_read.into_body(), 1024).await.unwrap().as_ref(), b"door proof\n");

        let current = admin_call(&state, &owner, "owner:o", "modules_read", json!({"projectId":id})).await.unwrap();
        admin_call(&state, &owner, "owner:o", "module_set", json!({"projectId":id,"module":"files","options":{"fileAccess":null},"expected":current["modules"]["files"]["state"]})).await.unwrap();
        assert_ne!(read_as(&other.token).await.unwrap().status(), StatusCode::OK);
        let import_transfer = upload_release(&state, &payload, id).await;
        admin_call(
            &state,
            &owner,
            "owner:o",
            "project_import",
            json!({"projectId":id,"replace":"sources","transferId":import_transfer}),
        )
        .await
        .unwrap();
        let final_deployment =
            state.kernel.deployments.read().await.values().find(|item| item.id == id).unwrap().clone();
        assert_eq!(final_deployment.modules["files"]["fileAccess"], "app-users");
        let final_read = read_as(&other.token).await.unwrap();
        assert_eq!(final_read.status(), StatusCode::OK);
        assert_eq!(axum::body::to_bytes(final_read.into_body(), 1024).await.unwrap().as_ref(), b"door proof\n");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    /// A Kernel route that refuses with `refusal_error` keeps its code
    /// through a tool that calls the route.
    #[tokio::test]
    async fn a_route_refusal_keeps_its_code_through_the_tool() {
        let sentence = "Action a.b has an invalid guard. Use a message of 1 to 200 characters on one line.";
        let refused = super::super::refusal::refuse("guard.invalid", sentence);
        let error = response_value(super::super::refusal_error(&refused)).await.unwrap_err();
        let answer = tool_error(&error);
        assert_eq!(answer["content"][0]["text"], sentence);
        assert_eq!(answer["structuredContent"]["error"]["code"], "guard.invalid");
        assert_eq!(answer["structuredContent"]["error"]["hint"]["fix"], "capsule");
        let plain = response_value(super::super::error(StatusCode::BAD_REQUEST, "Unknown database operation."))
            .await
            .unwrap_err();
        assert!(tool_error(&plain).get("structuredContent").is_none());
    }

    /// A refused Capsule answers its code beside the sentence; any other
    /// failure answers the sentence alone, as before.
    #[test]
    fn a_tool_refusal_answers_its_code_and_hint_beside_the_text() {
        let refused = anyhow::Error::new(super::super::refusal::refuse(
            "guard.invalid",
            "Action a.b has an invalid guard. Use a message of 1 to 200 characters on one line.",
        ));
        let answer = tool_error(&refused);
        assert_eq!(
            answer["content"][0]["text"],
            "Action a.b has an invalid guard. Use a message of 1 to 200 characters on one line."
        );
        assert_eq!(answer["isError"], true);
        assert_eq!(answer["structuredContent"]["error"]["code"], "guard.invalid");
        assert_eq!(answer["structuredContent"]["error"]["message"], answer["content"][0]["text"]);
        assert_eq!(answer["structuredContent"]["error"]["hint"]["fix"], "capsule");
        let other = tool_error(&anyhow::anyhow!("Upload is not complete."));
        assert_eq!(other, json!({"content": [{"type": "text", "text": "Upload is not complete."}], "isError": true}));
    }

    /// The runtime schema leaves the size bound to the handler, which knows
    /// the installation's per-file limit and names it.
    #[tokio::test]
    async fn a_runtime_upload_is_bounded_by_the_configured_per_file_limit() {
        let root = std::env::temp_dir().join(format!("konae-runtime-limit-{}", Uuid::new_v4()));
        let (state, _) = kernel::tests::login_test_state(&root, "public").await;
        let mut state = Konae::for_test(state);
        state.kernel.files.limits = crate::file_store::FileLimits::parse(Some("10485760"), Some("5242880")).unwrap();
        let schema =
            transfer_tools(true).into_iter().find(|tool| tool["name"] == "transfer_begin").unwrap()["inputSchema"]
                .clone();
        let sha = "0".repeat(64);
        let three_mib = json!({"size": 3 * 1024 * 1024, "sha256": sha});
        validate_arguments(&three_mib, &schema).unwrap();
        assert!(transfer_call(&state, "runtime:d1:user-a", "transfer_begin", &three_mib, true).await.is_ok());
        let six_mib = json!({"size": 6 * 1024 * 1024, "sha256": sha});
        validate_arguments(&six_mib, &schema).unwrap();
        let refused =
            transfer_call(&state, "runtime:d1:user-a", "transfer_begin", &six_mib, true).await.unwrap_err().to_string();
        assert_eq!(refused, "Files must be between 1 byte and 5 MiB.");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn deleting_a_project_ends_its_access_and_keeps_its_data() {
        let root = std::env::temp_dir().join(format!("konae-delete-{}", Uuid::new_v4()));
        let (state, _) = kernel::tests::login_test_state(&root, "public").await;
        let state = Konae::for_test(state);
        let deployment = state.deployments.read().await.values().next().unwrap().clone();
        persist_deployment(&state, &deployment).await.unwrap();
        tokio::fs::write(crate::layout::database(&state.data_root, &deployment.id), b"rows").await.unwrap();
        let owner = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into(), "write".into()],
            projects: vec![],
            session: false,
        };
        let published = deployment.project_id.clone();
        let draft = "app_draft";
        {
            let db = store(&state).unwrap();
            for (id, name) in [(published.as_str(), "Notes"), (draft, "Draft")] {
                db.execute(
                    "INSERT INTO projects(id,owner,body) VALUES(?1,'o',?2)",
                    params![id, json!({"id": id, "name": name}).to_string()],
                )
                .unwrap();
            }
            db.execute("UPDATE projects SET sources=1 WHERE id=?1", [draft]).unwrap();
        }
        let saved = json!({"id": draft, "name": "Renamed draft", "slug": "draft", "files": {"index.html": "<main></main>"}, "directories": [], "manifest": {}, "updatedAt": 1});
        crate::Settings::new(draft, "Renamed draft", "draft", &saved["manifest"])
            .write(&state.data_root)
            .await
            .unwrap();
        crate::sources::write(&state.data_root, draft, &saved).await.unwrap();
        let call = |name: &'static str, a: Value| {
            let (state, owner) = (state.clone(), owner.clone());
            async move { admin_call(&state, &owner, "owner:o", name, a).await }
        };

        let refused = call("project_delete", json!({"projectId": published, "name": "notes"})).await.unwrap_err();
        assert_eq!(refused.to_string(), DELETE_NAME_MISMATCH);
        assert_eq!(state.deployments.read().await.len(), 1, "a refused delete keeps the app");

        kernel::maintenance::set(&state.data_root, &published, true).unwrap();
        let deleted = call("project_delete", json!({"projectId": published, "name": "Notes"})).await.unwrap();
        assert_eq!(deleted["deployments"], json!([deployment.id]));
        assert!(state.deployments.read().await.is_empty(), "the address stops answering");
        assert!(!crate::layout::folder(&state.data_root, &deployment.id).exists(), "its folder left the apps");
        let kept = std::fs::read_dir(state.data_root.join("deleted"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.file_name().unwrap().to_str().unwrap().starts_with(&deployment.id))
            .expect("the data stays on the installation");
        assert_eq!(std::fs::read(kept.join("data/database.sqlite")).unwrap(), b"rows");
        let record: (String, String) = store(&state)
            .unwrap()
            .query_row("SELECT owner, body FROM installation_deleted_projects WHERE project=?1", [&published], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(
            (record.0.as_str(), serde_json::from_str::<Value>(&record.1).unwrap()["name"].as_str()),
            ("o", Some("Notes"))
        );

        call("project_delete", json!({"projectId": draft, "name": "Renamed draft"})).await.unwrap();
        let listed = call("projects_list", json!({})).await.unwrap();
        assert_eq!(listed["projects"], json!([]));
        assert!(!crate::layout::folder(&state.data_root, draft).exists(), "a project never published leaves no folder");
        let again = call("project_delete", json!({"projectId": draft, "name": "Draft"})).await.unwrap_err();
        assert_eq!(again.to_string(), "Project not found or access denied.");
        for id in [published.as_str(), draft] {
            let reused = call("project_create", json!({"projectId": id, "name": "Another", "slug": "another", "manifest": {"version": 1, "visibility": "public"}})).await.unwrap_err();
            assert_eq!(reused.to_string(), DELETED_PROJECT_ID);
        }
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn owner_database_query_respects_read_grants_and_verifies_cell_repairs() {
        let root = std::env::temp_dir().join(format!("konae-query-{}", Uuid::new_v4()));
        let (kernel, _) = kernel::tests::login_test_state(&root, "public").await;
        let state = Konae::for_test(kernel);
        let id = state.deployments.read().await.values().next().unwrap().id.clone();
        store(&state).unwrap().execute("INSERT INTO projects(id,owner,body) VALUES(?1,'o','{}')", [&id]).unwrap();
        rusqlite::Connection::open(crate::layout::database(&root, &id))
            .unwrap()
            .execute_batch("CREATE TABLE notes(title TEXT); INSERT INTO notes VALUES ('before');")
            .unwrap();
        let reader = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into()],
            projects: vec![id.clone()],
            session: false,
        };
        let request =
            json!({"projectId":id,"operation":"query","input":{"sql":"SELECT rowid, title FROM notes LIMIT 1"}});
        let edit = json!({"projectId":id,"operation":"update-cell","input":{"tableName":"notes","edits":[
            {"columnName":"title","rowId":1,"expected":"before","value":"after"}
        ]}});
        let call = |owner: Owner, args: Value| {
            let state = state.clone();
            async move { Box::pin(admin_call(&state, &owner, "owner:o", "database_execute", args)).await }
        };
        let other = Owner { projects: vec!["another".into()], ..reader.clone() };
        assert!(call(other, request.clone()).await.is_err());
        assert!(call(reader.clone(), edit.clone()).await.is_err());
        for operation in ["query", "sql"] {
            let delete = json!({"projectId":id,"operation":operation,"input":{"sql":"DELETE FROM notes"}});
            assert!(call(reader.clone(), delete).await.is_err());
        }
        let before = call(reader.clone(), request.clone()).await.unwrap();
        assert_eq!(before["rows"], json!([{"rowid":1,"title":"before"}]));
        let writer = Owner { scopes: vec!["read".into(), "write".into()], ..reader.clone() };
        call(writer.clone(), edit.clone()).await.unwrap();
        let after = call(reader, request).await.unwrap();
        assert_eq!(after["rows"], json!([{"rowid":1,"title":"after"}]));
        assert!(call(writer, edit).await.is_err());
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn owner_tools_resolve_deployments_and_plans_before_opening_durable_apps() {
        let root = std::env::temp_dir().join(format!("konae-admin-app-{}", Uuid::new_v4()));
        let (kernel, _) = kernel::tests::login_test_state(&root, "public").await;
        let state = Konae::for_test(kernel);
        let mut deployments = state.deployments.write().await;
        let deployment = deployments.values_mut().next().unwrap();
        deployment.project_id = "owned_project".into();
        let app = deployment.id.clone();
        drop(deployments);
        let owner = Owner {
            id: "owner".into(),
            display: None,
            scopes: vec!["read".into(), "publish".into()],
            projects: vec!["owned_project".into()],
            session: false,
        };
        let db = store(&state).unwrap();
        db.execute("INSERT INTO projects(id,owner,body) VALUES('owned_project','owner','{}')", []).unwrap();
        db.execute(
            "INSERT INTO plans(id,owner,project,revision,transfer,expires) VALUES('plan','owner','owned_project',0,'',1)",
            [],
        ).unwrap();
        drop(db);

        state.app_recovery.mark_unavailable(&app);
        let foreign = Owner { id: "foreign".into(), ..owner.clone() };
        let ungranted = Owner { projects: vec!["another_project".into()], ..owner.clone() };
        for (name, args) in [
            ("project_inspect", json!({"projectId":"owned_project"})),
            ("modules_read", json!({"projectId":app})),
            ("release_apply", json!({"planId":"plan"})),
        ] {
            let refused = admin_call(&state, &foreign, "owner:foreign", name, args.clone()).await.unwrap_err();
            assert!(!refused.to_string().contains("storage configuration"), "{name}: {refused}");
            let refused = admin_call(&state, &ungranted, "owner:owner", name, args.clone()).await.unwrap_err();
            assert_eq!(refused.to_string(), "Project is outside this token's grants.", "{name}");

            let resolved = admin_app(&state, &owner, "owner:owner", name, &args).await.unwrap().unwrap();
            assert_eq!(resolved, app, "{name}");
        }
        let refused =
            admin_call(&state, &owner, "owner:owner", "release_apply", json!({"planId":"plan"})).await.unwrap_err();
        assert!(refused.to_string().contains("has no confirmed available S3 database"), "{refused:#}");
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn durable_delete_releases_app_locks_while_draining() {
        let root = std::env::temp_dir().join(format!("konae-durable-delete-{}", Uuid::new_v4()));
        let (kernel, _) = kernel::tests::login_test_state(&root, "public").await;
        let state = Konae::for_test(kernel);
        let deployment = state.deployments.read().await.values().next().unwrap().clone();
        let id = deployment.id;
        let project = deployment.project_id;
        store(&state)
            .unwrap()
            .execute(
                "INSERT INTO projects(id,owner,body) VALUES(?1,'o',?2)",
                params![project, json!({"name":"Notes"}).to_string()],
            )
            .unwrap();
        let owner =
            Owner { id: "o".into(), display: None, scopes: vec!["write".into()], projects: vec![], session: false };

        state.app_recovery.mark_unavailable(&id);
        let handle = state.app_lifecycle.acquire(&id, || async { Ok(false) }, || async { Ok(()) }).await.unwrap();
        let deleting = tokio::spawn({
            let state = state.clone();
            async move {
                admin_call(&state, &owner, "owner:o", "project_delete", json!({"projectId":project,"name":"Notes"}))
                    .await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let db = store(&state).unwrap();
                if kernel::exact_table_exists(&db, "installation_app_catalog").unwrap() {
                    let tombstoned: bool = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM installation_app_catalog WHERE app_id=?1 AND deleted_at_ms IS NOT NULL)",
                        [&id], |row| row.get(0),
                    ).unwrap();
                    if tombstoned { break; }
                }
                tokio::task::yield_now().await;
            }
            assert!(!deleting.is_finished(), "deletion must wait for the app handle");
            let _project = kernel::AppLock::Project.acquire(&state, &id, true).await;
            let _publication = kernel::AppLock::Publication.acquire(&state, &id, true).await;
            let _serving = kernel::AppLock::Serving.acquire(&state, &id, true).await;
            drop(handle);
            drop((_serving, _publication, _project));
            assert_eq!(deleting.await.unwrap().unwrap()["deleted"], true);
        }).await.expect("deletion must drain without taking locks needed by active work");
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[test]
    fn an_app_id_is_lowercase_and_never_a_lock_the_kernel_keeps() {
        assert!(valid_app_id("app_0f2c-notes"));
        for refused in ["", "App_x", "app/x", "app.x", "domains", "paths", &"a".repeat(101)] {
            assert!(!valid_app_id(refused), "{refused}");
        }
    }

    #[tokio::test]
    async fn a_project_create_that_fails_leaves_no_folder_and_a_retry_works() {
        let root = std::env::temp_dir().join(format!("konae-create-retry-{}", Uuid::new_v4()));
        let (state, _) = kernel::tests::login_test_state(&root, "public").await;
        let state = Konae::for_test(state);
        let owner = Owner {
            id: "ana".into(),
            display: None,
            scopes: vec!["read".into(), "write".into()],
            projects: vec![],
            session: false,
        };
        let manifest = json!({"version": 1, "visibility": "private", "runtime": {"database": {"mode": "declared-actions", "actions": []}, "auth": {"mode": "required"}, "files": {"access": "deployment"}}});
        let create = |files: Value| {
            let (state, owner, manifest) = (state.clone(), owner.clone(), manifest.clone());
            async move {
                let source = json!({"id": "app_retry", "name": "Retry", "slug": "retry", "files": files, "directories": [], "manifest": manifest, "updatedAt": 1});
                let upload = super::super::transfers::new_transfer(
                    &state,
                    "owner:ana",
                    json!({"direction": "upload", "size": 0, "sha256": "", "complete": true, "projectId": null}),
                )
                .await
                .unwrap();
                let id = upload["transferId"].as_str().unwrap().to_owned();
                tokio::fs::write(transfer_path(&state, &id).unwrap(), serde_json::to_vec(&source).unwrap())
                    .await
                    .unwrap();
                admin_call(&state, &owner, "owner:ana", "project_create", json!({"projectId": "app_retry", "name": "Retry", "slug": "retry", "manifest": manifest, "sourcesTransferId": id})).await
            }
        };
        // A file and a folder of the same name cannot both be written into app/.
        assert!(create(json!({"page": "<main></main>", "page/nested.html": "<main></main>"})).await.is_err());
        assert!(!crate::layout::folder(&root, "app_retry").exists(), "the failed create left no folder");
        create(json!({"index.html": "<main></main>"})).await.unwrap();
        assert!(crate::layout::sources(&root, "app_retry").join("index.html").is_file());
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn one_owner_cannot_give_two_apps_the_same_route_secret() {
        let root = std::env::temp_dir().join(format!("konae-secret-reuse-{}", Uuid::new_v4()));
        let (state, _) = kernel::tests::login_test_state(&root, "public").await;
        let state = Konae::for_test(state);
        let owner = |id: &str| Owner {
            id: id.into(),
            display: None,
            scopes: vec!["read".into(), "write".into(), "publish".into()],
            projects: vec![],
            session: false,
        };
        {
            let db = store(&state).unwrap();
            for (id, who) in [("app_a", "ana"), ("app_b", "ana"), ("app_c", "ben")] {
                db.execute(
                    "INSERT INTO projects(id,owner,body) VALUES(?1,?2,?3)",
                    params![id, who, json!({"id": id, "name": id}).to_string()],
                )
                .unwrap();
            }
        }
        let set = |who: &'static str, project: &'static str, name: &'static str, usage: &'static str| {
            let state = state.clone();
            async move {
                admin_call(
                    &state,
                    &owner(who),
                    &format!("owner:{who}"),
                    "secret_set",
                    json!({"projectId": project, "name": name, "value": "a-long-enough-secret", "use": usage}),
                )
                .await
            }
        };
        set("ana", "app_a", "hook", "route").await.unwrap();
        assert_eq!(
            set("ana", "app_b", "hook", "route").await.unwrap_err().to_string(),
            super::super::http::SECRET_REUSED
        );
        set("ana", "app_b", "outgoing", "call").await.unwrap();
        set("ben", "app_c", "hook", "route").await.unwrap();
        assert!(crate::layout::secrets(&root, "app_a").is_file(), "the secret lives in the app's data");
        let registry: i64 = store(&state)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name LIKE '%secret%'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(registry, 0, "mcp.sqlite holds no secret");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn app_users_cannot_push_an_owners_rows_out_of_the_audit_log() {
        let root = std::env::temp_dir().join(format!("konae-audit-{}", Uuid::new_v4()));
        let (state, _) = kernel::tests::login_test_state(&root, "public").await;
        let state = Konae::for_test(state);
        let ok: Result<Value> = Ok(json!({}));
        audit::tool_call(&state, "owner:ana", "project_create", &json!({"projectId": "p1"}), None, &ok);
        let rows = AUDIT_MAX_ROWS + 3 * AUDIT_PRUNE_INTERVAL;
        {
            let db = store(&state).unwrap();
            let insert = "INSERT INTO audit(at,actor,tool,target,ok) VALUES(?1,?2,'files_upload','d1',1)";
            for index in 0..rows - 1 {
                db.execute(insert, params![now_ms(), format!("runtime:d1:user-{}", index % 7)]).unwrap();
            }
        }
        // The next app user row lands on a prune.
        let next = store(&state)
            .unwrap()
            .query_row("SELECT COALESCE(MAX(id),0)+1 FROM audit", [], |row| row.get::<_, i64>(0))
            .unwrap();
        {
            let db = store(&state).unwrap();
            for _ in next..(next / AUDIT_PRUNE_INTERVAL + 1) * AUDIT_PRUNE_INTERVAL {
                db.execute(
                    "INSERT INTO audit(at,actor,tool,target,ok) VALUES(?1,'runtime:d1:user-x','files_delete','d1',1)",
                    [now_ms()],
                )
                .unwrap();
            }
        }
        runtime_audit(root.clone())("runtime:d1:user-y", "files_upload", "d1", true);
        let db = store(&state).unwrap();
        let count = |actor: &str| {
            db.query_row("SELECT COUNT(*) FROM audit WHERE actor LIKE ?1", [actor], |row| row.get::<_, i64>(0)).unwrap()
        };
        assert_eq!(count("owner:ana"), 1, "the owner's row survives");
        assert_eq!(count("runtime:d1:%"), AUDIT_MAX_ROWS, "the Deployment's app users keep their newest rows");
        assert_eq!(audit_partition("runtime:d1:user-1"), ("runtime:d1:".to_owned(), "runtime:d1;".to_owned()));
        assert_eq!(audit_partition("owner:ana"), ("owner:ana".to_owned(), "owner:ana\u{1}".to_owned()));
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn ftps_credential_audit_rows_do_not_contain_passwords() {
        let root = std::env::temp_dir().join(format!("konae-ftps-audit-{}", Uuid::new_v4()));
        let (state, _) = kernel::tests::login_test_state(&root, "public").await;
        let state = Konae::for_test(state);
        let issued = Ok(json!({"credentialId":"credential-1","password":"one-time-secret"}));
        audit::tool_call(
            &state,
            "owner:ana",
            "ftps_device_create",
            &json!({"projectId":"p1","destination":"meters","label":"Meter"}),
            None,
            &issued,
        );
        let detail: String = store(&state)
            .unwrap()
            .query_row(
                "SELECT COALESCE(target,'') || COALESCE(detail,'') FROM audit WHERE tool='ftps_device_create'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!detail.contains("one-time-secret"));
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn cancellation_keeps_project_grants_after_the_transfer_is_gone() {
        let root = std::env::temp_dir().join(format!("konae-cancel-project-{}", Uuid::new_v4()));
        let state = Konae::for_test(AppState::for_test(&root));
        let owner = Owner {
            id: "ana".into(),
            display: None,
            scopes: vec!["read".into()],
            projects: vec!["granted".into()],
            session: false,
        };
        let principal = "owner:ana";
        let upload = Uuid::new_v4().to_string();
        let read = Uuid::new_v4().to_string();
        let unknown = Uuid::new_v4().to_string();
        let expired = Uuid::new_v4().to_string();
        let db = store(&state).unwrap();
        db.execute(
            "INSERT INTO plans(id,owner,project,revision,transfer,expires) VALUES('plan','ana','other',0,?1,1)",
            [&upload],
        )
        .unwrap();
        db.execute(
            "INSERT INTO source_read_requests(owner,request_id,project,transfer,expires) VALUES('ana','read','other',?1,?2)",
            params![read, now_ms() + 60_000],
        ).unwrap();

        db.execute(
            "INSERT INTO source_read_requests(owner,request_id,project,transfer,expires) VALUES('ana','expired','other',?1,1)",
            [&expired],
        ).unwrap();

        for id in [&upload, &read] {
            let (result, _) =
                owner_transfer(&state, &owner, principal, "transfer_cancel", &json!({"transferId":id})).await;
            assert_eq!(result.unwrap_err().to_string(), "Project is outside this token's grants.");
        }
        for id in [&unknown, &expired] {
            let (result, _) =
                owner_transfer(&state, &owner, principal, "transfer_cancel", &json!({"transferId":id})).await;
            assert_eq!(result.unwrap(), json!({"ok":true}));
        }
        let retained: String = db
            .query_row("SELECT transfer FROM source_read_requests WHERE request_id='expired'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(retained, expired);
        assert_eq!(
            super::super::projects::sources::retained_read_project(&state, &owner, &read).unwrap(),
            Some("other".into())
        );

        let owner = Owner { projects: vec!["other".into()], ..owner };
        for id in [&upload, &read] {
            let (result, _) =
                owner_transfer(&state, &owner, principal, "transfer_cancel", &json!({"transferId":id})).await;
            assert_eq!(result.unwrap(), json!({"ok":true}));
        }
        assert_eq!(super::super::projects::sources::retained_read_project(&state, &owner, &read).unwrap(), None);
        drop(db);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn cancellation_checks_direct_plan_links_before_decoding_component_lists() {
        let root = std::env::temp_dir().join(format!("konae-cancel-legacy-{}", Uuid::new_v4()));
        let state = Konae::for_test(AppState::for_test(&root));
        let owner = Owner {
            id: "ana".into(),
            display: None,
            scopes: vec!["publish".into()],
            projects: vec!["draft".into()],
            session: false,
        };
        let principal = "owner:ana";
        let upload = Uuid::new_v4().to_string();
        let unknown = Uuid::new_v4().to_string();
        let db = store(&state).unwrap();
        db.execute_batch(
            "INSERT INTO plans(id,owner,project,revision,transfer,expires,cleanup_uploads)
             VALUES('old','ana','draft',0,'old-upload',1,'damaged');",
        )
        .unwrap();
        db.execute(
            "INSERT INTO plans(id,owner,project,revision,transfer,expires) VALUES('current','ana','draft',0,?1,1)",
            [&upload],
        )
        .unwrap();

        let cancel = |id: &str| {
            let arguments = json!({"transferId":id});
            let (state, owner) = (&state, &owner);
            async move { owner_transfer(state, owner, principal, "transfer_cancel", &arguments).await.0 }
        };
        assert_eq!(cancel(&upload).await.unwrap(), json!({"ok":true}));
        assert!(cancel(&unknown).await.unwrap_err().is::<serde_json::Error>());

        db.execute("DROP TABLE plans", []).unwrap();
        assert!(cancel(&upload).await.unwrap_err().is::<rusqlite::Error>());

        drop(db);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[test]
    fn runtime_principals_never_see_owner_tools_and_anonymous_visitors_cannot_upload() {
        let anonymous =
            anonymous_runtime_tools().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(
            anonymous,
            vec![
                "auth_session",
                "actions_invoke",
                "files_list",
                "files_read",
                "transfer_read",
                "transfer_status",
                "transfer_cancel",
                "auth_signup",
                "auth_verify",
                "auth_recover",
                "auth_reset",
            ]
        );
        for t in runtime_tools() {
            let name = t["name"].as_str().unwrap();
            assert!(!name.starts_with("signup_policy"), "runtime tool {name}");
        }
        let reader =
            Owner { id: "o".into(), display: None, scopes: vec!["read".into()], projects: vec![], session: false };
        let names = |owner: &Owner| {
            admin_tools(owner).iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
        };
        assert!(!names(&reader).contains(&"signup_policy_read".to_owned()));
        for ftps_tool in ["ftps_credentials_list", "ftps_device_create", "ftps_device_rotate", "ftps_credential_revoke"]
        {
            assert!(!names(&reader).contains(&ftps_tool.to_owned()));
        }
        assert!(names(&reader).contains(&"usage_summary".to_owned()));
        assert!(!names(&reader).contains(&"usage_read".to_owned()));
        for definition in admin_tools(&reader) {
            assert!(
                definition["inputSchema"]["properties"].get("deploymentId").is_none(),
                "owner tool {} uses deploymentId",
                definition["name"]
            );
        }
        for removed in ["signup_policy_set", "sign_in_methods_set", "sign_in_methods_read"] {
            assert!(!names(&reader).contains(&removed.to_owned()));
        }
        let publisher = Owner { scopes: vec!["read".into(), "publish".into()], ..reader.clone() };
        assert!(names(&publisher).contains(&"module_set".to_owned()));
        assert!(!names(&publisher).iter().any(|name| name.starts_with("app_")));
        let manager = Owner { scopes: vec!["read".into(), "manage_users".into()], ..reader };
        assert!(names(&manager).contains(&"module_set".to_owned()));
        for ftps_tool in ["ftps_credentials_list", "ftps_device_create", "ftps_device_rotate", "ftps_credential_revoke"]
        {
            assert!(names(&manager).contains(&ftps_tool.to_owned()), "{ftps_tool}");
        }
        let definitions = admin_tools(&manager);
        let list = definitions.iter().find(|tool| tool["name"] == "ftps_credentials_list").unwrap();
        assert_eq!(list["annotations"]["readOnlyHint"], true);
        for tool_name in ["ftps_device_create", "ftps_device_rotate"] {
            let definition = definitions.iter().find(|tool| tool["name"] == tool_name).unwrap();
            assert_eq!(definition["annotations"]["readOnlyHint"], false);
            assert!(definition["description"].as_str().unwrap().contains("appears once"));
        }
        let registry: Value = serde_json::from_str(include_str!("../../../kernel/src/modules.json")).unwrap();
        assert_eq!(registry["modules"]["auth"]["permission"], "manage_users");
        for removed in ["signup_policy_set", "sign_in_methods_set", "sign_in_methods_read"] {
            assert!(!names(&manager).contains(&removed.to_owned()));
        }
        for tool in [
            "app_users_list",
            "app_user_suspend",
            "app_user_resume",
            "app_invitations_create",
            "app_invitations_list",
            "app_invitation_resend",
            "app_invitation_revoke",
        ] {
            assert!(names(&manager).contains(&tool.to_owned()), "{tool}");
        }
    }

    #[test]
    fn the_google_client_cases_refuse_with_their_sentence_and_code() {
        let file: Value = serde_json::from_str(include_str!("../../../kernel/src/google-client-cases.json")).unwrap();
        let (client_id, client_secret) =
            (file["context"]["clientId"].as_str().unwrap(), file["context"]["clientSecret"].as_str().unwrap());
        for case in file["cases"].as_array().unwrap() {
            let name = case["case"].as_str().unwrap();
            let root = std::env::temp_dir().join(format!("konae-google-cases-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            let mut kernel = AppState::for_test(&root);
            kernel.public_origin = "http://localhost:8790".into();
            let state = Konae::for_test(kernel);
            let mut deployment: Deployment = serde_json::from_value(json!({
                "id": "p1", "projectId": "p1", "projectName": "Practice", "slug": "practice", "artifactVersion": "v1", "signupPolicy": {"mode": "closed"}, "signInMethods": ["password"], "url": "http://practice.localhost:8790", "createdAt": 0,
                "manifest": {"visibility": "private"}, "hostname": "practice.localhost", "actions": "{\"version\":1,\"actions\":{}}"
            })).unwrap();
            let db = super::super::http::secrets_store(&state.data_root, "p1").unwrap();
            if case["clientSet"] == true {
                for (secret, value) in [("google_client_id", client_id), ("google_client_secret", client_secret)] {
                    super::super::http::secrets_call(
                        &db,
                        "p1",
                        None,
                        "secret_set",
                        &json!({"name": secret, "value": value, "use": "google"}),
                    )
                    .unwrap();
                }
            }
            if case["googleOn"] == true {
                deployment.sign_in_methods = vec![SignInMethod::Password, SignInMethod::Google];
            }
            let answer = match case["tool"].as_str().unwrap() {
                "module_set" => kernel::google::requested_sign_in_methods(
                    &state.data_root,
                    &deployment.id,
                    &case["input"]["methods"],
                )
                .map(|_| json!(null))
                .map_err(Into::into),
                tool => super::super::http::secrets_call(&db, "p1", Some(&deployment), tool, &case["input"]),
            };
            match (case["error"].as_str(), answer) {
                (None, Ok(_)) => {}
                (None, Err(error)) => panic!("{name}: refused with {error}"),
                (Some(_), Ok(_)) => panic!("{name}: accepted"),
                (Some(sentence), Err(error)) => {
                    let refused =
                        super::super::refusal::of(&error).unwrap_or_else(|| panic!("{name}: {error} carries no code"));
                    assert_eq!(
                        (refused.message.as_str(), refused.code),
                        (sentence, case["code"].as_str().unwrap()),
                        "{name}"
                    );
                    assert_eq!(tool_error(&error)["structuredContent"]["error"]["hint"]["fix"], "owner", "{name}");
                }
            }
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn auth_sign_in_methods_keep_password_and_refuse_google_without_the_apps_client() {
        let root = std::env::temp_dir().join(format!("konae-methods-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let mut kernel = AppState::for_test(&root);
        kernel.public_origin = "http://localhost:8790".into();
        let state = Konae::for_test(kernel);
        let mut deployment: Deployment = serde_json::from_value(json!({
            "id": "p1", "projectId": "p1", "projectName": "Practice", "slug": "practice", "artifactVersion": "v1", "signupPolicy": {"mode": "closed"}, "signInMethods": ["password"], "url": "http://practice.localhost:8790", "createdAt": 0,
            "manifest": {"visibility": "private"}, "hostname": "practice.localhost", "actions": "{}" })).unwrap();
        let requested_sign_in_methods = |state: &Konae, deployment: &Deployment, methods: &Value| {
            kernel::google::requested_sign_in_methods(&state.data_root, &deployment.id, methods)
        };
        let refused = |state: &Konae, deployment: &Deployment, methods: Value| {
            requested_sign_in_methods(state, deployment, &methods).unwrap_err().to_string()
        };
        assert_eq!(
            refused(&state, &deployment, json!(["password", "google"])),
            "Set this app's Google client ID and client secret before turning Google on."
        );
        assert_eq!(refused(&state, &deployment, json!(["google"])), PASSWORD_REQUIRED);
        assert_eq!(
            refused(&state, &deployment, json!(["password", "facebook"])),
            "Name the methods as password and google."
        );
        assert_eq!(
            requested_sign_in_methods(&state, &deployment, &json!(["password"])).unwrap(),
            vec![SignInMethod::Password]
        );
        let db = super::super::http::secrets_store(&state.data_root, "p1").unwrap();
        let set = |name: &str, value: &str| {
            super::super::http::secrets_call(
                &db,
                "p1",
                None,
                "secret_set",
                &json!({"name": name, "value": value, "use": "google"}),
            )
        };
        set("google_client_id", "1001-practice.apps.googleusercontent.com").unwrap();
        assert_eq!(
            refused(&state, &deployment, json!(["password", "google"])),
            "Set this app's Google client ID and client secret before turning Google on."
        );
        set("google_client_secret", "GOCSPX-test-secret-value").unwrap();
        assert_eq!(
            requested_sign_in_methods(&state, &deployment, &json!(["google", "password", "google"])).unwrap(),
            vec![SignInMethod::Password, SignInMethod::Google]
        );

        deployment.sign_in_methods = vec![SignInMethod::Password, SignInMethod::Google];
        let value = sign_in_methods_value(&state, &deployment).unwrap();
        assert_eq!(value["googleClient"], json!({"clientIdSet": true, "clientSecretSet": true}));
        assert_eq!(value["offered"], json!(["password", "google"]));
        let mut mixed = deployment.clone();
        mixed.sign_in_methods =
            requested_sign_in_methods(&state, &deployment, &json!(["password", "google", "passkey"])).unwrap();
        assert_eq!(sign_in_methods_value(&state, &mixed).unwrap()["offered"], json!(["password", "google", "passkey"]));
        assert_eq!(value["redirectUris"], json!(["http://practice.localhost:8790/_konae/auth/google/callback"]));
        assert!(!value.to_string().contains("GOCSPX"));

        let deleted = super::super::http::secrets_call(
            &db,
            "p1",
            Some(&deployment),
            "secret_delete",
            &json!({"name": "google_client_secret"}),
        );
        assert_eq!(
            deleted.unwrap_err().to_string(),
            "Google sign-in is on for this app and needs google_client_secret. Turn Google off before deleting it."
        );

        db.execute("DELETE FROM secrets", []).unwrap();
        let value = sign_in_methods_value(&state, &deployment).unwrap();
        assert_eq!(
            (value["methods"].clone(), value["offered"].clone()),
            (json!(["password", "google"]), json!(["password"]))
        );
        assert_eq!(value["notice"], GOOGLE_CLIENT_MISSING);
        assert_eq!(sign_in_methods_value(&state, &mixed).unwrap()["offered"], json!(["password", "passkey"]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_refused_source_save_names_the_expected_format() {
        let manifest = json!({"version":1,"visibility":"private","runtime":{"database":{"mode":"declared-actions","actions":[]},"auth":{"mode":"optional"},"files":{"access":"deployment"}}});
        let base = json!({"id":"app_a","name":"A","slug":"a","files":{"index.html":"<main></main>"},"directories":[],"manifest":manifest,"updatedAt":1});
        assert!(validate_sources(&base, "app_a").is_ok());
        let refusal = |change: &dyn Fn(&mut Value)| {
            let mut source = base.clone();
            change(&mut source);
            validate_sources(&source, "app_a").unwrap_err().to_string()
        };
        let mut old_file_option = base.clone();
        old_file_option["manifest"]["fileAccess"] = json!("public");
        assert!(validate_sources(&old_file_option, "app_a").is_ok());
        assert!(
            refusal(&|s| {
                s.as_object_mut().unwrap().remove("directories");
            })
            .starts_with("Invalid project directories.")
        );
        assert!(
            refusal(&|s| s["manifest"] = json!({"version":1}))
                .starts_with("Invalid project manifest. Send version 1 and visibility")
        );
        assert!(
            refusal(&|s| {
                s.as_object_mut().unwrap().remove("updatedAt");
            })
            .starts_with("Invalid project metadata. Send { id, name, slug, files, directories, manifest, updatedAt }")
        );
        let big = |s: &mut Value| {
            s["files"]["public/big.bin"] = json!(base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                vec![0xffu8; super::super::sources::MAX_BYTES + 1]
            ));
            s["encodings"] = json!({"public/big.bin": "base64"});
        };
        assert_eq!(
            refusal(&big),
            "app/ holds 20.1 MiB. A project's sources hold at most 20 MiB. The largest files are public/big.bin (20.1 MiB) and index.html (13 bytes).",
            "a file that is not text counts its decoded bytes"
        );
        let mut source = base.clone();
        big(&mut source);
        assert_eq!(
            super::super::refusal::of(&validate_sources(&source, "app_a").unwrap_err()).map(|refused| refused.code),
            Some("sources.size")
        );
        assert!(
            refusal(&|s| s["files"]["public/.DS_Store"] = json!("x"))
                .starts_with("The sources cannot hold the path \"public/.DS_Store\".")
        );
        let with_png = |s: &mut Value| {
            s["files"]["public/logo.png"] = json!("iVBORw0KGgo=");
            s["encodings"] = json!({"public/logo.png": "base64"});
        };
        let mut binary = base.clone();
        with_png(&mut binary);
        assert!(validate_sources(&binary, "app_a").is_ok());
        assert_eq!(
            refusal(&|s| {
                with_png(s);
                s["encodings"] = json!({"public/logo.png": 1});
            }),
            "The sources' encodings must map each path to \"base64\"."
        );
    }

    #[tokio::test]
    async fn a_failed_source_revision_write_restores_sources_and_keeps_revision() {
        use base64::Engine as _;
        use sha2::Digest as _;

        let root = std::env::temp_dir().join(format!("konae-refused-save-revision-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&root).await.unwrap();
        let state = Konae::for_test(AppState::for_test(&root));
        let id = "app_save_revision";
        store(&state)
            .unwrap()
            .execute(
                "INSERT INTO projects(id,owner,body,revision,sources) VALUES(?1,'o',?2,1,4)",
                params![id, json!({"id":id,"name":"Saved"}).to_string()],
            )
            .unwrap();
        store(&state).unwrap().execute_batch("CREATE TRIGGER fail_source_revision BEFORE UPDATE OF sources ON projects BEGIN SELECT RAISE(ABORT, 'injected source revision failure'); END;").unwrap();
        let applied_actions = r#"{"version":1,"actions":{"notes.list":{"kind":"query","access":"anonymous","statement":"SELECT body FROM notes ORDER BY id LIMIT 50","bindings":[]}}}"#;
        let draft_actions = r#"{"version":1,"actions":{"draft.list":{"kind":"query","access":"anonymous","statement":"SELECT body FROM notes ORDER BY id LIMIT 50","bindings":[]}}}"#;
        let saved = json!({"id":id,"name":"Saved","slug":"saved","files":{"index.html":"before","actions.json":draft_actions,"schema.sql":"CREATE TABLE draft_only(id INTEGER PRIMARY KEY);"},"directories":["explicit"],"manifest":{"version":1,"visibility":"private"},"updatedAt":1});
        crate::Settings::new(id, "Saved", "saved", &saved["manifest"]).write(&state.data_root).await.unwrap();
        crate::sources::write(&state.data_root, id, &saved).await.unwrap();
        let database = kernel::database_path(&state.kernel, id);
        tokio::fs::create_dir_all(database.parent().unwrap()).await.unwrap();
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch(
                "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT); INSERT INTO notes(body) VALUES('applied row');",
            )
            .unwrap();
        let mut deployment = crate::Settings::read(&state.data_root, id).unwrap().deployment(
            crate::Installed {
                hostname: "saved.localhost".into(),
                created_at: 1,
                released_at: Some(2),
                source_digest: Some("prior".into()),
                actions: applied_actions.into(),
                artifact_version: "vprior".into(),
                released: None,
            },
            "http://localhost",
        );
        deployment.released_schema = "CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT);".into();
        let installed = crate::Installed {
            hostname: deployment.hostname.clone(),
            created_at: deployment.created_at,
            released_at: Some(deployment.released_at),
            source_digest: deployment.source_digest.clone(),
            actions: deployment.actions.clone(),
            artifact_version: deployment.artifact_version.clone(),
            released: None,
        };
        tokio::fs::write(crate::layout::record(&state.data_root, id), serde_json::to_vec(&installed).unwrap())
            .await
            .unwrap();
        let legacy_metadata = json!({"name":"Legacy saved draft","slug":"legacy-saved","manifest":{"version":1,"visibility":"public","fileAccess":"app-users"},"directories":["legacy-empty"],"updatedAt":9});
        let legacy_path = crate::layout::private(&state.data_root, id).join("sources.json");
        tokio::fs::write(&legacy_path, serde_json::to_vec(&legacy_metadata).unwrap()).await.unwrap();
        let owner = Owner {
            id: "o".into(),
            display: None,
            scopes: vec!["read".into(), "write".into()],
            projects: vec![],
            session: false,
        };
        let app_path = crate::layout::sources(&state.data_root, id).join("index.html");
        let settings_path = crate::layout::settings(&state.data_root, id);
        let record_path = crate::layout::record(&state.data_root, id);
        let before_record = tokio::fs::read(&record_path).await.unwrap();
        let before_legacy = tokio::fs::read(&legacy_path).await.unwrap();
        let before_app = tokio::fs::read(&app_path).await.unwrap();
        let before_settings = tokio::fs::read(&settings_path).await.unwrap();
        let mut next = crate::sources::read(&state.data_root, id).await.unwrap().unwrap();
        next["name"] = json!("Refused name");
        next["files"]["index.html"] = json!("must roll back");
        next["updatedAt"] = json!(2);
        let bytes = serde_json::to_vec(&next).unwrap();
        let digest = hex::encode(sha2::Sha256::digest(&bytes));
        let principal = "owner:o";
        let transfer = transfer_call(
            &state.kernel,
            principal,
            "transfer_begin",
            &json!({"projectId":id,"size":bytes.len(),"sha256":digest}),
            false,
        )
        .await
        .unwrap();
        let transfer_id = transfer["transferId"].as_str().unwrap();
        transfer_call(&state.kernel, principal, "transfer_write", &json!({"transferId":transfer_id,"offset":0,"data":base64::engine::general_purpose::STANDARD.encode(&bytes)}), false).await.unwrap();
        transfer_call(&state.kernel, principal, "transfer_complete", &json!({"transferId":transfer_id}), false)
            .await
            .unwrap();
        let error = admin_call(
            &state,
            &owner,
            principal,
            "project_sources_save",
            json!({"projectId":id,"transferId":transfer_id,"expectedRevision":4}),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("injected source revision failure"), "{error:#}");
        let revision: u64 = store(&state)
            .unwrap()
            .query_row("SELECT sources FROM projects WHERE id=?1", [id], |row| row.get(0))
            .unwrap();
        assert_eq!(revision, 4);
        assert_eq!(tokio::fs::read(app_path).await.unwrap(), before_app);
        assert_eq!(tokio::fs::read(settings_path).await.unwrap(), before_settings);
        assert_eq!(tokio::fs::read(record_path).await.unwrap(), before_record);
        assert_eq!(tokio::fs::read(legacy_path).await.unwrap(), before_legacy);
        let source = crate::sources::read(&state.data_root, id).await.unwrap().unwrap();
        assert_eq!(source["name"], "Legacy saved draft");
        assert!(source["manifest"].get("fileAccess").is_none());
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[test]
    fn source_deltas_merge_changed_files_and_recheck_the_whole_document() {
        let manifest = json!({"version":1,"visibility":"private","runtime":{"database":{"mode":"declared-actions","actions":[]},"auth":{"mode":"optional"},"files":{"access":"deployment"}}});
        let current = json!({"id":"app_a","name":"A","slug":"a","files":{"index.html":"old","public/logo.png":"iVBORw0KGgo="},"encodings":{"public/logo.png":"base64"},"directories":["public"],"manifest":manifest,"updatedAt":1});
        let delta = json!({"format":"delta","metadata":{"name":"A","slug":"a","directories":["public"],"manifest":manifest,"updatedAt":2},"files":{"index.html":"new"},"removedPaths":[]});
        let merged = merge_source_delta(&current, &delta, "app_a").unwrap();
        assert_eq!(merged["files"]["index.html"], "new");
        assert_eq!(merged["files"]["public/logo.png"], "iVBORw0KGgo=");
        assert_eq!(merged["encodings"]["public/logo.png"], "base64");
        assert!(validate_sources(&merged, "app_a").is_ok());

        let remove = json!({"format":"delta","metadata":{"name":"A","slug":"a","directories":[],"manifest":manifest,"updatedAt":3},"files":{},"removedPaths":["public/logo.png"]});
        let merged = merge_source_delta(&merged, &remove, "app_a").unwrap();
        assert!(merged["files"].get("public/logo.png").is_none());
        assert!(merged.get("encodings").is_none());
        assert!(validate_sources(&merged, "app_a").is_ok());

        let invalid = json!({"format":"delta","metadata":{"name":"A","slug":"a","directories":[],"manifest":manifest,"updatedAt":4},"files":{"public/.secret":"x"},"removedPaths":[]});
        assert!(validate_sources(&merge_source_delta(&merged, &invalid, "app_a").unwrap(), "app_a").is_err());
    }

    #[tokio::test]
    async fn platform_guide_sdk_topic_is_the_rendered_contract() {
        let root = std::env::temp_dir().join(format!("konae-guide-{}", Uuid::new_v4()));
        let state = Konae::for_test(AppState::for_test(&root));
        let owner =
            Owner { id: "o".into(), display: None, scopes: vec!["read".into()], projects: vec![], session: false };
        let guide = admin_call(&state, &owner, "owner:o", "platform_guide", json!({"topic":"sdk"})).await.unwrap();
        let rendered: Value = serde_json::from_str(include_str!("../sdk-guide.json")).unwrap();
        assert_eq!(guide, rendered);
        let names =
            |tools: Vec<Value>| tools.iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        let served = names(runtime_tools());
        let signed_out = names(anonymous_runtime_tools());
        let calls = guide["modules"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|module| module["calls"].as_array().unwrap().clone())
            .collect::<Vec<_>>();
        assert!(calls.len() >= 6, "the contract lists the auth, actions and files calls");
        for call in &calls {
            let label = call["call"].as_str().unwrap();
            let tools =
                call["tools"].as_array().unwrap().iter().map(|t| t.as_str().unwrap().to_owned()).collect::<Vec<_>>();
            for tool in &tools {
                assert!(served.contains(tool), "{label} names {tool}, which the runtime endpoint does not serve");
            }
            if call["signedOut"] == true {
                for tool in &tools {
                    assert!(signed_out.contains(tool), "{label} is open to signed-out visitors but {tool} is not");
                }
            } else {
                // continueToApp calls no tool. The SDK refuses it itself.
                assert!(
                    tools.is_empty() || tools.iter().any(|tool| !signed_out.contains(tool)),
                    "{label} needs a session, so one of its tools must be refused to signed-out visitors"
                );
            }
        }
    }
}
