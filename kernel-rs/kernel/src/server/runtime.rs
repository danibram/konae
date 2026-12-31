use crate::transfers::{ADMIN_CHUNK, CHUNK, MAX_TRANSFER, download_body, transfer, transfer_call, transfer_path};
use crate::*;
use rusqlite::params;
use std::sync::LazyLock;

pub use super::mcp_protocol::{
    MCP_BODY_BYTES, MCP_BODY_REFUSED, McpDispatch, VERSION, answer, dispatch, initialize, parse_call, read_body_up_to,
    read_call, read_call_up_to, rpc_error, tool, tool_arguments, tool_error, tool_result, validate_arguments,
    without_id,
};

pub const INSTRUCTIONS: &str = "This is one app's runtime endpoint. It acts as the visitor or the app account whose session the request carries. actions_invoke runs the app's Server Actions by name; tools/list names the actions and file tools this session may call. auth_session says who is signed in.";

pub type AuditSink = Arc<dyn Fn(&str, &str, &str, bool) + Send + Sync>;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/_konae/mcp", post(runtime))
        .route("/_konae/transfers/{id}", axum::routing::put(put_transfer))
        .merge(crate::server::app_oauth::routes())
}

pub fn unauthorized(state: &AppState, headers: &HeaderMap) -> Response {
    oauth_challenge(&format!("{}/.well-known/oauth-protected-resource", origin(state, headers)))
}

fn app_unauthorized(state: &AppState, headers: &HeaderMap) -> Response {
    oauth_challenge(&crate::server::app_oauth::protected_resource_url(state, headers))
}

fn oauth_challenge(resource_metadata: &str) -> Response {
    let mut response = error(StatusCode::UNAUTHORIZED, "Sign in to use Konae MCP.");
    let metadata = format!("Bearer resource_metadata=\"{resource_metadata}\"");
    response.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_str(&metadata).unwrap());
    response
}

static SESSION_TOOLS: LazyLock<Vec<Value>> = LazyLock::new(runtime_tools);
static VISITOR_TOOLS: LazyLock<Vec<Value>> = LazyLock::new(anonymous_runtime_tools);
static ACCOUNT_TOOLS: LazyLock<Vec<Value>> = LazyLock::new(account_tools);

struct RuntimeCaller {
    deployment: Deployment,
    principal: String,
    granted_tools: Vec<Value>,
    credential: RuntimeCredential,
    _release_guard: crate::NamedLockGuard,
}

enum RuntimeCredential {
    Visitor,
    Session(AuthUser),
    AppMcp(super::app_oauth::OAuthCaller),
}

impl RuntimeCredential {
    fn actor(&self) -> Option<&AuthUser> {
        match self {
            Self::Visitor => None,
            Self::Session(actor) => Some(actor),
            Self::AppMcp(grant) => Some(&grant.actor),
        }
    }

    fn upload_actor(&self) -> Result<&AuthUser, Response> {
        match self {
            Self::Visitor => Err(error(StatusCode::UNAUTHORIZED, "authentication-required")),
            Self::Session(actor) => Ok(actor),
            Self::AppMcp(_) => Err(error(StatusCode::FORBIDDEN, "A direct upload requires an app session.")),
        }
    }
}

pub(crate) fn published_mcp_tools(deployment: &Deployment) -> Vec<Value> {
    if !crate::modules::is_on(&deployment.modules, "mcp") || !crate::modules::is_on(&deployment.modules, "actions") {
        return Vec::new();
    }
    let Some(actions) = crate::actions::shape::action_entries(deployment.actions.as_bytes()) else {
        return Vec::new();
    };
    actions
        .iter()
        .filter_map(|(name, action)| {
            let description = crate::actions::mcp_query_description(
                action["kind"].as_str()?,
                action["access"].as_str()?,
                &action["mcp"],
            )?;
            let bindings = action["bindings"].as_array()?;
            let mut properties = serde_json::Map::new();
            let mut required = Vec::new();
            for binding in bindings.iter().filter(|binding| binding["source"] == "input") {
                let key = binding["key"].as_str()?;
                let ty = match binding["type"].as_str()? {
                    "string" => "string",
                    "number" => "number",
                    "boolean" => "boolean",
                    _ => return None,
                };
                let mut schema = json!({"type":ty});
                if let Some(max) = binding["maxLength"].as_u64() {
                    schema["maxLength"] = json!(max);
                }
                properties.insert(key.to_owned(), schema);
                if binding["nullable"] != true {
                    required.push(key);
                }
            }
            Some(tool(name, description, Value::Object(properties), &required, true))
        })
        .collect()
}

async fn runtime_caller(
    state: &AppState,
    headers: &HeaderMap,
    peer: Option<std::net::SocketAddr>,
) -> Result<RuntimeCaller, Response> {
    let host_known = valid_host(state, headers)
        || crate::domain::is_alias_request(state, headers)
        || crate::path::on_path_host(state, headers);
    if !same_origin(headers) || !host_known {
        return Err(error(StatusCode::FORBIDDEN, "Cross-origin or unrecognized-host MCP request rejected."));
    }
    let Some(observed) = deployment_for(state, headers).await else {
        return Err(error(StatusCode::NOT_FOUND, "Deployment not found."));
    };
    let release_guard = crate::AppLock::Publication.acquire(state, &observed.id, false).await;
    let Some(deployment) = crate::deployment_by_id(state, &observed.id).await else {
        return Err(error(StatusCode::NOT_FOUND, "Deployment not found."));
    };
    if crate::path::foreign_referer(state, headers, &deployment.id) {
        return Err(error(StatusCode::FORBIDDEN, "A page of another app's path address cannot call this app."));
    }
    if bearer(headers).is_some_and(|token| token.starts_with("lbk_")) {
        return Err(error(StatusCode::FORBIDDEN, API_KEY_ON_RUNTIME));
    }
    let visitor =
        || format!("runtime:{}:anon:{}", deployment.id, limits::client_key(state.guards.client_ip(peer, headers)));
    let has_app_oauth_bearer = bearer(headers).is_some_and(crate::server::app_oauth::is_app_token);
    let session_user = if has_app_oauth_bearer {
        None
    } else {
        match authenticate_deployment(state, &deployment, headers).await {
            Ok(user) => user,
            Err(_) => return Err(app_unauthorized(state, headers)),
        }
    };
    let full_app_tools = if has_app_oauth_bearer { published_mcp_tools(&deployment) } else { Vec::new() };
    let oauth = if session_user.is_none() {
        match crate::server::app_oauth::authenticate(state, &deployment, headers, &full_app_tools).await {
            Ok(value) => value,
            Err(()) => return Err(app_unauthorized(state, headers)),
        }
    } else {
        None
    };
    let credential = match (session_user, oauth) {
        (Some(actor), _) => RuntimeCredential::Session(actor),
        (None, Some(grant)) => RuntimeCredential::AppMcp(grant),
        (None, None) => RuntimeCredential::Visitor,
    };
    let principal =
        credential.actor().map(|user| limits::action_principal(&deployment.id, &user.user_id)).unwrap_or_else(visitor);
    let granted_tools = match &credential {
        RuntimeCredential::AppMcp(grant) => full_app_tools
            .into_iter()
            .filter(|tool| tool["name"].as_str().is_some_and(|name| grant.scopes.contains(name)))
            .collect(),
        _ => Vec::new(),
    };
    Ok(RuntimeCaller { deployment, principal, granted_tools, credential, _release_guard: release_guard })
}

