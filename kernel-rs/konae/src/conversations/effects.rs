use super::*;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, MutexGuard};

pub(super) async fn list_effects(
    State(state): State<Konae>,
    AxumPath((project, conversation)): AxumPath<(String, String)>,
    request: Request,
) -> Response {
    let (owner, db) = match owner_request(&state, request.headers().clone(), &project).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let active = match running_effects() {
        Ok(value) => value,
        Err(_) => {
            return fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "Project effect registry is unavailable.",
            );
        }
    };
    match db.prepare("SELECT call_id,executor_id,generation,tool,effect_class,state,observation_call_id,created_at,updated_at,intent,refusal FROM conversation_effects WHERE owner=?1 AND project=?2 AND conversation=?3 ORDER BY created_at DESC,call_id DESC LIMIT 50") {
        Ok(mut q)=>match q.query_map(params![owner,project,conversation],|r| {
            let call_id: String = r.get(0)?;
            let intent: Option<String> = r.get(9)?;
            let stored_state: String = r.get(5)?;
            let visible_state = if stored_state == "running" && !active.contains(&EffectKey::new(&state, &owner, &project, &call_id)) { "unknown" } else { &stored_state };
            Ok(json!({"callId":call_id,"executorId":r.get::<_,String>(1)?,"generation":r.get::<_,i64>(2)? ,"tool":r.get::<_,String>(3)? ,"effectClass":r.get::<_,String>(4)? ,"state":visible_state,"observationCallId":r.get::<_,Option<String>>(6)? ,"createdAt":r.get::<_,i64>(7)? ,"updatedAt":r.get::<_,i64>(8)? ,"intent":intent.and_then(|value|serde_json::from_str::<Value>(&value).ok()),"refusal":r.get::<_,Option<String>>(10)?}))
        }) {
            Ok(rows)=>match rows.collect::<rusqlite::Result<Vec<_>>>() {Ok(items)=>json_response(json!({"items":items,"limit":50})),Err(e)=>internal(e)},Err(e)=>internal(e)
        },Err(e)=>internal(e)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EffectSettlement {
    state: String,
    result: Option<Box<RawValue>>,
    refusal: Option<String>,
    observation_call_id: Option<String>,
    acknowledgement: Option<String>,
}
pub(super) async fn read_effect(
    State(state): State<Konae>,
    AxumPath((project, conversation, call_id)): AxumPath<(String, String, String)>,
    request: Request,
) -> Response {
    let (owner, db) = match owner_request(&state, request.headers().clone(), &project).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let active = match running_effects() {
        Ok(value) => value,
        Err(_) => {
            return fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "Project effect registry is unavailable.",
            );
        }
    };
    match db.query_row("SELECT tool,effect_class,state,result,refusal,observation_call_id,created_at,updated_at FROM conversation_effects WHERE owner=?1 AND project=?2 AND conversation=?3 AND call_id=?4",params![owner,project,conversation,call_id],|r|{
        let stored_state: String = r.get(2)?;
        let visible_state = if stored_state == "running" && !active.contains(&EffectKey::new(&state, &owner, &project, &call_id)) { "unknown" } else { &stored_state };
        Ok(json!({"callId":call_id,"tool":r.get::<_,String>(0)? ,"effectClass":r.get::<_,String>(1)? ,"state":visible_state,"result":r.get::<_,Option<String>>(3)?.and_then(|s|serde_json::from_str::<Value>(&s).ok()),"refusal":r.get::<_,Option<String>>(4)? ,"observationCallId":r.get::<_,Option<String>>(5)? ,"createdAt":r.get::<_,i64>(6)? ,"updatedAt":r.get::<_,i64>(7)?}))
    }) { Ok(v)=>json_response(v),Err(_)=>fail(StatusCode::NOT_FOUND,"Effect receipt is not available.") }
}
pub(super) async fn settle_effect(
    State(state): State<Konae>,
    AxumPath((project, conversation, call_id)): AxumPath<(String, String, String)>,
    request: Request,
) -> Response {
    let (owner, mut db) = match owner_request(&state, request.headers().clone(), &project).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let bytes = match to_bytes(request.into_body(), BODY_LIMIT).await {
        Ok(v) => v,
        Err(_) => {
            return fail(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Effect settlement exceeds 4 MiB.",
            );
        }
    };
    let input: EffectSettlement = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return fail(StatusCode::BAD_REQUEST, "Invalid effect settlement."),
    };
    if input.state != "acknowledged"
        || input.refusal.is_some()
        || input.result.is_some()
        || input.observation_call_id.is_some()
        || input
            .acknowledgement
            .as_ref()
            .is_some_and(|s| s.len() > 512)
    {
        return fail(
            StatusCode::BAD_REQUEST,
            "Only an explicit informed acknowledgement can be recorded here; observations must use the authorized MCP read-back.",
        );
    }
    let Some(acknowledgement) = input
        .acknowledgement
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    else {
        return fail(
            StatusCode::BAD_REQUEST,
            "An informed acknowledgement must name the owner's decision.",
        );
    };
    let tx = match db.transaction_with_behavior(TransactionBehavior::Immediate) {
        Ok(tx) => tx,
        Err(error) => return internal(error),
    };
    let active = match running_effects() {
        Ok(active) => active.contains(&EffectKey::new(&state, &owner, &project, &call_id)),
        Err(message) => return fail(StatusCode::SERVICE_UNAVAILABLE, &message),
    };
    let now = now_ms();
    let changed = match tx.execute(
        "UPDATE conversation_effects SET state='acknowledged',refusal=?5,updated_at=?6
         WHERE owner=?1 AND project=?2 AND conversation=?3 AND call_id=?4
           AND state IN ('unknown','running') AND NOT ?7",
        params![
            owner,
            project,
            conversation,
            call_id,
            format!("Owner acknowledged unresolved outcome: {acknowledgement}"),
            now,
            active
        ],
    ) {
        Ok(changed) => changed,
        Err(error) => return internal(error),
    };
    if changed == 0 {
        return fail(
            StatusCode::CONFLICT,
            "Effect is already settled or unavailable.",
        );
    }
    if let Err(error) = tx.commit() {
        return internal(error);
    }
    json_response(json!({"callId":call_id,"state":input.state,"updatedAt":now}))
}