async fn put_transfer(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let caller = runtime_caller(&state, &headers, crate::request_peer(&request)).await?;
    let actor = caller.credential.upload_actor()?;
    use crate::transfers::DirectUpload;
    crate::transfers::transfer_path(&state, &id)
        .map_err(|failure| error(StatusCode::BAD_REQUEST, &failure.to_string()))?;
    let guard = database_lock(&state, &format!("transfer:{id}")).await;
    let direct = crate::transfers::direct_upload(&state, &caller.principal, &id)
        .await
        .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "Transfer storage unavailable."))?;
    let result = match direct {
        Some(DirectUpload::Receipt(value)) => Ok(value),
        Some(DirectUpload::Pending(transfer)) => {
            receive_direct_upload(
                &state,
                &caller.deployment,
                actor,
                &caller.principal,
                &id,
                &headers,
                request.into_body(),
                transfer,
            )
            .await
        }
        None => {
            drop(guard);
            crate::transfers::receive_body(&state, &caller.principal, &id, request.into_body())
                .await
                .map_err(|failure| error(StatusCode::BAD_REQUEST, &failure.to_string()))
        }
    };
    Ok(crate::security::no_store(result.map(|value| Json(json!({"result": value}))).into_response()))
}

async fn receive_direct_upload(
    state: &AppState,
    deployment: &Deployment,
    actor: &crate::auth::AuthUser,
    principal: &str,
    id: &str,
    headers: &HeaderMap,
    body: axum::body::Body,
    transfer: Value,
) -> Result<Value, Response> {
    let size = transfer["size"].as_u64().ok_or_else(|| error(StatusCode::BAD_REQUEST, "Invalid upload size."))?;
    let sha256 = transfer["sha256"].as_str().unwrap_or_default();
    let upload = files::Upload {
        name: transfer["name"].as_str(),
        content_type: transfer["type"].as_str(),
        visibility: transfer["visibility"].as_str(),
        folder: transfer["folder"].as_str(),
    };
    let result = match files::upload_body(state, deployment, actor, upload, body, (id, size, sha256)).await {
        Ok(result) => result,
        Err(refused) => {
            audit(state, principal, "files_upload", Some(&deployment.id), &Err(anyhow::anyhow!("Upload refused.")));
            return Err(refused);
        }
    };
    crate::transfers::confirm_direct(state, principal, id, &result)
        .await
        .map_err(|failure| error(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string()))?;
    if counted(state, &deployment.id, headers).await {
        crate::usage::count(&state.data_root, &deployment.id, crate::usage::Operation::Upload);
    }
    audit(state, principal, "files_upload", Some(&deployment.id), &Ok(result.clone()));
    Ok(result)
}

pub async fn runtime(State(state): State<AppState>, request: Request) -> Response {
    runtime_reply(state, request).await.into_response()
}

async fn runtime_reply(state: AppState, request: Request) -> Result<Response, Response> {
    let timing =
        request.extensions().get::<super::http::DrillTiming>().map(|timing| (*timing, std::time::Instant::now()));
    let deferred = request.extensions().get::<super::http::RuntimeAppCheck>().cloned();
    let headers = request.headers().clone();
    let peer = crate::request_peer(&request);
    let RuntimeCaller { deployment, principal, granted_tools, credential, _release_guard } =
        runtime_caller(&state, &headers, peer).await?;
    let timing = timing.map(|(request, routed)| (request, routed, std::time::Instant::now()));
    let actor = credential.actor();
    let anonymous = actor.is_none();
    let account_only = anonymous && is_private(&deployment);
    let fixed_file_access = files::app_user_files(&deployment);
    let app = deployment.id.clone();
    let call = read_call(request).await?;
    let method = call["method"].as_str().unwrap();
    let deferred_app = deferred.as_ref().map(|check| check.0.as_str());
    let tool = (method == "tools/call").then(|| call["params"]["name"].as_str()).flatten();
    let session = matches!(tool, Some("auth_session" | "auth_logout"));
    if let Some(app_id) = deferred_app
        && tool != Some("actions_invoke")
    {
        use crate::app_recovery::RequiredStores;
        let scope = if session { RequiredStores::DataAndIdentity } else { RequiredStores::All };
        if let Err(failure) = state.app_recovery.verify_request(app_id, scope).await {
            return Err(super::http::unconfirmed(&failure));
        }
    }
    let (fixed_tools, app_tools): (&[Value], Vec<Value>) = match &credential {
        RuntimeCredential::Session(_) => {
            let needs_catalog = method == "tools/list" || tool.is_some_and(|name| name.contains('.'));
            (&SESSION_TOOLS, if needs_catalog { published_mcp_tools(&deployment) } else { Vec::new() })
        }
        RuntimeCredential::AppMcp(_) => (&[], granted_tools),
        RuntimeCredential::Visitor if account_only => (&ACCOUNT_TOOLS, Vec::new()),
        RuntimeCredential::Visitor => (&VISITOR_TOOLS, Vec::new()),
    };
    let tools = || fixed_tools.iter().chain(&app_tools);
    if account_only
        && !(["initialize", "ping"].contains(&method)
            || method.starts_with("notifications/")
            || tool.is_some_and(|name| tools().any(|t| t["name"] == name)))
    {
        return Err(app_unauthorized(&state, &headers));
    }
    let mut limited_response = session;
    let mut session_cookie: Option<HeaderValue> = None;
    let (id, name) = match dispatch(&call, env!("CARGO_PKG_VERSION"), INSTRUCTIONS, || tools().collect::<Vec<_>>()) {
        McpDispatch::Tool { id, name } => (id, name),
        McpDispatch::Reply(response) => return Ok(response),
    };
    let Some(definition) = tools().find(|t| t["name"] == name) else {
        if SESSION_TOOLS.iter().any(|t| t["name"] == name) {
            return Err(Json(json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"authentication-required"}],"isError":true}})).into_response());
        }
        return Err(rpc_error(id, -32602, "Unknown tool or insufficient permission."));
    };
    let arguments =
        tool_arguments(&call, definition).map_err(|error| rpc_error(id.clone(), -32602, &error.to_string()))?;
    let published_action_tool = name.contains('.') && app_tools.iter().any(|tool| tool["name"] == name);
    let action = match name {
        "actions_invoke" => Some(arguments["name"].as_str().unwrap()),
        _ if published_action_tool => Some(name),
        _ => None,
    };
    if action.is_some() {
        let limited = state
            .guards
            .check_action(&app, actor.map(|user| user.user_id.as_str()), || state.guards.client_ip(peer, &headers));
        if let Err(wait) = limited {
            return Err(rate_limited_tool(&id, wait));
        }
    }
    let result = if name == "transfer_read" && anonymous && fixed_file_access {
        Err(anyhow::anyhow!("File not found."))
    } else if name.starts_with("transfer_") {
        transfer_call(&state, &principal, name, &arguments, true).await
    } else if name == "ftps_upload_create" || name == "ftps_upload_status" {
        match actor {
            Some(actor) if name == "ftps_upload_create" => {
                crate::ftps::issue_member_upload(
                    &state,
                    &deployment,
                    &actor.user_id,
                    arguments["destination"].as_str().unwrap_or_default(),
                )
                .await
            }
            Some(actor) => {
                crate::ftps::member_upload_status(
                    &state,
                    &deployment,
                    &actor.user_id,
                    arguments["uploadId"].as_str().unwrap_or_default(),
                )
                .await
            }
            None => Err(anyhow::anyhow!("authentication-required")),
        }
    } else if ACCOUNT_TOOLS.iter().any(|t| t["name"] == name) {
        let client = state.guards.client_ip(peer, &headers);
        match crate::accounts::runtime_tool(&state, &headers, client, name, &arguments).await {
            Ok((value, cookie)) => {
                session_cookie = cookie;
                Ok(value)
            }
            Err(e) => Err(e),
        }
    } else if name == "actions_invoke" {
        let response = crate::actions::invoke_action_pinned(
            state.clone(),
            deployment.clone(),
            crate::actions::RuntimeActionActor::Sdk(actor.cloned()),
            arguments["name"].as_str().unwrap().to_owned(),
            headers.clone(),
            arguments.get("input").cloned().unwrap_or(json!({})),
            deferred_app,
        )
        .await;
        let (result, data_and_identity_only) = runtime_action_result(response);
        limited_response = data_and_identity_only;
        result
    } else if published_action_tool {
        match actor.cloned() {
            Some(actor) => {
                runtime_action_result(
                    crate::actions::invoke_action_pinned(
                        state.clone(),
                        deployment.clone(),
                        crate::actions::RuntimeActionActor::AppMcp(actor),
                        name.to_owned(),
                        headers.clone(),
                        arguments.clone(),
                        None,
                    )
                    .await,
                )
                .0
            }
            None => Err(anyhow::anyhow!("authentication-required")),
        }
    } else {
        runtime_call(&state, &headers, &principal, Some(&app), name, arguments.clone()).await
    };
    if let Some(limits::Busy(wait)) = result.as_ref().err().and_then(|e| e.downcast_ref::<limits::Busy>()) {
        return Err(rate_limited_tool(&id, *wait));
    }
    let require_replica = result.is_ok() && action.is_some_and(|action| state.copies.replica.requires(&app, action));
    let clear_cookie = name == "auth_logout" && result.is_ok();
    let mut response = answer(id, Ok(tool_result(result)));
    if let Some((request, routed, authenticated)) = timing {
        response.extensions_mut().insert(super::http::DrillReply {
            request,
            routed,
            authenticated,
            answered: std::time::Instant::now(),
        });
    }
    if require_replica {
        response.extensions_mut().insert(crate::copies::disk::RequireReplica);
    }
    if limited_response {
        response.extensions_mut().insert(super::http::DataAndIdentityResponse);
    }
    if clear_cookie {
        response.headers_mut().insert(header::SET_COOKIE, crate::cleared_app_cookie(&state, &app, &headers));
    }
    if let Some(cookie) = session_cookie {
        response.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    Ok(response)
}

fn rate_limited_tool(id: &Value, wait: std::time::Duration) -> Response {
    let mut response = Json(
        json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":"rate-limited"}],"isError":true}}),
    )
    .into_response();
    response.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(wait.as_secs().max(1)));
    response
}

fn audit(state: &AppState, principal: &str, name: &str, app: Option<&str>, result: &Result<Value>) {
    if let (Some(sink), Some(app)) = (state.audit.as_ref(), app) {
        sink(principal, name, app, result.is_ok());
    }
}

pub const API_KEY_ON_RUNTIME: &str =
    "An API key works only on the app's HTTP routes and its file read path. The runtime endpoint takes an app session.";

pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    bearer_value(headers.get(header::AUTHORIZATION)?)
}

pub(crate) fn bearer_value(value: &axum::http::HeaderValue) -> Option<&str> {
    value.to_str().ok()?.strip_prefix("Bearer ")
}

const RESERVED_IDS: [&str; 3] = ["domains", "paths", "transfer-quota"];

pub fn valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
        && !RESERVED_IDS.contains(&id)
}

pub fn runtime_tools() -> Vec<Value> {
    let mut tools = vec![
        tool(
            "auth_session",
            "Read the current app user, or the anonymous state when no one is signed in.",
            json!({}),
            &[],
            true,
        ),
        tool("auth_logout", "Revoke the current app session.", json!({}), &[], false),
        tool(
            "actions_invoke",
            "Invoke one declared Server Action as the current app user. Without a session only actions declared anonymous run.",
            json!({"name":{"type":"string"},"input":{"type":"object"}}),
            &["name"],
            false,
        ),
        tool(
            "files_list",
            "List files visible to the current actor. The app-users policy shares all files with users signed in to this app.",
            json!({"folder":{"type":"string"}}),
            &[],
            true,
        ),
        tool(
            "files_read",
            "Open an immutable download transfer for a file this actor may read.",
            json!({"fileId":{"type":"string"}}),
            &["fileId"],
            true,
        ),
        tool(
            "files_upload",
            "Save a completed file transfer. Omit visibility to use the app policy, which defaults to private to the uploader.",
            json!({"transferId":{"type":"string"},"name":{"type":"string"},"type":{"type":"string"},"visibility":{"type":"string","enum":["private","public","app-users"]},"folder":{"type":"string"}}),
            &["transferId", "name"],
            false,
        ),
        tool(
            "files_update",
            "Set the visibility of a file you uploaded. An app with the app-users policy requires that visibility.",
            json!({"fileId":{"type":"string"},"visibility":{"type":"string","enum":["private","public","app-users"]}}),
            &["fileId", "visibility"],
            false,
        ),
        tool(
            "files_delete",
            "Delete a file you uploaded. Its size stops counting against the Deployment's quota and a later read answers File not found. Only its uploader may delete it.",
            json!({"fileId":{"type":"string"}}),
            &["fileId"],
            false,
        ),
        tool(
            "ftps_upload_create",
            "Issue a short-lived FTP / FTPS credential for one member destination. It permits one completed upload. The response names transport, tlsAvailable and plainFtpAvailable. TLS is required unless the destination and installation allow plain FTP.",
            json!({"destination":{"type":"string","minLength":1,"maxLength":100}}),
            &["destination"],
            false,
        ),
        tool(
            "ftps_upload_status",
            "Read the status of one FTPS upload issued to this app account.",
            json!({"uploadId":{"type":"string","minLength":1,"maxLength":100}}),
            &["uploadId"],
            true,
        ),
    ];
    tools.extend(transfer_tools(true));
    tools.extend(account_tools());
    tools
}