pub(crate) struct AgentExecution<'a> {
    pub project: &'a str,
    pub conversation: &'a str,
    pub executor: &'a str,
    pub generation: i64,
    pub call_id: &'a str,
    pub observes: Option<&'a str>,
}

impl AgentExecution<'_> {
    pub(crate) async fn admit(
        self,
        state: &Konae,
        owner: &str,
        tool: &str,
        args: &Value,
    ) -> Result<AdmittedCall, String> {
        let _admission = project_effect_lock(state, self.project).await;
        let Self {
            project,
            conversation,
            executor,
            generation,
            call_id,
            observes,
        } = self;
        if call_id.is_empty() || call_id.len() > 128 || executor.is_empty() || executor.len() > 128
        {
            return Err("Agent execution identity is invalid.".into());
        }
        let mut db = crate::database::store(state).map_err(|e| e.to_string())?;
        schema(&db).map_err(|e| e.to_string())?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let now = now_ms();
        let bound_project = if let Some(id) = args["projectId"].as_str() {
            Some(id.to_owned())
        } else if tool == "release_apply" {
            let plan = args["planId"].as_str().unwrap_or_default();
            tx.query_row("SELECT project FROM plans WHERE id=?1", [plan], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .map_err(|e| e.to_string())?
        } else {
            None
        };
        if bound_project.as_deref().is_some_and(|id| id != project) {
            return Err(
                "Agent MCP call refused: its project binding does not match the leased project."
                    .into(),
            );
        }
        let live:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM conversation_execution_leases WHERE owner=?1 AND project=?2 AND conversation=?3 AND executor_id=?4 AND generation=?5 AND expires_at>?6)",params![owner,project,conversation,executor,generation,now],|r|r.get(0)).unwrap_or(false);
        let staging = project_build_transfer(&tx, owner, project, conversation, tool, args, now)?;
        let is_write = !staging && agent_tool_writes(tool, args);
        let observed_write: Option<(String, String, Option<String>)> = if let Some(original) = observes {
            tx.query_row(
            "SELECT tool,state,intent FROM conversation_effects WHERE owner=?1 AND project=?2 AND conversation=?3 AND call_id=?4 AND state IN ('unknown','running')",
            params![owner, project, conversation, original],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?
        } else {
            None
        };
        let authorized_observation = if let (Some(original), Some((original_tool, stored_state, intent))) =
            (observes, observed_write.as_ref())
        {
            let documented_read = effect_read_back_tool(original_tool, intent.as_deref());
            let read_project = args["projectId"].as_str();
            if documented_read != Some(tool)
                || is_write
                || read_project.is_some_and(|id| id != project)
                || (read_tool_requires_project(tool) && read_project != Some(project))
            {
                return Err(
                    "This is not the documented read-back for the selected effect and project."
                        .into(),
                );
            }
            if tool == "release_read" {
                let plan = intent.as_deref().and_then(|value| serde_json::from_str::<Value>(value).ok());
                if plan.as_ref().and_then(|value| value["planId"].as_str()) != args["planId"].as_str()
                    || args["planId"].as_str().is_none()
                {
                    return Err("Release read-back must name the plan admitted by this effect.".into());
                }
            }
            if tool == "project_build_read" {
                let intent = intent.as_deref().and_then(|v| serde_json::from_str::<Value>(v).ok())
                    .ok_or("Missing build read-back identity.")?;
                let matches_job = if let Some(request) = intent["requestId"].as_str() {
                    args["requestId"] == request || args["buildId"].as_str().is_some_and(|job|
                        crate::builds::open(&state.data_root).and_then(|db| crate::builds::jobs::find_by_request(&db, owner, project, request)).is_ok_and(|id| id == job))
                } else {
                    intent["buildId"].is_string() && intent["buildId"] == args["buildId"]
                };
                if !matches_job {
                    return Err("Build read-back must name the job admitted by this effect.".into());
                }
            }
            if original_tool == "database_execute"
                && (args["operation"].as_str() != Some("sql")
                    || !agent_sql_is_bounded_read(args["input"]["sql"].as_str().unwrap_or("")))
            {
                return Err("A database effect read-back needs one bounded, read-only SELECT against this project.".into());
            }
            if stored_state == "running" {
                if running_effects()?.contains(&EffectKey::new(state, owner, project, original)) {
                    return Err(
                        "The original MCP write is still running; read-back is not available yet."
                            .into(),
                    );
                }
                tx.execute("UPDATE conversation_effects SET state='unknown',updated_at=?5 WHERE owner=?1 AND project=?2 AND conversation=?3 AND call_id=?4 AND state='running'",params![owner,project,conversation,original,now]).map_err(|e|e.to_string())?;
            }
            true
        } else {
            false
        };
        if observes.is_some() && !authorized_observation {
            return Err("The original effect is not awaiting its documented read-back.".into());
        }
        if !live && !authorized_observation {
            return Err(
                "Agent MCP call refused: project execution lease is expired or fenced.".into(),
            );
        }
        let running = if is_write {
            let blocked:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM conversation_effects WHERE owner=?1 AND project=?2 AND state IN ('running','unknown'))",params![owner,project],|r|r.get(0)).unwrap_or(true);
            if blocked {
                return Err("Agent MCP write refused: a previous effect is still running or has an unknown outcome; reconcile it before continuing.".into());
            }
            let canonical = serde_json::to_vec(args).map_err(|e| e.to_string())?;
            let hash = hex::encode(Sha256::digest(&canonical));
            let intent_field = match tool {
                "release_apply" => Some("planId"),
                "project_build" | "project_dependencies_edit" => Some("requestId"),
                "project_build_cancel" => Some("buildId"),
                _ => None,
            };
            let intent = intent_field.and_then(|field| args[field].as_str().map(|id| json!({ (field): id }).to_string()));
            let inserted=tx.execute("INSERT INTO conversation_effects(owner,project,conversation,call_id,executor_id,generation,tool,effect_class,args_hash,intent,state,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'running',?11,?11)",params![owner,project,conversation,call_id,executor,generation,tool,if tool=="release_apply" {"publish"} else {"write"},hash,intent,now]).map_err(|e|e.to_string())?;
            if inserted != 1 {
                return Err("Agent MCP call ID was already admitted; inspect its receipt before taking another action.".into());
            }
            if metadata_bytes(&tx, owner).map_err(|e| e.to_string())? > OWNER_METADATA_LIMIT {
                return Err("Project effect receipts reached the owner's conversation metadata quota; no MCP write was dispatched.".into());
            }
            Some(RunningEffect::register(EffectKey::new(
                state, owner, project, call_id,
            ))?)
        } else {
            None
        };
        tx.commit().map_err(|error| error.to_string())?;
        Ok(AdmittedCall {
            owner: owner.to_owned(),
            project: project.to_owned(),
            conversation: conversation.to_owned(),
            call_id: call_id.to_owned(),
            tool: tool.to_owned(),
            running,
            observes: observes.map(str::to_owned),
        })
    }
}