pub fn account_tools() -> Vec<Value> {
    vec![
        tool(
            "auth_signup",
            "Start an app account for an email. When the installation requires verification, this sends a link to that email and signs no one in; the person chooses the password when they open it. Otherwise it creates the account with this password and signs in. The answer does not reveal whether the email already has an account.",
            json!({"email":{"type":"string","maxLength":254},"password":{"type":"string","maxLength":1024}}),
            &["email"],
            false,
        ),
        tool(
            "auth_verify",
            "Confirm an email with the token from its verification link and set the account's password. Signs in on success. A token works once.",
            json!({"token":{"type":"string","maxLength":128},"password":{"type":"string","maxLength":1024}}),
            &["token", "password"],
            false,
        ),
        tool(
            "auth_recover",
            "Send a link to choose a new password. The answer is the same whether or not the email has an account.",
            json!({"email":{"type":"string","maxLength":254}}),
            &["email"],
            false,
        ),
        tool(
            "auth_reset",
            "Set a new password with the token from a recovery link. Ends every earlier session of the account and signs in. A token works once.",
            json!({"token":{"type":"string","maxLength":128},"password":{"type":"string","maxLength":1024}}),
            &["token", "password"],
            false,
        ),
    ]
}

pub fn anonymous_runtime_tools() -> Vec<Value> {
    let allowed = [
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
    ];
    runtime_tools().into_iter().filter(|tool| allowed.contains(&tool["name"].as_str().unwrap_or(""))).collect()
}

pub fn transfer_tools(runtime: bool) -> Vec<Value> {
    let mut tools = vec![
        tool(
            "transfer_read",
            "Read one bounded base64 block from a completed download.",
            json!({"transferId":{"type":"string"},"offset":{"type":"integer","minimum":0}}),
            &["transferId", "offset"],
            true,
        ),
        tool(
            "transfer_status",
            "Inspect transfer progress for resuming an upload.",
            json!({"transferId":{"type":"string"}}),
            &["transferId"],
            true,
        ),
        tool(
            "transfer_cancel",
            "Delete a transfer and its temporary bytes. Afterwards transfer_status answers \"Transfer not found or expired.\", which confirms the cancel.",
            json!({"transferId":{"type":"string"}}),
            &["transferId"],
            false,
        ),
        tool(
            "transfer_begin",
            if runtime {
                "Start a size-bounded upload with an expected SHA-256 checksum. A file is at most the installation's per-file limit, which a refusal names."
            } else {
                "Start a size-bounded upload with an expected SHA-256 checksum. An upload is at most 32 MiB unless it names an export component or the assets bundle for a release."
            },
            json!({"size":{"type":"integer","minimum":1},"sha256":{"type":"string","pattern":"^[a-f0-9]{64}$"},"projectId":{"type":"string"},"component":{"type":"string","enum":crate::package::component_names().into_iter().chain(["assets".to_owned()]).collect::<Vec<_>>()},"name":{"type":"string"},"type":{"type":"string"},"visibility":{"type":"string","enum":["private","public","app-users"]},"folder":{"type":"string"}}),
            &["size", "sha256"],
            false,
        ),
        tool(
            "transfer_write",
            "Append a base64 block of at most chunkBytes, which transfer_begin answers, at an exact byte offset. The answer's nextOffset is the offset of the next block, so no transfer_status is needed between writes. Identical retries are accepted.",
            json!({"transferId":{"type":"string"},"offset":{"type":"integer","minimum":0},"data":{"type":"string","maxLength":(if runtime { CHUNK } else { ADMIN_CHUNK }).div_ceil(3)*4}}),
            &["transferId", "offset", "data"],
            false,
        ),
        tool(
            "transfer_complete",
            "Verify upload size and SHA-256 and make the bytes immutable.",
            json!({"transferId":{"type":"string"}}),
            &["transferId"],
            false,
        ),
    ];
    if runtime {
        for t in &mut tools {
            if t["name"] == "transfer_begin" {
                let properties = t["inputSchema"]["properties"].as_object_mut().unwrap();
                properties.remove("projectId");
                properties.remove("component");
            }
        }
    }
    tools
}

pub async fn response_value(response: Response) -> Result<Value> {
    let status = response.status();
    if !status.is_success()
        && let Some(refused) = response.extensions().get::<crate::refusal::Refusal>()
    {
        return Err(refused.clone().into());
    }
    let bytes = axum::body::to_bytes(response.into_body(), MAX_TRANSFER).await?;
    let value: Value = serde_json::from_slice(&bytes)?;
    if !status.is_success() {
        if let Some(refused) = crate::refusal::Refusal::from_http_body(&value) {
            return Err(refused.into());
        }
    }
    anyhow::ensure!(status.is_success(), "{}", value["error"].as_str().unwrap_or("Kernel operation failed."));
    Ok(value["result"].clone())
}

async fn runtime_action(
    state: &AppState,
    headers: &HeaderMap,
    arguments: &Value,
    deferred_app: Option<&str>,
) -> (Result<Value>, bool) {
    let response = crate::actions::invoke_action_for_runtime(
        state.clone(),
        arguments["name"].as_str().unwrap().to_owned(),
        headers.clone(),
        arguments.get("input").cloned().unwrap_or(json!({})),
        deferred_app,
    )
    .await;
    runtime_action_result(response)
}

fn runtime_action_result(reply: crate::actions::ActionReply) -> (Result<Value>, bool) {
    let limited = reply.data_and_identity_only && !reply.result.as_ref().is_err_and(|failure| failure.is_busy());
    (reply.result.map_err(crate::actions::ActionFailure::into_tool_error), limited)
}

pub use crate::deployments::{keep_private, validate_import_release, validate_release};

async fn counted(state: &AppState, app: &str, headers: &HeaderMap) -> bool {
    let deployment = state.deployments.read().await.shared_by_id(app);
    match deployment {
        Some(deployment) => !crate::enter::entered_request(state, &deployment, headers).await,
        None => true,
    }
}

pub async fn runtime_call(
    state: &AppState,
    headers: &HeaderMap,
    principal: &str,
    app: Option<&str>,
    name: &str,
    a: Value,
) -> Result<Value> {
    if name.starts_with("auth_") {
        if let Some(id) = app {
            if let Some(deployment) = state.deployments.read().await.by_id(id) {
                crate::modules::require_on(&deployment.modules, "auth")?;
            }
        }
    }
    if name == "actions_invoke" {
        if let Some(id) = app {
            if let Some(deployment) = state.deployments.read().await.by_id(id) {
                crate::modules::require_on(&deployment.modules, "actions")?;
            }
        }
    }
    match name {
        "auth_session" => {
            let result = response_value(session(State(state.clone()), headers.clone()).await).await;
            if let (Ok(session), Some(id)) = (&result, app) {
                if counted(state, id, headers).await {
                    crate::usage::count(&state.data_root, id, crate::usage::Operation::Session);
                    if let Some(account) = session["userId"].as_str() {
                        crate::usage::count_account(&state.data_root, id, account, crate::usage::AccountKind::Open);
                    }
                }
            }
            result
        }
        "auth_logout" => response_value(logout(State(state.clone()), headers.clone()).await).await,
        "actions_invoke" => runtime_action(state, headers, &a, None).await.0,
        "files_list" => response_value(files::list_files_in(state, headers, a["folder"].as_str()).await).await,
        "files_read" => {
            let mut whole = headers.clone();
            whole.remove(header::RANGE);
            whole.remove(header::IF_NONE_MATCH);
            let response =
                files::serve_file(State(state.clone()), AxumPath(a["fileId"].as_str().unwrap().to_owned()), whole)
                    .await;
            if !response.status().is_success() {
                if let Some(refused) = response.extensions().get::<crate::refusal::Refusal>() {
                    return Err(refused.clone().into());
                }
                anyhow::bail!("File not found.");
            }
            let result = download_body(state, principal, response.into_body()).await;
            if let (Ok(_), Some(id)) = (&result, app) {
                if counted(state, id, headers).await {
                    crate::usage::count(&state.data_root, id, crate::usage::Operation::FileRead);
                }
            }
            result
        }
        "files_upload" => {
            let id = a["transferId"].as_str().unwrap();
            transfer_path(state, id)?;
            let _guard = database_lock(state, &format!("transfer:{id}")).await;
            let request_hash = digest(a.to_string().as_bytes());
            let previous: Option<(String, String)> = crate::transfers::store(state)?
                .query_row(
                    "SELECT request_hash,body FROM file_receipts WHERE transfer_id=?1 AND principal=?2",
                    params![id, principal],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((hash, body)) = previous {
                anyhow::ensure!(hash == request_hash, "Upload retry changed its metadata.");
                return Ok(serde_json::from_str(&body)?);
            }
            let t = transfer(state, principal, &a)?;
            anyhow::ensure!(
                t["complete"] == true && t["direction"] == "upload" && t["directUpload"] != true,
                "File upload is incomplete."
            );
            let upload = files::Upload {
                name: a["name"].as_str(),
                content_type: a.get("type").and_then(Value::as_str),
                visibility: a.get("visibility").and_then(Value::as_str),
                folder: a["folder"].as_str(),
            };
            let source = transfer_path(state, id)?;
            let mut result = response_value(files::upload_from_path(state, headers, upload, &source).await).await?;
            result.as_object_mut().unwrap().remove("url");
            crate::transfers::store(state)?.execute(
                "INSERT INTO file_receipts(transfer_id,principal,request_hash,body,created) VALUES(?1,?2,?3,?4,?5)",
                params![id, principal, request_hash, result.to_string(), now_ms()],
            )?;
            if let Some(deployment) = app {
                if counted(state, deployment, headers).await {
                    crate::usage::count(&state.data_root, deployment, crate::usage::Operation::Upload);
                }
            }
            let result = Ok(result);
            audit(state, principal, name, app, &result);
            result
        }
        "files_update" => {
            let response =
                crate::files::update_file(state, headers, a["fileId"].as_str().unwrap(), a["visibility"].as_str())
                    .await;
            response_value(response).await
        }
        "files_delete" => {
            let result =
                response_value(crate::files::delete_file(state, headers, a["fileId"].as_str().unwrap()).await).await;
            if result.is_ok() {
                audit(state, principal, name, app, &result);
            }
            result
        }
        _ => anyhow::bail!("Unknown runtime tool."),
    }
}

pub fn valid_host(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(host) = crate::server::header_text(headers, header::HOST) else {
        return false;
    };
    let Ok(url) = url::Url::parse(&format!("http://{host}")) else {
        return false;
    };
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    let public = url::Url::parse(&state.public_origin).ok();
    let configured: Vec<url::Url> = state.own_origins.iter().filter_map(|s| url::Url::parse(s).ok()).collect();
    let suffix = state.host_suffix.trim_start_matches('.').to_ascii_lowercase();
    ["localhost", "127.0.0.1", "[::1]", "app.localhost"].contains(&host.as_str())
        || host.ends_with(".localhost")
        || public.as_ref().is_some_and(|u| u.host_str().is_some_and(|h| h.eq_ignore_ascii_case(&host)))
        || configured.iter().any(|u| u.host_str().is_some_and(|h| h.eq_ignore_ascii_case(&host)))
        || public
            .as_ref()
            .and_then(|u| u.host_str())
            .is_some_and(|pub_host| host.ends_with(&format!(".{}", pub_host.to_ascii_lowercase())))
        || (!suffix.is_empty() && host.ends_with(&format!(".{suffix}")))
}

pub fn configured_request_origin(state: &AppState) -> Option<&str> {
    state.own_origins.first().map(String::as_str)
}

pub fn origin(state: &AppState, headers: &HeaderMap) -> String {
    if let Some(origin) = configured_request_origin(state) {
        return origin.trim_end_matches('/').to_owned();
    }
    super::http::host_origin(state, headers)
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, header};
    use serde_json::json;

    async fn mcp_schemas(state: &crate::AppState, cookie: Option<&str>, call: serde_json::Value) -> serde_json::Value {
        use crate::accounts::tests::{APP_HOST, request};
        let mut request = request("POST", APP_HOST, "/_konae/mcp", call);
        if let Some(cookie) = cookie {
            request.headers_mut().insert(header::COOKIE, cookie.parse().unwrap());
        }
        let response = super::runtime(axum::extract::State(state.clone()), request).await;
        let body = axum::body::to_bytes(response.into_body(), 100_000).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn runtime_schemas_follow_the_session_and_current_publication() {
        use crate::accounts::tests::{APP_HOST, app_signup, cookie_of, fixture};
        let app = fixture(crate::auth::Verification::Local, false);
        let cookie = cookie_of(&app_signup(&app, APP_HOST, "member@example.test").await).unwrap();
        let mut deployment = app.app(APP_HOST).await;
        deployment.modules.insert("mcp".into(), json!({"on": true}));
        deployment.modules.insert("actions".into(), json!({"on": true}));
        deployment.actions = json!({"version":1,"actions":{"notes.mine":{
            "kind":"query","access":"authenticated","statement":"SELECT ?1 AS owner LIMIT 1",
            "bindings":[{"source":"actor","field":"id"}],"mcp":{"description":"List my notes."}
        }}})
        .to_string();
        crate::deployments::register_deployment(&app.state, &deployment).await;
        let list = || json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        let mut expected = super::runtime_tools();
        expected.extend(super::published_mcp_tools(&deployment));
        let member = mcp_schemas(&app.state, Some(&cookie), list()).await;
        assert_eq!(member["result"]["tools"], json!(expected));
        let visitor = mcp_schemas(&app.state, None, list()).await;
        assert_eq!(visitor["result"]["tools"], json!(super::anonymous_runtime_tools()));
        let denied = mcp_schemas(
            &app.state,
            None,
            json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"notes.mine","arguments":{}}
            }),
        )
        .await;
        assert_eq!(denied["error"]["code"], -32602);
        deployment.modules.insert("mcp".into(), json!({"on": false}));
        crate::deployments::register_deployment(&app.state, &deployment).await;
        let changed = mcp_schemas(&app.state, Some(&cookie), list()).await;
        assert_eq!(changed["result"]["tools"], json!(super::runtime_tools()));
    }

    #[tokio::test]
    #[ignore = "manual benchmark, run with --release and --nocapture"]
    async fn bench_runtime_schemas() {
        use crate::accounts::tests::{APP_HOST, fixture, request};
        let app = fixture(crate::auth::Verification::Local, false);
        for method in ["ping", "tools/list"] {
            let call = json!({"jsonrpc":"2.0","id":1,"method":method});
            let mut times = Vec::new();
            for iteration in 0..1100 {
                let request = request("POST", APP_HOST, "/_konae/mcp", call.clone());
                let start = std::time::Instant::now();
                let response = super::runtime_reply(app.state.clone(), request).await.unwrap();
                assert!(response.status().is_success());
                if iteration >= 100 {
                    times.push(start.elapsed().as_nanos());
                }
            }
            times.sort_unstable();
            eprintln!("MCP {method} n=1000 p50={} ns p95={} ns", times[499], times[949]);
        }
    }

    #[tokio::test]
    async fn only_an_app_session_can_authorize_an_http_upload() {
        use super::RuntimeCredential;
        use axum::http::StatusCode;
        let actor =
            crate::auth::AuthUser { user_id: "user".into(), name: "user@example.test".into(), entered_by: None };
        let state = super::AppState::for_test(std::path::Path::new("."));
        let identity_guard = crate::AppLock::Identity.acquire(&state, "app", false).await;
        let grant =
            super::super::app_oauth::OAuthCaller { actor: actor.clone(), scopes: Default::default(), identity_guard };
        assert_eq!(RuntimeCredential::Visitor.upload_actor().unwrap_err().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(RuntimeCredential::AppMcp(grant).upload_actor().unwrap_err().status(), StatusCode::FORBIDDEN);
        assert_eq!(RuntimeCredential::Session(actor).upload_actor().unwrap().user_id, "user");
    }

    #[tokio::test]
    async fn direct_upload_runs_over_loopback_and_reads_only_after_indexing() {
        use axum::Router;
        use reqwest::Client;
        use sha2::Digest;
        use std::time::Instant;

        let root = std::env::temp_dir().join(format!("konae-direct-upload-{}", uuid::Uuid::new_v4()));
        let (state, mut headers) = crate::tests::login_test_state(&root, "public").await;
        let deployment = state.deployments.read().await.values().next().unwrap().clone();
        let session = crate::accounts::app_store(&state, &deployment)
            .unwrap()
            .signup("upload@example.test", "laboratory-password")
            .unwrap();
        let cookie = format!("{}={}", crate::app_cookie_name(&state, &deployment.id, &headers), session.token);
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        headers.insert(header::ORIGIN, "http://login-test.localhost".parse().unwrap());

        let app = Router::new().merge(super::routes()).merge(crate::http::routes()).with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let serving = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = Client::new();
        let endpoint = format!("http://{address}/_konae/mcp");
        let base_headers = || {
            let mut request_headers = reqwest::header::HeaderMap::new();
            request_headers.insert("host", "login-test.localhost".parse().unwrap());
            request_headers.insert("origin", "http://login-test.localhost".parse().unwrap());
            request_headers.insert("cookie", cookie.parse().unwrap());
            request_headers
        };
        let tool_call = |id: u64, name: &'static str, arguments: serde_json::Value| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let call = |id: u64, name: &'static str, arguments: serde_json::Value| {
            let client = client.clone();
            let endpoint = endpoint.clone();
            let request_headers = base_headers();
            async move {
                let response = client
                    .post(endpoint)
                    .headers(request_headers)
                    .json(&tool_call(id, name, arguments))
                    .send()
                    .await
                    .unwrap();
                let body: serde_json::Value = response.json().await.unwrap();
                assert!(body["result"]["isError"] != true, "{body}");
                body["result"]["structuredContent"]["result"].clone()
            }
        };

        for size in [512 * 1024usize, 1024 * 1024] {
            let mut jpeg = vec![0u8; size];
            jpeg[0..2].copy_from_slice(&[0xff, 0xd8]);
            jpeg[size - 2..].copy_from_slice(&[0xff, 0xd9]);
            let sha256 = hex::encode(sha2::Sha256::digest(&jpeg));
            let started = Instant::now();
            let upload = call(
                1,
                "transfer_begin",
                json!({"size":size,"sha256":sha256,"name":"lab.jpg","type":"image/jpeg","folder":"patients/p-42"}),
            )
            .await;
            let upload_url = format!("http://{address}{}", upload["uploadUrl"].as_str().unwrap());
            let put = client.put(upload_url).headers(base_headers()).body(jpeg.clone()).send().await.unwrap();
            assert!(put.status().is_success());
            let result: serde_json::Value = put.json().await.unwrap();
            let file_id = result["result"]["id"].as_str().unwrap();
            assert_eq!(result["result"]["folder"], "patients/p-42");
            let folder = call(2, "files_list", json!({"folder":"patients/p-42"})).await;
            assert!(folder.as_array().unwrap().iter().any(|file| file["id"] == file_id));
            assert_eq!(call(3, "files_list", json!({"folder":"patients"})).await, json!([]));
            println!("direct upload {size} bytes: 2 HTTP requests, {:?}", started.elapsed());
            let read = client
                .get(format!("http://{address}/_konae/files/{file_id}"))
                .headers(base_headers())
                .send()
                .await
                .unwrap();
            assert!(read.status().is_success());
            assert_eq!(read.bytes().await.unwrap().as_ref(), jpeg);

            let sha256 = hex::encode(sha2::Sha256::digest(&jpeg));
            let started = Instant::now();
            let transfer = call(10, "transfer_begin", json!({"size":size,"sha256":sha256})).await;
            let legacy_put = client
                .put(format!("http://{address}/_konae/transfers/{}", transfer["transferId"].as_str().unwrap()))
                .headers(base_headers())
                .body(jpeg.clone())
                .send()
                .await
                .unwrap();
            assert!(legacy_put.status().is_success());
            let saved = call(
                11,
                "files_upload",
                json!({"transferId":transfer["transferId"],"name":"lab.jpg","type":"image/jpeg","folder":"archive"}),
            )
            .await;
            assert_eq!(saved["folder"], "archive");
            call(12, "transfer_cancel", json!({"transferId":transfer["transferId"]})).await;
            println!("legacy upload {size} bytes: 4 HTTP requests, {:?}", started.elapsed());
            let read = client
                .get(format!("http://{address}/_konae/files/{}", saved["id"].as_str().unwrap()))
                .headers(base_headers())
                .send()
                .await
                .unwrap();
            assert!(read.status().is_success());
            assert_eq!(read.bytes().await.unwrap().as_ref(), jpeg);
        }

        let other_session = crate::accounts::app_store(&state, &deployment)
            .unwrap()
            .signup("other@example.test", "laboratory-password")
            .unwrap();
        let bytes = b"actor scoped";
        let upload = call(
            20,
            "transfer_begin",
            json!({
            "size": bytes.len(),
            "sha256": hex::encode(sha2::Sha256::digest(bytes)),
            "name": "actor.jpg",
            "type": "image/jpeg" }),
        )
        .await;
        let upload_url = format!("http://{address}{}", upload["uploadUrl"].as_str().unwrap());
        let mut other_headers = base_headers();
        other_headers.insert(
            "cookie",
            format!("{}={}", crate::app_cookie_name(&state, &deployment.id, &headers), other_session.token)
                .parse()
                .unwrap(),
        );
        let other_list = client
            .post(&endpoint)
            .headers(other_headers.clone())
            .json(&tool_call(19, "files_list", json!({"folder":"patients/p-42"})))
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(other_list["result"]["structuredContent"]["result"], json!([]));
        let invalid = client.post(&endpoint).headers(base_headers())
            .json(&tool_call(18, "transfer_begin", json!({
                "size": bytes.len(), "sha256": crate::digest(bytes), "name": "invalid.jpg", "folder": "patients/../archive"
            }))).send().await.unwrap().json::<serde_json::Value>().await.unwrap();
        assert_eq!(invalid["result"]["isError"], true, "{invalid}");
        assert!(invalid.to_string().contains(crate::files::INVALID_FOLDER), "{invalid}");
        let refused = client.put(&upload_url).headers(other_headers).body(bytes.to_vec()).send().await.unwrap();
        assert_eq!(refused.status(), reqwest::StatusCode::BAD_REQUEST);
        let accepted = client.put(&upload_url).headers(base_headers()).body(bytes.to_vec()).send().await.unwrap();
        assert!(accepted.status().is_success());

        let retry_bytes = b"retry body";
        let retry_hash = hex::encode(sha2::Sha256::digest(retry_bytes));
        let upload = call(
            2,
            "transfer_begin",
            json!({"size":retry_bytes.len(),"sha256":retry_hash,"name":"retry.jpg","type":"image/jpeg"}),
        )
        .await;
        let retry_url = format!("http://{address}{}", upload["uploadUrl"].as_str().unwrap());
        let transfer_id = upload["transferId"].as_str().unwrap();
        let transfer_record: (String, String, i64) = crate::transfers::store(&state)
            .unwrap()
            .query_row("SELECT principal,body,expires FROM transfers WHERE id=?1", [transfer_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
        let bad = client.put(&retry_url).headers(base_headers()).body("bad").send().await.unwrap();
        assert_eq!(bad.status(), reqwest::StatusCode::BAD_REQUEST);
        let first = client.put(&retry_url).headers(base_headers()).body(retry_bytes.to_vec()).send().await.unwrap();
        assert!(first.status().is_success());
        let first: serde_json::Value = first.json().await.unwrap();
        let replay = client.put(&retry_url).headers(base_headers()).body(retry_bytes.to_vec()).send().await.unwrap();
        assert!(replay.status().is_success());
        let replay: serde_json::Value = replay.json().await.unwrap();
        assert_eq!(first["result"]["id"], replay["result"]["id"]);

        // Restore the pending transfer to reproduce an interruption before the receipt committed.
        {
            let mut database = crate::transfers::store(&state).unwrap();
            let transaction = database.transaction().unwrap();
            transaction.execute("DELETE FROM file_receipts WHERE transfer_id=?1", [transfer_id]).unwrap();
            transaction
                .execute(
                    "INSERT INTO transfers(id,principal,body,expires) VALUES(?1,?2,?3,?4)",
                    rusqlite::params![transfer_id, transfer_record.0, transfer_record.1, transfer_record.2],
                )
                .unwrap();
            transaction.commit().unwrap();
        }
        let recovered = client.put(&retry_url).headers(base_headers()).body(retry_bytes.to_vec()).send().await.unwrap();
        assert_eq!(recovered.status(), reqwest::StatusCode::OK);
        let recovered: serde_json::Value = recovered.json().await.unwrap();
        assert_eq!(first["result"], recovered["result"]);
        let files = call(21, "files_list", json!({})).await;
        assert_eq!(files.as_array().unwrap().iter().filter(|file| file["name"] == "retry.jpg").count(), 1);

        let missing: serde_json::Value = client
            .post(&endpoint)
            .headers(base_headers())
            .json(&tool_call(22, "files_read", json!({"fileId": uuid::Uuid::new_v4().to_string()})))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(missing["result"]["content"][0]["text"], "File not found.");
        assert!(missing["result"].get("structuredContent").is_none());

        state.deployments.write().await.get_mut(&deployment.hostname).unwrap().modules.get_mut("files").unwrap()["on"] =
            json!(false);
        let file_id = first["result"]["id"].as_str().unwrap();
        let http = client
            .get(format!("http://{address}/_konae/files/{file_id}"))
            .headers(base_headers())
            .send()
            .await
            .unwrap();
        assert_eq!(http.status(), reqwest::StatusCode::BAD_REQUEST);
        let http: serde_json::Value = http.json().await.unwrap();
        let mcp: serde_json::Value = client
            .post(&endpoint)
            .headers(base_headers())
            .json(&tool_call(23, "files_read", json!({"fileId":file_id})))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let refused = &mcp["result"]["structuredContent"]["error"];
        assert_eq!(refused["code"], "module.off");
        assert_eq!(refused["code"], http["code"]);
        assert_eq!(refused["message"], http["error"]);
        assert_eq!(refused["hint"], http["hint"]);
        assert_eq!(mcp["result"]["content"][0]["text"], refused["message"]);

        serving.abort();
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[test]
    fn the_instructions_name_only_runtime_tools() {
        let served: Vec<String> =
            super::runtime_tools().iter().filter_map(|tool| tool["name"].as_str().map(str::to_owned)).collect();
        let named: Vec<&str> = super::INSTRUCTIONS
            .split(|c: char| !(c.is_ascii_lowercase() || c == '_'))
            .filter(|word| word.contains('_'))
            .collect();
        assert!(!named.is_empty());
        for word in named {
            assert!(served.iter().any(|name| name == word), "{word} is not a runtime tool");
        }
    }

    #[test]
    fn ftps_upload_tools_are_signed_in_and_take_no_actor_argument() {
        let runtime = super::runtime_tools();
        for name in ["ftps_upload_create", "ftps_upload_status"] {
            let tool = runtime.iter().find(|tool| tool["name"] == name).unwrap();
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
            assert!(tool["inputSchema"]["properties"].get("userId").is_none());
        }
        let create = runtime.iter().find(|tool| tool["name"] == "ftps_upload_create").unwrap();
        assert_eq!(create["inputSchema"]["required"], json!(["destination"]));
        let status = runtime.iter().find(|tool| tool["name"] == "ftps_upload_status").unwrap();
        assert_eq!(status["inputSchema"]["required"], json!(["uploadId"]));
        let anonymous = super::anonymous_runtime_tools();
        assert!(
            anonymous
                .iter()
                .all(|tool| !["ftps_upload_create", "ftps_upload_status"].contains(&tool["name"].as_str().unwrap()))
        );
    }

    #[test]
    fn app_mcp_catalog_uses_only_published_authenticated_query_declarations() {
        let deployment: crate::Deployment = serde_json::from_value(json!({
            "id":"notes","projectId":"notes","projectName":"Notes","slug":"notes","url":"https://notes.example",
            "createdAt":1,"manifest":{},"hostname":"notes.example","artifactVersion":"1",
            "signupPolicy":{"mode":"open","allowlist":[]},"signInMethods":["password"],
            "modules":{"actions":{"on":true},"auth":{"on":true},"mcp":{"on":true}},
            "actions":"{\"version\":1,\"actions\":{\"notes.mine\":{\"kind\":\"query\",\"access\":\"authenticated\",\"statement\":\"SELECT id FROM notes WHERE user_id=?1 LIMIT 20\",\"bindings\":[{\"source\":\"actor\",\"field\":\"id\"}],\"mcp\":{\"description\":\"List my notes.\"}},\"notes.hidden\":{\"kind\":\"query\",\"access\":\"authenticated\",\"statement\":\"SELECT id FROM notes LIMIT 20\",\"bindings\":[]}}}"
        })).unwrap();
        let tools = super::published_mcp_tools(&deployment);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "notes.mine");
        assert_eq!(tools[0]["description"], "List my notes.");
        assert_eq!(tools[0]["inputSchema"]["additionalProperties"], false);

        let mut blank = deployment.clone();
        blank.actions = blank.actions.replace("List my notes.", "  ");
        assert!(super::published_mcp_tools(&blank).is_empty());

        let mut opted_out = deployment.clone();
        opted_out.modules.get_mut("mcp").unwrap()["on"] = json!(false);
        assert!(super::published_mcp_tools(&opted_out).is_empty());
    }

    fn headers(host: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, host.parse().unwrap());
        headers
    }

    #[test]
    fn valid_host_accepts_a_generated_app_hostname() {
        let root = std::env::temp_dir().join(format!("konae-valid-host-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let mut state = crate::AppState::for_test(&root);
        state.public_origin = "https://app.konae.es".into();
        state.host_suffix = "konae.es".into();
        assert!(super::valid_host(&state, &headers("kamynando2.konae.es")));
        assert!(super::valid_host(&state, &headers("app.konae.es")));
        assert!(!super::valid_host(&state, &headers("evil.example")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn package_module_state_uses_the_same_validation_as_initial_modules() {
        let root = std::env::temp_dir().join(format!("konae-package-module-state-{}", uuid::Uuid::new_v4()));
        let state = crate::AppState::for_test(&root);
        let input: crate::DeployInput = serde_json::from_value(serde_json::json!({
            "project":{"id":"app","name":"App","slug":"app","manifest":{},"files":{}},
            "visibility":"public","artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<main>App</main>"}},
            "initialPackage":{"manifest":{"modules":{"http":{"on":"yes"}}},"components":{}}
        })).unwrap();
        let error = super::validate_release(&state, &input, None).await.unwrap_err();
        assert_eq!(error.to_string(), "Module http option on must be a boolean.");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn first_release_refuses_http_and_calls_that_are_explicitly_off() {
        let root = std::env::temp_dir().join(format!("konae-release-modules-off-{}", uuid::Uuid::new_v4()));
        let state = crate::AppState::for_test(&root);
        let cases = [
            (
                "http",
                r#"{"version":1,"actions":{"hooks.receive":{"kind":"mutation","access":"anonymous","statement":"SELECT 1","bindings":[],"http":{"method":"POST","path":"/hooks"}}}}"#,
            ),
            (
                "calls",
                r#"{"version":1,"actions":{"notify.send":{"kind":"call","access":"anonymous","method":"POST","url":"https://example.test","bindings":[]}}}"#,
            ),
        ];
        for (module, actions) in cases {
            let input: crate::DeployInput = serde_json::from_value(serde_json::json!({
                "project":{"id":"app","name":"App","slug":"app","manifest":{},"files":{"actions.json":actions,"schema.sql":""}},
                "visibility":"public","artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<main>App</main>"}},
                "initialModules":{"actions":{"on":true},"http":{"on":false},"calls":{"on":false}}
            })).unwrap();
            let error = super::validate_release(&state, &input, None).await.unwrap_err();
            assert_eq!(
                error.to_string(),
                format!(
                    "Module {module} is off. Turn it on with module_set or in Settings > Features for a published app, or in the folder's konae.json for a local run."
                )
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn first_release_uses_the_shared_module_check_order() {
        let root = std::env::temp_dir().join(format!("konae-release-module-order-{}", uuid::Uuid::new_v4()));
        let state = crate::AppState::for_test(&root);
        let input: crate::DeployInput = serde_json::from_value(serde_json::json!({
            "project":{"id":"app","name":"App","slug":"app","manifest":{},"files":{
                "actions.json":"{\"version\":1,\"actions\":{\"hooks.receive\":{\"kind\":\"mutation\",\"access\":\"anonymous\",\"statement\":\"SELECT 1\",\"bindings\":[],\"http\":{\"method\":\"POST\",\"path\":\"/hooks\"}}}}",
                "schema.sql":""
            }},
            "visibility":"public","artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<main>App</main>","app.js":"await miniapp.files.list();"}},
            "initialModules":{"actions":{"on":false},"files":{"on":false},"http":{"on":false},"calls":{"on":false}}
        })).unwrap();
        let error = super::validate_release(&state, &input, None).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Module files is off. Turn it on with module_set or in Settings > Features for a published app, or in the folder's konae.json for a local run."
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn first_release_refuses_http_and_calls_when_actions_is_off() {
        let root = std::env::temp_dir().join(format!("konae-release-module-requires-{}", uuid::Uuid::new_v4()));
        let state = crate::AppState::for_test(&root);
        for module in ["http", "calls"] {
            let input: crate::DeployInput = serde_json::from_value(serde_json::json!({
                "project":{"id":"app","name":"App","slug":"app","manifest":{},"files":{"actions.json":"{\"version\":1,\"actions\":{}}","schema.sql":""}},
                "visibility":"public","artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<main>App</main>"}},
                "initialModules":{"actions":{"on":false},"http":{"on":false},"calls":{"on":false},(module):{"on":true}}
            })).unwrap();
            let error = super::validate_release(&state, &input, None).await.unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("Module {module} requires actions, which is off. Turn actions on first.")
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }
}