pub(crate) struct AdmittedCall {
    owner: String,
    project: String,
    conversation: String,
    call_id: String,
    tool: String,
    running: Option<RunningEffect>,
    observes: Option<String>,
}

impl AdmittedCall {
    #[cfg(test)]
    pub(super) fn is_write(&self) -> bool {
        self.running.is_some()
    }

    pub(crate) fn finish(
        self,
        state: &Konae,
        success: bool,
        definitive_refusal: bool,
    ) -> Result<(), String> {
        let Self {
            owner,
            project,
            conversation,
            call_id,
            tool,
            running,
            observes,
        } = self;
        let now = now_ms();
        if let Some(running) = running {
            let status = if definitive_refusal {
                "refused"
            } else {
                "unknown"
            };
            let refusal = definitive_refusal.then(|| {
                if tool == "project_sources_save" {
                    "Source revision compare-and-swap refused this write before mutation."
                } else {
                    "The platform definitively refused this write before mutation."
                }
            });
            let db = crate::database::store(state).map_err(|error| error.to_string())?;
            db.execute(
                "UPDATE conversation_effects SET state=?5,refusal=?6,updated_at=?7
                 WHERE owner=?1 AND project=?2 AND conversation=?3 AND call_id=?4 AND state='running'",
                params![owner, project, conversation, call_id, status, refusal, now],
            ).map_err(|error| error.to_string())?;
            drop(running);
        }
        if success {
            if let Some(original) = observes {
                let db = crate::database::store(state).map_err(|error| error.to_string())?;
                if !readback_matches(&db, &owner, &project, &original, &tool)? {
                    return Err(
                        "This read is not the documented read-back for the pending effect.".into(),
                    );
                }
                let changed = db.execute(
                    "UPDATE conversation_effects SET state='observed',observation_call_id=?5,updated_at=?6
                     WHERE owner=?1 AND project=?2 AND conversation=?3 AND call_id=?4 AND state='unknown'",
                    params![owner, project, conversation, original, call_id, now],
                ).map_err(|error| error.to_string())?;
                if changed != 1 {
                    return Err("The original write is not awaiting read-back.".into());
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct EffectKey {
    installation: PathBuf,
    owner: String,
    project: String,
    call_id: String,
}

impl EffectKey {
    fn new(state: &Konae, owner: &str, project: &str, call_id: &str) -> Self {
        Self {
            installation: state.data_root.clone(),
            owner: owner.to_owned(),
            project: project.to_owned(),
            call_id: call_id.to_owned(),
        }
    }
}

fn running_effects() -> Result<MutexGuard<'static, HashSet<EffectKey>>, String> {
    static RUNNING: LazyLock<Mutex<HashSet<EffectKey>>> =
        LazyLock::new(|| Mutex::new(HashSet::new()));
    RUNNING
        .lock()
        .map_err(|_| "Agent effect registry is unavailable.".to_owned())
}

struct RunningEffect {
    key: EffectKey,
}

impl RunningEffect {
    fn register(key: EffectKey) -> Result<Self, String> {
        let mut active = running_effects()?;
        if !active.insert(key.clone()) {
            return Err("Agent MCP call ID was already admitted; inspect its receipt before taking another action.".into());
        }
        Ok(Self { key })
    }
}

impl Drop for RunningEffect {
    fn drop(&mut self) {
        if let Ok(mut active) = running_effects() {
            active.remove(&self.key);
        }
    }
}

async fn project_effect_lock(state: &Konae, project: &str) -> kernel::NamedLockGuard {
    database_lock(state, &format!("conversation-effects:{project}")).await
}

pub(crate) async fn guard_project_deletion(
    state: &Konae,
    owner: &str,
    project: &str,
) -> Result<kernel::NamedLockGuard, String> {
    let guard = project_effect_lock(state, project).await;
    if running_effects()?.iter().any(|key| {
        key.installation == state.data_root && key.owner == owner && key.project == project
    }) {
        return Err("This project still has a running agent write. Wait for it to finish before deleting the project.".into());
    }
    Ok(guard)
}

fn read_tool_requires_project(tool: &str) -> bool {
    !matches!(
        tool,
        "auth_session"
            | "mail_status"
            | "projects_list"
            | "tokens_list"
            | "transfer_status"
            | "transfer_read"
    )
}
fn readback_matches(
    db: &Connection,
    owner: &str,
    project: &str,
    call_id: &str,
    read_tool: &str,
) -> Result<bool, String> {
    let write: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT tool,intent FROM conversation_effects WHERE owner=?1 AND project=?2 AND call_id=?3",
            params![owner, project, call_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(write.and_then(|(tool, intent)| effect_read_back_tool(&tool, intent.as_deref())) == Some(read_tool))
}

fn effect_read_back_tool(tool: &str, intent: Option<&str>) -> Option<&'static str> {
    if tool == "release_apply" && intent.is_none() {
        return Some("project_inspect");
    }
    read_back_tool(tool)
}

fn read_back_tool(tool: &str) -> Option<&'static str> {
    crate::guide::READ_BACK
        .iter()
        .find(|(write, _)| *write == tool)
        .map(|(_, read)| *read)
}

fn project_build_transfer(
    db: &Connection, owner: &str, project: &str, conversation: &str, tool: &str, args: &Value, now: i64,
) -> Result<bool, String> {
    let input = (tool == "project_build").then(|| args["sourcesTransferId"].as_str()).flatten();
    if input.is_none() && !tool.starts_with("transfer_") {
        return Ok(false);
    }
    if tool == "transfer_begin" {
        return if args["projectId"] == project && args["component"].is_null()
            && args["agentBuildConversation"] == conversation {
            Ok(true)
        } else {
            Err("An agent build upload must name its leased project.".into())
        };
    }
    let id = input.or_else(|| args["transferId"].as_str()).ok_or("Missing transfer ID.")?;
    let body: Option<String> = db.query_row(
        "SELECT body FROM transfers WHERE principal=?1 AND id=?2 AND expires>?3",
        params![format!("owner:{owner}"),id,now], |row| row.get(0),
    ).optional().map_err(|e| e.to_string())?;
    if input.is_some() && body.is_none() {
        // An idempotent retry may name the original upload after it expired.
        // A new admission still requires a complete transfer when it freezes its input.
        return Ok(false);
    }
    let Some(body) = body else {
        return if tool == "transfer_cancel" { Ok(true) } else { Err("Transfer not found or expired.".into()) };
    };
    let receipt: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let staged = receipt["agentBuildConversation"] == conversation;
    if input.is_some() {
        return if staged && receipt["projectId"] == project {
            Ok(false)
        } else {
            Err("The build source transfer must belong to this conversation and project.".into())
        };
    }
    let download = receipt["buildDownload"] == true && matches!(tool, "transfer_read" | "transfer_status" | "transfer_cancel");
    if receipt["projectId"] == project && (staged || download) {
        Ok(true)
    } else {
        Err("Transfer does not belong to this agent build.".into())
    }
}

fn agent_tool_writes(tool: &str, args: &Value) -> bool {
    if tool == "database_execute" {
        let operation = args["operation"].as_str().unwrap_or("");
        if matches!(operation, "inspect" | "browse" | "list-backups") {
            return false;
        }
        if operation == "sql" {
            return !agent_sql_is_read_only(args["input"]["sql"].as_str().unwrap_or(""));
        }
        return true;
    }
    let documented_read = crate::guide::READ_BACK
        .iter()
        .any(|(_, read)| *read == tool)
        && crate::mcp::owner_tool(tool).is_some_and(|(_, definition)| {
            definition["annotations"]["readOnlyHint"] == true
                && definition["inputSchema"]["required"]
                    .as_array()
                    .is_some_and(|required| required.iter().any(|field| field == "projectId"))
        });
    !documented_read
        && !matches!(
            tool,
            "session_inspect"
                | "platform_guide"
                | "project_inspect"
                | "project_build_review"
                | "project_sources_read"
                | "usage_summary"
                | "notices_read"
                | "app_users_list"
                | "domain_read"
                | "path_read"
                | "modules_read"
                | "app_invitations_list"
                | "hostname_read"
        )
}

fn agent_sql_is_read_only(sql: &str) -> bool {
    let statement = sql.trim().strip_suffix(';').unwrap_or(sql.trim()).trim();
    let lower = statement.to_ascii_lowercase();
    let select = lower
        .strip_prefix("select")
        .and_then(|rest| rest.chars().next())
        .is_some_and(char::is_whitespace);
    select && !statement.contains(';')
}

fn agent_sql_is_bounded_read(sql: &str) -> bool {
    if !agent_sql_is_read_only(sql) {
        return false;
    }
    let statement = sql.trim().strip_suffix(';').unwrap_or(sql.trim()).trim();
    let tokens = sql_tokens(statement);
    let top: Vec<&SqlTok> = tokens.iter().filter(|token| token.depth == 0).collect();
    let Some(index) = limit_index(&top) else {
        return false;
    };
    let is_integer = |token: &SqlTok| {
        token.kind == SqlTokKind::Symbol && token.text.bytes().all(|byte| byte.is_ascii_digit())
    };
    let limit = match &top[index + 1..] {
        [limit] => limit,
        [limit, offset, rows] if offset.is_word("OFFSET") && is_integer(rows) => limit,
        _ => return false,
    };
    is_integer(limit)
        && limit
            .text
            .parse::<u32>()
            .is_ok_and(|rows| (1..=1000).contains(&rows))
}

#[cfg(test)]
mod agent_sql_classification_tests {
    use super::agent_sql_is_read_only;

    #[test]
    fn documented_read_backs_use_the_project_bound_catalogue_entries() {
        let project = super::json!({"projectId":"fixture"});
        for tool in ["api_keys_list", "maintenance_read", "contact_email_read"] {
            assert!(!super::agent_tool_writes(tool, &project), "{tool}");
        }
        let transfer = super::json!({"transferId":"fixture"});
        for tool in ["transfer_read", "transfer_status"] {
            assert!(super::agent_tool_writes(tool, &transfer), "{tool}");
        }
        assert!(super::agent_tool_writes(
            "mail_status",
            &super::json!({"refresh":true})
        ));
    }

    #[test]
    fn accepts_a_single_select_with_a_trailing_semicolon() {
        assert!(agent_sql_is_read_only(" SELECT id FROM notes LIMIT 10;  "));
    }

    #[test]
    fn refuses_multiple_statements_and_non_select_sql() {
        assert!(!agent_sql_is_read_only(
            "SELECT id FROM notes LIMIT 10; DELETE FROM notes"
        ));
        assert!(!agent_sql_is_read_only(
            "WITH rows AS (SELECT 1) SELECT * FROM rows LIMIT 1"
        ));
        assert!(!agent_sql_is_read_only("DELETE FROM notes"));
    }

    #[test]
    fn effect_read_back_requires_a_numeric_bounded_limit() {
        assert!(super::agent_sql_is_bounded_read(
            "SELECT id FROM notes LIMIT 50;"
        ));
        assert!(super::agent_sql_is_bounded_read(
            "SELECT id FROM notes LIMIT 10 OFFSET 40"
        ));
        assert!(!super::agent_sql_is_bounded_read("SELECT id FROM notes"));
        assert!(!super::agent_sql_is_bounded_read(
            "SELECT id FROM notes LIMIT 1001"
        ));
        assert!(!super::agent_sql_is_bounded_read(
            "SELECT id FROM notes -- LIMIT 10"
        ));
        assert!(!super::agent_sql_is_bounded_read(
            "SELECT id FROM notes /* LIMIT 10 */"
        ));
        assert!(!super::agent_sql_is_bounded_read(
            "SELECT id FROM notes WHERE title = 'a LIMIT 10 string'"
        ));
        assert!(!super::agent_sql_is_bounded_read(
            "SELECT id FROM (SELECT id FROM notes LIMIT 10)"
        ));
        assert!(!super::agent_sql_is_bounded_read(
            "SELECT id FROM notes LIMIT 1+1000"
        ));
        assert!(!super::agent_sql_is_bounded_read(
            "SELECT id FROM notes LIMIT 1, 1001"
        ));
    }
}
