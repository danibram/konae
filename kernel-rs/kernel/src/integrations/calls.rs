use crate::refusal::{Refusal, refuse};
use crate::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
#[cfg(any(test, feature = "testing"))]
use std::sync::OnceLock;
use std::time::Duration;

mod outbox;

#[cfg(test)]
pub(crate) use outbox::install_outbox;

use crate::execution::ExecutionMode;
#[cfg(test)]
use outbox::claim;
use outbox::{app_connection, claim_live_work, claim_recovery, finish, read_outbox, release, store_response};
pub(crate) use outbox::{prepare_transfer, resume_import, retire_recovered_outcomes};

pub const CALLS_DATABASE: &str = "calls.sqlite";
const MAX_URL_CHARS: usize = 2048;
const MAX_BODY_KEYS: usize = 32;
const MAX_POINTER_CHARS: usize = 200;
pub const TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_ANSWER_BYTES: usize = 64 * 1024;
const DEFAULT_PER_MINUTE: i64 = 20;
const MAX_ATTEMPTS: i64 = 5;
const FIRST_BACKOFF_MS: i64 = 30_000;
const PAUSE_WAIT_MS: i64 = 60_000;
const LEASE_MS: i64 = 60_000;
const BATCH: i64 = 20;
const KEEP_PER_DEPLOYMENT: i64 = 1000;
const MAX_PENDING_PER_APP: i64 = 1000;
const OUTBOX_PAGE: i64 = 50;
const EXCERPT_CHARS: usize = 1024;
const ANSWER_ROOTS: [&str; 5] = ["ok", "status", "error", "body", "input"];
const DEFAULT_SIGNATURE_HEADER: &str = "X-Konae-Signature";
pub const RATE_LIMITED: &str = "This app reached its limit of calls in the last minute. Try again in a minute.";

#[derive(Clone, Copy)]
struct ThenAttempt<'a> {
    call_id: &'a str,
    release: &'a str,
    number: i64,
    leased_until: i64,
}

#[derive(Debug, PartialEq, Eq)]
enum ThenOutcome {
    Done,
    Refused(String),
    Failed(String),
}

impl ThenOutcome {
    fn record(&self) -> (&'static str, Option<&str>) {
        match self {
            Self::Done => ("done", None),
            Self::Refused(message) => ("refused", Some(message)),
            Self::Failed(message) => ("failed", Some(message)),
        }
    }
}

impl ThenAttempt<'_> {
    fn complete(self, connection: &rusqlite::Connection, app: &str, action: &str, outcome: &ThenOutcome) -> Result<()> {
        let (state, message) = outcome.record();
        let changed = connection.execute(
            "UPDATE __konae_calls SET then_action=?1, then_state=?2, then_message=?3, leased_until=NULL, updated_at=?4
             WHERE id=?5 AND deployment=?6 AND release=?7 AND attempts=?8 AND then_state='processing'
               AND leased_until=?9 AND leased_until>=?4",
            rusqlite::params![
                action,
                state,
                message,
                now(),
                self.call_id,
                app,
                self.release,
                self.number,
                self.leased_until
            ],
        )?;
        anyhow::ensure!(changed == 1, "The call attempt no longer owns its continuation.");
        Ok(())
    }
}

#[derive(Debug)]
struct GuardRefused(String);

impl std::fmt::Display for GuardRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for GuardRefused {}

fn continuation_error(error: &anyhow::Error) -> ThenOutcome {
    if let Some(refused) = error.downcast_ref::<GuardRefused>() {
        ThenOutcome::Refused(refused.to_string())
    } else {
        ThenOutcome::Failed(error.to_string())
    }
}

#[cfg(test)]
fn check_pending_continuations(database: &std::path::Path) -> Result<()> {
    let connection = rusqlite::Connection::open(database)?;
    check_pending_continuations_on_connection(&connection)
}

pub(crate) fn check_pending_continuations_on_connection(connection: &rusqlite::Connection) -> Result<()> {
    let exists: bool = crate::exact_table_exists(connection, "__konae_calls")?;
    if !exists {
        return Ok(());
    }
    let mut query = connection.prepare(
        "SELECT id, continuation FROM __konae_calls WHERE continuation IS NOT NULL AND (state='pending' OR then_state IN ('pending','processing')) ORDER BY created_at, id",
    )?;
    let rows = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, raw) = row?;
        let continuation: Value = serde_json::from_str(&raw)?;
        let definition: ActionDefinition = serde_json::from_value(continuation["definition"].clone())?;
        let compatible =
            connection.prepare(&definition.statement).map(|_| ()).map_err(anyhow::Error::from).and_then(|()| {
                crate::notify::check_columns(connection, continuation["action"].as_str().unwrap_or(""), &definition)
                    .map_err(anyhow::Error::from)
            });
        if let Err(error) = compatible {
            return Err(anyhow::Error::new(refuse(
                "schema.pending-work",
                format!("The schema change would break pending Calls continuation {id}. Keep its required tables and columns, or finish that job before publishing."),
            )).context(error));
        }
    }
    Ok(())
}

#[derive(Clone, Default, Deserialize)]
pub struct CallKeys {
    #[serde(default)]
    url: Option<Value>,
    #[serde(default)]
    method: Option<Value>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    headers: Option<Value>,
    #[serde(default)]
    auth: Option<Value>,
    #[serde(default)]
    then: Option<Value>,
}

impl CallKeys {
    pub fn present(&self) -> Vec<&'static str> {
        [
            ("url", &self.url),
            ("method", &self.method),
            ("body", &self.body),
            ("headers", &self.headers),
            ("auth", &self.auth),
            ("then", &self.then),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.is_some().then_some(key))
        .collect()
    }

    pub(crate) fn any(&self) -> bool {
        self.url.is_some()
            || self.method.is_some()
            || self.body.is_some()
            || self.headers.is_some()
            || self.auth.is_some()
            || self.then.is_some()
    }
}

#[derive(Clone, Debug)]
pub struct Call {
    pub url: url::Url,
    pub method: String,
    pub body: Vec<(String, BodyValue)>,
    pub headers: Vec<(String, BodyValue)>,
    pub auth: Option<Auth>,
    pub then: Option<Then>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BodyValue {
    Input(String),
    Constant(Value),
}

const MAX_CONSTANT_CHARS: usize = 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Auth {
    Sign { secret: String, header: String },
    Key { secret: String },
}

impl Auth {
    pub fn secret(&self) -> &str {
        match self {
            Auth::Sign { secret, .. } | Auth::Key { secret } => secret,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Then {
    pub action: String,
    pub inputs: Vec<(String, String)>,
}

pub fn check_kind(name: &str, action: &ActionDefinition) -> Result<Option<Call>, Refusal> {
    if action.kind != "call" {
        if action.call.any() {
            let kind = match action.kind.as_str() {
                "query" => "query",
                "mutation" => "mutation",
                _ => "signal action",
            };
            return Err(refuse(
                "call.keys-on-other-kind",
                format!(
                    r#"Action {name} is a {kind}, so it cannot declare url, method, body, headers, auth or then. Those keys belong to an action of "kind": "call"."#
                ),
            ));
        }
        return Ok(None);
    }
    declaration(name, action).map(Some)
}

pub fn declaration(name: &str, action: &ActionDefinition) -> Result<Call, Refusal> {
    if !action.statement.trim().is_empty() || action.signal.is_some() || action.guard.is_some() || action.http.is_some()
    {
        return Err(refuse(
            "call.keys-refused",
            format!(
                "Action {name} is a call, so it runs no SQL and cannot declare a statement, a signal, a guard or an http route."
            ),
        ));
    }
    if action.bindings.iter().any(|binding| binding.source != "input") {
        return Err(refuse(
            "call.bindings-input-only",
            format!("Action {name} is a call, so its bindings may only be inputs."),
        ));
    }
    let method = match action.call.method.as_ref().and_then(Value::as_str) {
        Some("GET") => "GET",
        Some("POST") => "POST",
        _ => {
            return Err(refuse(
                "call.method-invalid",
                format!(r#"Action {name} must call with "method": "GET" or "POST"."#),
            ));
        }
    };
    let url = static_url(name, action.call.url.as_ref())?;
    let inputs: Vec<&str> = action.bindings.iter().filter_map(|binding| binding.key.as_deref()).collect();
    let body = body_map(name, method, action.call.body.as_ref(), &inputs)?;
    let headers = headers_map(name, action.call.headers.as_ref(), &inputs)?;
    let auth = auth(name, action.call.auth.as_ref())?;
    let then = then(name, action.call.then.as_ref(), &inputs)?;
    Ok(Call { url, method: method.to_owned(), body, headers, auth, then })
}

fn static_url(name: &str, value: Option<&Value>) -> Result<url::Url, Refusal> {
    let invalid = || {
        refuse(
            "call.url-invalid",
            format!(
                "Action {name} has an invalid url. Use an absolute https:// URL without credentials or a fragment, up to 2048 characters."
            ),
        )
    };
    let text = value.and_then(Value::as_str).ok_or_else(invalid)?;
    if text.chars().count() > MAX_URL_CHARS
        || text.contains('#')
        || text.chars().any(|c| (c as u32) <= 0x20 || c as u32 == 0x7f)
    {
        return Err(invalid());
    }
    let url = url::Url::parse(text).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return Err(invalid());
    }
    let host = url.host_str().ok_or_else(invalid)?.to_ascii_lowercase();
    if matches!(url.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_))) {
        return Err(refuse("call.host-ip", format!("Action {name} calls the IP address {host}. Name a host instead.")));
    }
    let bare = host.trim_end_matches('.');
    if matches!(bare, "localhost" | "metadata" | "instance-data") || bare.ends_with(".internal") {
        return Err(refuse(
            "call.host-local",
            format!("Action {name} calls {host}, which names this machine or a cloud metadata service."),
        ));
    }
    let first = url.path().split('/').nth(1).unwrap_or("");
    if crate::routing::is_reserved_action_segment(first) {
        return Err(refuse(
            "call.path-reserved",
            format!(
                "Action {name} calls a path under /_konae, /oauth, /.well-known or /mcp, which belong to the Kernel."
            ),
        ));
    }
    Ok(url)
}

fn valid_body_key(key: &str) -> bool {
    (1..=64).contains(&key.len()) && key.split('.').all(valid_body_segment)
}

const MAX_BODY_INDEX: usize = 31;

fn valid_body_segment(segment: &str) -> bool {
    if segment.is_empty() {
        return false;
    }
    if segment.bytes().all(|byte| byte.is_ascii_digit()) {
        if segment != "0" && segment.starts_with('0') {
            return false;
        }
        return segment.parse::<usize>().ok().is_some_and(|index| index <= MAX_BODY_INDEX);
    }
    let bytes = segment.as_bytes();
    (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(byte))
}

fn mapped_value(value: &Value, allow_null: bool) -> Option<BodyValue> {
    if let Some(input) = value.as_str() {
        return Some(BodyValue::Input(input.to_owned()));
    }
    let record = value.as_object().filter(|record| record.len() == 1)?;
    let constant = record.get("value")?;
    let valid = match constant {
        Value::String(text) => text.chars().count() <= MAX_CONSTANT_CHARS,
        Value::Number(_) | Value::Bool(_) => true,
        Value::Null => allow_null,
        _ => false,
    };
    valid.then(|| BodyValue::Constant(constant.clone()))
}

fn unbound_input<'a>(sent: &'a BodyValue, inputs: &[&str]) -> Option<&'a str> {
    match sent {
        BodyValue::Input(input) if !inputs.contains(&input.as_str()) => Some(input),
        _ => None,
    }
}

fn body_map(
    name: &str,
    method: &str,
    value: Option<&Value>,
    inputs: &[&str],
) -> Result<Vec<(String, BodyValue)>, Refusal> {
    let Some(value) = value else { return Ok(Vec::new()) };
    let invalid = || {
        refuse(
            "call.body-invalid",
            format!(
                r#"Action {name} has an invalid body. Map each body key to one of the call's input keys or to a constant written as an object with "value", at most 32."#
            ),
        )
    };
    let record = value.as_object().ok_or_else(invalid)?;
    if record.len() > MAX_BODY_KEYS {
        return Err(invalid());
    }
    let mut body: Vec<_> = record
        .iter()
        .map(|(key, value)| {
            let sent = mapped_value(value, true).filter(|_| valid_body_key(key)).ok_or_else(invalid)?;
            Ok((key.to_owned(), sent))
        })
        .collect::<Result<_, Refusal>>()?;
    body.sort_by(|(left, _), (right, _)| left.cmp(right));
    for (index, (key, _)) in body.iter().enumerate() {
        if method == "GET" && key.contains('.') {
            return Err(refuse(
                "call.body-path-on-get",
                format!("Action {name} sends body key {key} with a path. Nested body keys belong on POST."),
            ));
        }
        for (other, _) in &body[index + 1..] {
            if other.starts_with(&format!("{key}.")) {
                return Err(refuse(
                    "call.body-overlap",
                    format!("Action {name} has body keys {key} and {other}, which overlap. Use one path or the other."),
                ));
            }
        }
    }
    for (key, sent) in &body {
        if let Some(input) = unbound_input(sent, inputs) {
            return Err(refuse(
                "call.body-unbound",
                format!("Action {name} sends body key {key} from {input}, which is not one of its input bindings."),
            ));
        }
    }
    Ok(body)
}

const ALLOWED_CALL_HEADER: &str = "Idempotency-Key";
const MAX_HEADERS: usize = 8;

fn headers_map(name: &str, value: Option<&Value>, inputs: &[&str]) -> Result<Vec<(String, BodyValue)>, Refusal> {
    let Some(value) = value else { return Ok(Vec::new()) };
    let invalid = || {
        refuse(
            "call.headers-invalid",
            format!(
                r#"Action {name} has an invalid headers. Map Idempotency-Key to an input or a constant, at most 8."#
            ),
        )
    };
    let record = value.as_object().ok_or_else(invalid)?;
    if record.is_empty() || record.len() > MAX_HEADERS {
        return Err(invalid());
    }
    let mut keys: Vec<&String> = record.keys().collect();
    keys.sort();
    let mut headers = Vec::new();
    for key in keys {
        if key.as_str() != ALLOWED_CALL_HEADER {
            return Err(refuse(
                "call.header-refused",
                format!("Action {name} sets header {key}, which is not allowed. Only Idempotency-Key is allowed."),
            ));
        }
        let sent = mapped_value(&record[key], false).ok_or_else(invalid)?;
        if let Some(input) = unbound_input(&sent, inputs) {
            return Err(refuse(
                "call.header-unbound",
                format!("Action {name} sends header {key} from {input}, which is not one of its input bindings."),
            ));
        }
        headers.push((key.clone(), sent));
    }
    Ok(headers)
}

fn auth(name: &str, value: Option<&Value>) -> Result<Option<Auth>, Refusal> {
    let Some(value) = value else { return Ok(None) };
    let invalid = || {
        refuse(
            "call.auth-invalid",
            format!(
                r#"Action {name} has an invalid auth. Name a secret with "secret" to sign the request, or with "key" to send the API key it holds."#
            ),
        )
    };
    let record = value.as_object().ok_or_else(invalid)?;
    let signs = record.contains_key("secret");
    let keyed = record.contains_key("key");
    let allowed: &[&str] = if signs { &["secret", "header"] } else { &["key"] };
    if signs == keyed || record.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid());
    }
    let secret = record.get(if signs { "secret" } else { "key" }).and_then(Value::as_str).unwrap_or("");
    if !super::valid_secret_name(secret) {
        return Err(refuse(
            "call.secret-invalid",
            format!(
                r#"Action {name} names an invalid auth secret. Use lowercase letters, digits and "_", starting with a letter."#
            ),
        ));
    }
    if !signs {
        return Ok(Some(Auth::Key { secret: secret.to_owned() }));
    }
    let header = match record.get("header") {
        None => DEFAULT_SIGNATURE_HEADER.to_owned(),
        Some(header) => {
            let header = header.as_str().unwrap_or("");
            if !super::valid_signature_header(header) {
                return Err(refuse(
                    "call.signature-header-invalid",
                    format!("Action {name} has an invalid signature header."),
                ));
            }
            header.to_owned()
        }
    };
    Ok(Some(Auth::Sign { secret: secret.to_owned(), header }))
}

fn then(name: &str, value: Option<&Value>, inputs: &[&str]) -> Result<Option<Then>, Refusal> {
    let Some(value) = value else { return Ok(None) };
    let invalid = || {
        refuse(
            "call.then-invalid",
            format!(
                "Action {name} has an invalid then. Name a mutation and map its input keys to JSON pointers into the answer."
            ),
        )
    };
    let record = value.as_object().ok_or_else(invalid)?;
    if record.keys().any(|key| key != "action" && key != "inputs") {
        return Err(invalid());
    }
    let action =
        record.get("action").and_then(Value::as_str).filter(|action| !action.is_empty()).ok_or_else(invalid)?;
    let mapped = match record.get("inputs") {
        None => serde_json::Map::new(),
        Some(Value::Object(mapped)) => mapped.clone(),
        Some(_) => return Err(invalid()),
    };
    if mapped.len() > crate::action_shape::MAX_ACTIONS
        || mapped.iter().any(|(key, pointer)| key.is_empty() || !pointer.is_string())
    {
        return Err(invalid());
    }
    let mut pairs: Vec<(String, String)> =
        mapped.iter().map(|(key, pointer)| (key.clone(), pointer.as_str().unwrap_or_default().to_owned())).collect();
    pairs.sort();
    for (_, pointer) in &pairs {
        let segments: Vec<&str> = pointer.split('/').skip(1).collect();
        let escapes_valid = pointer.split('~').skip(1).all(|rest| rest.starts_with('0') || rest.starts_with('1'));
        if pointer.chars().count() > MAX_POINTER_CHARS
            || !pointer.starts_with('/')
            || !escapes_valid
            || !ANSWER_ROOTS.contains(&segments[0])
        {
            return Err(refuse(
                "call.then-pointer-invalid",
                format!(
                    "Action {name} reads {pointer} for then, which is not a JSON pointer into /ok, /status, /error, /body or /input."
                ),
            ));
        }
        if segments[0] == "input" && segments.len() > 1 {
            let key = segments[1].replace("~1", "/").replace("~0", "~");
            if !inputs.contains(&key.as_str()) {
                return Err(refuse(
                    "call.then-input-unbound",
                    format!("Action {name} reads {pointer} for then, but {key} is not one of its input bindings."),
                ));
            }
        }
    }
    Ok(Some(Then { action: action.to_owned(), inputs: pairs }))
}

pub fn check_program(program: &ActionProgram) -> Result<(), Refusal> {
    let mut names = program.actions.keys().collect::<Vec<_>>();
    names.sort();
    for name in names {
        let Ok(Some(call)) = check_kind(name, &program.actions[name]) else { continue };
        let Some(then) = call.then else { continue };
        let target = &then.action;
        let Some(mutation) = program.actions.get(target) else {
            return Err(refuse(
                "call.then-undeclared",
                format!("Action {name} names {target} as its then, which is not declared."),
            ));
        };
        if mutation.kind != "mutation" {
            return Err(refuse(
                "call.then-not-mutation",
                format!("Action {name} names {target} as its then, which is not a mutation."),
            ));
        }
        if mutation.access == "scheduled" {
            return Err(refuse(
                "call.then-scheduled",
                format!(
                    "Action {name} names {target} as its then, but that action runs only inside a scheduled Function."
                ),
            ));
        }
        if mutation.issue.is_some() {
            return Err(refuse(
                "call.then-issues-document",
                format!(
                    "Action {name} names {target} as its then, which issues a document. A then mutation runs with no caller."
                ),
            ));
        }
        if mutation.http.is_some() {
            return Err(refuse(
                "call.then-routed",
                format!(
                    "Action {name} names {target} as its then, which answers on an HTTP route. A then mutation runs only after its call."
                ),
            ));
        }
        if mutation.bindings.iter().any(|binding| binding.source == "actor") {
            return Err(refuse(
                "call.then-binds-actor",
                format!(
                    "Action {name} names {target} as its then, which binds the actor. A then mutation runs with no caller."
                ),
            ));
        }
        let inputs = mutation.inputs().collect::<Vec<_>>();
        for (key, _) in &then.inputs {
            if !inputs.iter().any(|binding| binding.key.as_deref() == Some(key.as_str())) {
                return Err(refuse(
                    "call.then-fills-unknown",
                    format!("Action {name} fills {key}, which is not an input of {target}."),
                ));
            }
        }
        let mut required: Vec<&str> =
            inputs.iter().filter(|binding| !binding.nullable).filter_map(|binding| binding.key.as_deref()).collect();
        required.sort();
        for key in required {
            if !then.inputs.iter().any(|(filled, _)| filled == key) {
                return Err(refuse(
                    "call.then-unfilled",
                    format!(
                        "Action {name} leaves {key} of {target} unfilled. Fill it from the answer or make the input nullable."
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub fn then_of(program: &ActionProgram, action: &str) -> Option<String> {
    continuations(program)
        .filter_map(|(name, continuation)| (continuation == action).then_some(name))
        .min()
        .map(str::to_owned)
}

pub(crate) fn continuations(program: &ActionProgram) -> impl Iterator<Item = (&str, String)> {
    program.actions.iter().filter_map(|(name, definition)| {
        let call = check_kind(name, definition).ok().flatten()?;
        Some((name.as_str(), call.then?.action))
    })
}

pub fn secrets(program: &ActionProgram) -> Vec<(String, String)> {
    let mut names = program.actions.keys().collect::<Vec<_>>();
    names.sort();
    names
        .into_iter()
        .filter_map(|name| {
            let auth = check_kind(name, &program.actions[name]).ok().flatten()?.auth?;
            Some((name.clone(), auth.secret().to_owned()))
        })
        .collect()
}

const MAX_CONNECTS: usize = 10;

pub fn check_connects(manifest: &Value) -> Result<(), Refusal> {
    let Some(value) = manifest.get("connects").filter(|value| !value.is_null()) else { return Ok(()) };
    let invalid = || {
        refuse(
            "connects.invalid",
            r#"connects must be a list of at most 10 origins, such as ["https://api.example.com"]."#,
        )
    };
    let entries = value.as_array().filter(|entries| entries.len() <= MAX_CONNECTS).ok_or_else(invalid)?;
    let mut seen: Vec<&str> = Vec::new();
    for entry in entries {
        let entry = entry.as_str().ok_or_else(invalid)?;
        let local =
            |url: &url::Url| url.host_str().is_some_and(|host| host == "localhost" || host.ends_with(".localhost"));
        let origin = url::Url::parse(entry)
            .ok()
            .filter(|url| (url.scheme() == "https" || (url.scheme() == "http" && local(url))) && !entry.contains('*'))
            .map(|url| url.origin().ascii_serialization());
        if origin.as_deref() != Some(entry) {
            return Err(refuse(
                "connects.origin-invalid",
                format!(
                    "connects lists {entry}, which is not an origin. Write it as https://host or https://host:port, with no path; http only for a host under localhost."
                ),
            ));
        }
        if seen.contains(&entry) {
            return Err(refuse("connects.origin-twice", format!("connects lists {entry} twice.")));
        }
        seen.push(entry);
    }
    Ok(())
}

pub fn connects(manifest: &Value) -> Vec<String> {
    if check_connects(manifest).is_err() {
        return Vec::new();
    }
    manifest
        .get("connects")
        .and_then(Value::as_array)
        .map(|entries| entries.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

fn host_of(url: &url::Url) -> String {
    url.host_str().unwrap_or("").trim_end_matches('.').to_ascii_lowercase()
}

fn editor_host(rules: &crate::domain::Rules, host: &str) -> bool {
    rules.installation_hosts.iter().any(|editor| editor == host)
}

fn installation_host(rules: &crate::domain::Rules, host: &str) -> bool {
    !rules.suffix.is_empty() && (host == rules.suffix || host.ends_with(&format!(".{}", rules.suffix)))
}

pub fn check_release(rules: &crate::domain::Rules, secrets: &Connection, program: &ActionProgram) -> Result<()> {
    crate::http::require_secrets(secrets, program)?;
    check_calls(rules, secrets, program)
}

fn check_calls(rules: &crate::domain::Rules, db: &Connection, program: &ActionProgram) -> Result<()> {
    let mut names = program.actions.keys().collect::<Vec<_>>();
    names.sort();
    for name in names {
        let Ok(Some(call)) = check_kind(name, &program.actions[name]) else { continue };
        let host = host_of(&call.url);
        anyhow::ensure!(
            !editor_host(rules, &host),
            refuse(
                "call.host-editor",
                format!(
                    "Action {name} calls {host}, the editor's host. A call reaches an app or an outside service, never the editor."
                )
            )
        );
        anyhow::ensure!(
            call.url.scheme() == "https" || installation_host(rules, &host),
            refuse(
                "call.http-off-installation",
                format!("Action {name} calls http://{host}, which is not an app of this installation. Use https.")
            )
        );
        if let Some(auth) = &call.auth {
            let secret = auth.secret();
            anyhow::ensure!(
                crate::http::project_secret(db, secret)?.is_some(),
                refuse(
                    "call.secret-unset",
                    format!(
                        "Action {name} calls with the secret {secret}, which is not set for this project. Set it with secret_set before publishing."
                    )
                )
            );
        }
    }
    Ok(())
}

pub fn public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => public_v6(v6),
    }
}

fn public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !(address.is_unspecified()
        || address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        || address.is_broadcast()
        || address.is_multicast()
        || address.is_documentation()
        || a == 0
        || a >= 240
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19)))
}

fn public_v6(address: Ipv6Addr) -> bool {
    if let Some(v4) = address.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let segments = address.segments();
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return public_v4(Ipv4Addr::new(
            (segments[6] >> 8) as u8,
            segments[6] as u8,
            (segments[7] >> 8) as u8,
            segments[7] as u8,
        ));
    }
    !(address.is_unspecified()
        || address.is_loopback()
        || address.is_multicast()
        || (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80
        || (segments[0] == 0x2001 && segments[1] == 0x0db8)
        || segments[..6] == [0, 0, 0, 0, 0, 0])
}

enum Target {
    App(Box<Deployment>),
    Outside(SocketAddr),
}

#[cfg(test)]
static TEST_IN_PROCESS_TRACEPARENTS: OnceLock<std::sync::Mutex<Vec<String>>> = OnceLock::new();

async fn target(state: &AppState, url: &url::Url) -> Result<Target, (&'static str, bool)> {
    let host = host_of(url);
    let rules = crate::domain::Rules::of(state);
    if editor_host(&rules, &host) {
        return Err(("editor-host", false));
    }
    if let Some(deployment) = state.deployments.read().await.get(&host).cloned() {
        return Ok(Target::App(Box::new(deployment)));
    }
    if let Some(id) = crate::hostname::held_by(state, &host)
        && let Some(deployment) = crate::deployment_by_id(state, &id).await
    {
        return Ok(Target::App(Box::new(deployment)));
    }
    if installation_host(&rules, &host) {
        return Err(("app-not-found", false));
    }
    if url.scheme() != "https" {
        return Err(("http-outside", false));
    }
    if !matches!(url.host(), Some(url::Host::Domain(_))) {
        return Err(("address-refused", false));
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let addresses: Vec<SocketAddr> =
        match tokio::time::timeout(TIMEOUT, tokio::net::lookup_host((host.as_str(), port))).await {
            Ok(Ok(addresses)) => addresses.collect(),
            _ => return Err(("dns-failed", true)),
        };
    if addresses.is_empty() {
        return Err(("dns-failed", true));
    }
    if addresses.iter().any(|address| !public_address(address.ip())) {
        return Err(("address-refused", false));
    }
    Ok(Target::Outside(addresses[0]))
}

fn legacy_connection(data_root: &Path) -> Result<Connection> {
    let db = Connection::open(data_root.join(CALLS_DATABASE))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(&format!(include_str!("calls.sql"), table = "calls", release_columns = ""))?;
    db.execute_batch(include_str!("calls-dispatcher.sql"))?;
    crate::ensure_table_columns(
        &db,
        "calls",
        &[
            ("execution_mode", "TEXT NOT NULL DEFAULT 'live'"),
            ("request_body", "TEXT"),
            ("request_headers", "TEXT"),
            ("response_body", "BLOB"),
            ("traceparent", "TEXT"),
        ],
    )?;
    Ok(db)
}

fn call_from_declaration(name: &str, declaration: &Value) -> Option<Call> {
    let definition = serde_json::from_value::<ActionDefinition>(declaration.clone()).ok()?;
    check_kind(name, &definition).ok().flatten()
}

fn frozen_continuation(source: &Value, call: &Call) -> Option<Value> {
    let then = call.then.as_ref()?;
    let definition = source["actions"].get(&then.action)?;
    Some(json!({"action": then.action, "inputs": then.inputs, "definition": definition}))
}

fn migrate_legacy_calls(data_root: &Path, deployments: &[Deployment]) -> Result<usize> {
    let legacy_path = data_root.join(CALLS_DATABASE);
    if !legacy_path.exists() {
        return Ok(0);
    }
    let legacy = legacy_connection(data_root)?;
    let mut moved = 0;
    for deployment in deployments {
        let rows = crate::query_rows(&legacy,
            "SELECT id, action, input, state, attempts, next_attempt_at, leased_until, method, url, status, error, answer,
                    then_action, then_state, then_message, execution_mode, request_body, request_headers, response_body, created_at, updated_at, traceparent
             FROM calls WHERE deployment = ?1 ORDER BY created_at, rowid",
            [&deployment.id], |row| Ok((
            row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?, row.get::<_, i64>(5)?, row.get::<_, Option<i64>>(6)?, row.get::<_, Option<String>>(7)?,
            row.get::<_, Option<String>>(8)?, row.get::<_, Option<i64>>(9)?, row.get::<_, Option<String>>(10)?, row.get::<_, Option<String>>(11)?,
            row.get::<_, Option<String>>(12)?, row.get::<_, Option<String>>(13)?, row.get::<_, Option<String>>(14)?, row.get::<_, String>(15)?,
            row.get::<_, Option<String>>(16)?, row.get::<_, Option<String>>(17)?, row.get::<_, Option<Vec<u8>>>(18)?, row.get::<_, i64>(19)?, row.get::<_, i64>(20)?, row.get::<_, Option<String>>(21)?,
        )))?;
        let source: Value = serde_json::from_str(&deployment.actions)?;
        for row in rows {
            let (
                id,
                action,
                input,
                old_state,
                attempts,
                next_at,
                leased,
                method,
                url,
                status,
                error,
                answer,
                old_then_action,
                then_state,
                then_message,
                mode,
                request_body,
                request_headers,
                response_body,
                created_at,
                updated_at,
                traceparent,
            ) = row;
            let raw_declaration = source["actions"].get(&action).cloned().unwrap_or_else(|| json!({}));
            let call = call_from_declaration(&action, &raw_declaration);
            let continuation = call.as_ref().and_then(|call| frozen_continuation(&source, call));
            let valid_call = call.is_some();
            anyhow::ensure!(
                old_state != "pending" || valid_call,
                "Cannot migrate pending legacy Call {id}: its accepted action declaration is unavailable. Keep the source row and drain it with the previous release."
            );
            let db = app_connection(data_root, &deployment.id)?;
            let tx = db.unchecked_transaction()?;
            tx.execute(
                "INSERT OR IGNORE INTO __konae_calls (id,deployment,action,release,declaration,continuation,input,state,attempts,next_attempt_at,leased_until,
                    method,url,status,error,answer,then_action,then_state,then_message,execution_mode,request_body,request_headers,response_body,created_at,updated_at,traceparent)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26)",
                rusqlite::params![id,deployment.id,action,deployment.artifact_version,raw_declaration.to_string(),continuation.map(|value| value.to_string()),input,
                    old_state,attempts,next_at,leased,method,url,status,error,answer,old_then_action,then_state,then_message,mode,
                    request_body,request_headers,response_body,created_at,updated_at,traceparent],
            )?;
            tx.commit()?;
            legacy
                .execute("DELETE FROM calls WHERE id = ?1 AND deployment = ?2", rusqlite::params![id, deployment.id])?;
            moved += 1;
        }
    }
    Ok(moved)
}

pub(crate) fn preflight_legacy_calls(data_root: &Path, deployment: &Deployment) -> Result<()> {
    let path = data_root.join(CALLS_DATABASE);
    if !path.is_file() {
        return Ok(());
    }
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let exists: bool = crate::exact_table_exists(&db, "calls")?;
    if !exists {
        return Ok(());
    }
    check_pending_calls(&db, deployment)
}

pub(crate) fn check_pending_calls(db: &Connection, deployment: &Deployment) -> Result<()> {
    let mut statement = db.prepare_cached(
        "SELECT id, action FROM calls WHERE deployment=?1 AND state='pending' ORDER BY created_at, rowid",
    )?;
    let rows = statement
        .query_map([&deployment.id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let actions: Value = serde_json::from_str(&deployment.actions)?;
    for (id, name) in rows {
        let valid = actions["actions"].get(&name).and_then(|raw| call_from_declaration(&name, raw)).is_some();
        anyhow::ensure!(
            valid,
            "Cannot convert pending legacy Call {id}: its accepted declaration is missing from the current release. Keep the source row and use the previous release to drain this job, then repeat queue migration."
        );
    }
    Ok(())
}

pub(crate) fn migrate_legacy_calls_explicit(data_root: &Path, deployment: &Deployment) -> Result<usize> {
    preflight_legacy_calls(data_root, deployment)?;
    migrate_legacy_calls(data_root, std::slice::from_ref(deployment))
}

#[cfg(test)]
fn connection(data_root: &Path) -> Result<crate::app_recovery::ProtectedConnection> {
    app_connection(data_root, "caller")
}

fn per_minute() -> i64 {
    std::env::var("KONAE_CALLS_PER_MINUTE")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| (1..=10_000).contains(value))
        .unwrap_or(DEFAULT_PER_MINUTE)
}

fn now() -> i64 {
    now_ms() as i64
}

fn mode_key(mode: ExecutionMode) -> &'static str {
    match mode {
        ExecutionMode::Live => "live",
        ExecutionMode::Test => "test",
    }
}

fn sensitive_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["authorization", "cookie", "token", "secret", "password", "signature", "credential", "key"]
        .iter()
        .any(|part| name.contains(part))
}

fn redact_value(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        if sensitive_name(key) { Value::String("[redacted]".into()) } else { redact_value(value) },
                    )
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.iter().map(redact_value).collect()),
        _ => value.clone(),
    }
}

fn redact_body(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .map(|value| redact_value(&value).to_string())
        .unwrap_or_else(|_| "[redacted]".into())
}

fn redact_url(url: &url::Url) -> String {
    let mut url = url.clone();
    if url.query().is_some() {
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(key, value)| {
                (key.to_string(), if sensitive_name(&key) { "[redacted]".to_owned() } else { value.to_string() })
            })
            .collect();
        url.set_query(None);
        url.query_pairs_mut().extend_pairs(pairs);
    }
    url.to_string()
}

#[derive(Clone, Debug)]
pub enum SyntheticOutcome {
    Http { status: u16, body: Vec<u8> },
    Network { error: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntheticSubmission {
    Accepted,
    Unchanged,
}

enum RecordedSyntheticResponse {
    RetryScheduled,
    Completed(Box<CompletedSyntheticCall>),
}

struct CompletedSyntheticCall {
    deployment: String,
    input: Value,
    continuation: Option<Value>,
    revision: String,
    attempt: Attempt,
    number: i64,
    leased_until: i64,
}

pub async fn list_captured_requests(state: &AppState) -> Result<Vec<Value>> {
    anyhow::ensure!(state.execution_mode.is_test(), "Captured calls require test execution mode.");
    let data_root = state.data_root.clone();
    let app_ids = crate::deployments::deployment_ids(state).await;
    tokio::task::spawn_blocking(move || {
        let mut results = Vec::new();
        for app_id in app_ids {
        if !crate::layout::database(&data_root, &app_id).try_exists()? { continue; }
        let db = app_connection(&data_root, &app_id)?;
        let mut query = db.prepare(
            "SELECT id, deployment, action, input, method, url, request_body, request_headers, attempts, created_at, updated_at
             FROM __konae_calls WHERE execution_mode = 'test' AND state = 'pending' AND error = 'awaiting-response'
             ORDER BY created_at, rowid",
        )?;
        let rows = query.query_map([], |row| {
            let input: String = row.get(3)?;
            Ok(json!({
                "callId": row.get::<_, String>(0)?, "deployment": row.get::<_, String>(1)?,
                "action": row.get::<_, String>(2)?, "input": redact_value(&serde_json::from_str(&input).unwrap_or(json!({}))),
                "method": row.get::<_, Option<String>>(4)?, "url": row.get::<_, Option<String>>(5)?,
                "body": row.get::<_, Option<String>>(6)?.and_then(|text| serde_json::from_str::<Value>(&text).ok()), "headers": row.get::<_, Option<String>>(7)?.and_then(|text| serde_json::from_str::<Value>(&text).ok()),
                "attempts": row.get::<_, i64>(8)?, "responseNumber": row.get::<_, i64>(8)? + 1, "createdAt": row.get::<_, i64>(9)?, "awaitingAt": row.get::<_, i64>(10)?,
            })) })?.collect::<rusqlite::Result<Vec<_>>>()?;
        results.extend(rows);
        }
        Ok(results)
    }).await?
}

pub async fn list_captured_requests_for_app(state: &AppState, app_id: &str) -> Result<Vec<Value>> {
    Ok(list_captured_requests(state).await?.into_iter().filter(|request| request["deployment"] == app_id).collect())
}

pub async fn list_test_calls_for_app(state: &AppState, app_id: &str) -> Result<Vec<Value>> {
    anyhow::ensure!(state.execution_mode.is_test(), "Test call readback requires test execution mode.");
    let root = state.data_root.clone();
    let app_id = app_id.to_owned();
    tokio::task::spawn_blocking(move || -> Result<Vec<Value>> {
        if !crate::layout::database(&root, &app_id).try_exists()? { return Ok(Vec::new()); }
        let db = app_connection(&root, &app_id)?;
        let mut query = db.prepare(
            "SELECT id, action, state, attempts, next_attempt_at, error, method, url, request_body, request_headers,
                    created_at, updated_at, then_action, then_state, then_message, input
             FROM __konae_calls WHERE deployment = ?1 AND execution_mode = 'test'
               AND (state = 'pending' OR then_state IN ('processing', 'interrupted'))
             ORDER BY created_at, rowid",
        )?;
        let rows = query.query_map([&app_id], |row| {
            let input: String = row.get(15)?;
            let error: Option<String> = row.get(5)?;
            let awaiting_at = (error.as_deref() == Some("awaiting-response")).then(|| row.get::<_, i64>(11)).transpose()?;
            let call_state: String = row.get(2)?;
            let next_attempt_at = if call_state == "pending" { Some(row.get::<_, i64>(4)?) } else { None };
            Ok(json!({
                "callId": row.get::<_, String>(0)?, "action": row.get::<_, String>(1)?,
                "deployment": app_id, "input": redact_value(&serde_json::from_str(&input).unwrap_or(json!({}))),
                "awaitingAt": awaiting_at,
                "state": call_state, "attempts": row.get::<_, i64>(3)?,
                "responseNumber": row.get::<_, i64>(3)? + 1,
                "nextAttemptAt": next_attempt_at,
                "error": row.get::<_, Option<String>>(5)?, "method": row.get::<_, Option<String>>(6)?,
                "url": row.get::<_, Option<String>>(7)?,
                "body": row.get::<_, Option<String>>(8)?.and_then(|body| serde_json::from_str::<Value>(&body).ok()),
                "headers": row.get::<_, Option<String>>(9)?.and_then(|headers| serde_json::from_str::<Value>(&headers).ok()),
                "createdAt": row.get::<_, i64>(10)?, "updatedAt": row.get::<_, i64>(11)?,
                "then": row.get::<_, Option<String>>(12)?.map(|action| json!({
                    "action": action, "state": row.get::<_, Option<String>>(13).ok().flatten(),
                    "message": row.get::<_, Option<String>>(14).ok().flatten(),
                })),
            })) })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }).await?
}

pub async fn retire_after_local_reset(state: &AppState, app_id: &str) -> Result<usize> {
    anyhow::ensure!(state.execution_mode.is_test(), "Call retirement requires test execution mode.");
    let data_root = state.data_root.clone();
    let app_id = app_id.to_owned();
    tokio::task::spawn_blocking(move || -> Result<usize> {
        if !crate::layout::database(&data_root, &app_id).try_exists()? { return Ok(0); }
        let mut db = app_connection(&data_root, &app_id)?;
        let tx = db.transaction()?;
        let changed = tx.execute(
            "UPDATE __konae_calls SET state = 'failed', error = 'local-reset', leased_until = NULL, response_body = NULL,
               then_state = CASE WHEN then_action IS NOT NULL AND then_state = 'processing' THEN 'skipped' ELSE then_state END,
               then_message = CASE WHEN then_action IS NOT NULL AND then_state = 'processing' THEN 'Local data was reset.' ELSE then_message END,
               updated_at = ?1
             WHERE deployment = ?2 AND (state = 'pending' OR then_state IN ('processing', 'interrupted'))",
            rusqlite::params![now(), app_id],
        )?;
        tx.commit()?;
        Ok(changed)
    }).await?
}

pub async fn submit_synthetic_response(
    state: &AppState,
    app_id: &str,
    id: &str,
    response_number: i64,
    outcome: SyntheticOutcome,
) -> Result<SyntheticSubmission> {
    anyhow::ensure!(state.execution_mode.is_test(), "Synthetic responses require test execution mode.");
    let (status, error, body, retryable) = match outcome {
        SyntheticOutcome::Http { status, body } => {
            anyhow::ensure!((100..=599).contains(&status), "HTTP status must be between 100 and 599.");
            anyhow::ensure!(body.len() <= MAX_ANSWER_BYTES, "Synthetic response exceeds 64 KiB.");
            (Some(status), None, body, false)
        }
        SyntheticOutcome::Network { error } => {
            let kind = stored_error(&error)
                .filter(|kind| {
                    matches!(
                        *kind,
                        "network"
                            | "timeout"
                            | "dns-failed"
                            | "address-refused"
                            | "editor-host"
                            | "app-not-found"
                            | "secret-unset"
                            | "secret-unavailable"
                            | "answer-too-large"
                    )
                })
                .context("Unsupported network outcome.")?;
            let retryable = matches!(kind, "network" | "timeout" | "dns-failed" | "secret-unavailable");
            (None, Some(kind), Vec::new(), retryable)
        }
    };
    let data_root = state.data_root.clone();
    let app_id = app_id.to_owned();
    let id = id.to_owned();
    let id_for_query = id.clone();
    let response = tokio::task::spawn_blocking(move || -> Result<Option<RecordedSyntheticResponse>> {
        let db = app_connection(&data_root, &app_id)?;
        let tx = db.unchecked_transaction()?;
        let row = tx.query_row(
            "SELECT deployment, action, input, attempts, method, url, continuation, release FROM __konae_calls
             WHERE id = ?1 AND deployment = ?2 AND execution_mode = 'test' AND state = 'pending' AND error = 'awaiting-response'",
            rusqlite::params![id_for_query, app_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, i64>(3)?, row.get::<_, Option<String>>(4)?, row.get::<_, Option<String>>(5)?, row.get::<_, Option<String>>(6)?, row.get::<_, String>(7)?)),
        ).optional()?;
        let Some((deployment, _action, input, attempts, method, url, continuation, revision)) = row else { return Ok(None) };
        if attempts + 1 != response_number { return Ok(None); }
        let attempt = Attempt { method, url, status, error, answer: body };
        let next_attempt = attempts + 1;
        if let Some(backoff) = attempt.retry_delay(next_attempt, retryable) {
            let changed = tx.execute(
                "UPDATE __konae_calls SET attempts = ?1, next_attempt_at = ?2, error = ?3, status = ?4, answer = ?5, response_body = ?6, updated_at = ?7
                 WHERE id = ?8 AND deployment = ?9 AND state = 'pending' AND execution_mode = 'test' AND error = 'awaiting-response'",
            rusqlite::params![next_attempt, now() + backoff, attempt.error, attempt.status, attempt.excerpt(), attempt.answer, now(), id_for_query, app_id],
            )?;
            if changed != 1 { return Ok(None); }
            tx.commit()?;
            return Ok(Some(RecordedSyntheticResponse::RetryScheduled));
        }
        let final_state = if attempt.ok() { "delivered" } else { "failed" };
        let at = now();
        let leased_until = at + LEASE_MS;
        let changed = tx.execute(
            "UPDATE __konae_calls SET state = ?1, attempts = ?2, leased_until = CASE WHEN then_action IS NULL THEN NULL ELSE ?7 END,
               status = ?3, error = ?4, answer = ?5, response_body = ?6,
               then_state = CASE WHEN then_action IS NULL THEN NULL ELSE 'processing' END, updated_at = ?8
             WHERE id = ?9 AND deployment = ?10 AND state = 'pending' AND execution_mode = 'test' AND error = 'awaiting-response'",
            rusqlite::params![final_state, next_attempt, attempt.status, attempt.error, attempt.excerpt(), attempt.answer, leased_until, at, id_for_query, app_id],
        )?;
        if changed != 1 { return Ok(None); }
        tx.commit()?;
        Ok(Some(RecordedSyntheticResponse::Completed(Box::new(CompletedSyntheticCall {
            deployment,
            input: serde_json::from_str(&input).unwrap_or(json!({})),
            continuation: continuation.and_then(|value| serde_json::from_str(&value).ok()),
            revision,
            attempt,
            number: next_attempt,
            leased_until,
        })))) }).await??;
    let Some(response) = response else { return Ok(SyntheticSubmission::Unchanged) };
    let RecordedSyntheticResponse::Completed(call) = response else {
        return Ok(SyntheticSubmission::Accepted);
    };
    let CompletedSyntheticCall {
        deployment: deployment_id,
        input,
        continuation,
        revision,
        attempt,
        number,
        leased_until,
    } = *call;
    let deployment = crate::deployment_by_id(state, &deployment_id).await;
    if let Some(mut deployment) = deployment {
        deployment.artifact_version = revision.clone();
        if let Some(continuation) = continuation {
            let action = continuation["action"].as_str().unwrap_or_default().to_owned();
            let definition: ActionDefinition = serde_json::from_value(continuation["definition"].clone())?;
            if let Ok(inputs) = serde_json::from_value::<Vec<(String, String)>>(continuation["inputs"].clone()) {
                let then = Then { action, inputs };
                run_then(
                    state,
                    &deployment,
                    &definition,
                    &then,
                    &input,
                    &attempt,
                    ThenAttempt { call_id: &id, release: &revision, number, leased_until },
                )
                .await?;
            }
        }
    }
    Ok(SyntheticSubmission::Accepted)
}

pub async fn enqueue(state: &AppState, deployment: &Deployment, name: &str, input: &Value) -> Response {
    match enqueue_with_traceparent(state, deployment, name, input, None).await {
        Ok(result) => Json(json!({"result": result})).into_response(),
        Err(failure) => crate::actions::action_failure_response(failure),
    }
}

pub(crate) async fn enqueue_with_traceparent(
    state: &AppState,
    deployment: &Deployment,
    name: &str,
    input: &Value,
    traceparent: Option<&str>,
) -> std::result::Result<Value, crate::actions::ActionFailure> {
    use crate::actions::ActionFailure;

    if let Err(failure) = state.app_recovery.allow_store_change(&deployment.id, "queue an app call") {
        return Err(ActionFailure::Conflict(failure.to_string()));
    }
    if let Err(refused) = crate::modules::require_on(&deployment.modules, "calls") {
        return Err(ActionFailure::Refused(refused));
    }
    let source: Value = match serde_json::from_str(&deployment.actions) {
        Ok(v) => v,
        Err(error_value) => return Err(ActionFailure::Internal(error_value.to_string())),
    };
    let program: ActionProgram = match serde_json::from_value(source.clone()) {
        Ok(v) => v,
        Err(error_value) => return Err(ActionFailure::Internal(error_value.to_string())),
    };
    let Some(definition) = program.actions.get(name) else {
        return Err(ActionFailure::Invalid("Call action is not declared.".into()));
    };
    let Some(call) = check_kind(name, definition).ok().flatten() else {
        return Err(ActionFailure::Invalid("Call action declaration is invalid.".into()));
    };
    let declaration = source["actions"][name].clone();
    let continuation = frozen_continuation(&source, &call);
    let data_root = state.data_root.clone();
    let deployment_id = deployment.id.clone();
    let revision = deployment.artifact_version.clone();
    let action = name.to_owned();
    let input = input.clone();
    let limit = per_minute();
    let execution_mode = mode_key(state.execution_mode);
    let traceparent = if execution_mode == "live" && state.otlp.is_some() {
        traceparent.and_then(|value| {
            let trace_id = crate::functions::trace::traceparent_id(value)?;
            let sampled = state.otlp.as_ref().map_or_else(
                || crate::functions::trace::traceparent_sampled(value).unwrap_or(false),
                |exporter| exporter.should_sample(&trace_id),
            );
            crate::functions::trace::normalize_traceparent(value, sampled)
        })
    } else {
        None
    };
    let wake = crate::installation::app_wakes::reserve(state, crate::execution::WorkResource::Calls, &deployment_id)
        .await
        .map_err(|error| ActionFailure::Internal(error.to_string()))?;
    let queued = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
        let _wake = wake;
        let mut db = app_connection(&data_root, &deployment_id)?;
        let transaction = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let at = now();
        let recent: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM __konae_calls WHERE deployment = ?1 AND created_at > ?2",
            rusqlite::params![deployment_id, at - 60_000],
            |row| row.get(0),
        )?;
        if recent >= limit {
            return Ok(None);
        }
        let pending: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM __konae_calls WHERE deployment=?1 AND state='pending'",
            [&deployment_id], |row| row.get(0),
        )?;
        if pending >= MAX_PENDING_PER_APP { return Ok(None); }
        let id = format!("call_{}", Uuid::new_v4().simple());
        transaction.execute(
            "INSERT INTO __konae_calls (id, deployment, action, release, declaration, continuation, input, state, attempts, next_attempt_at, execution_mode, traceparent, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', 0, ?8, ?9, ?10, ?8, ?8)",
            rusqlite::params![id, deployment_id, action, revision, declaration.to_string(), continuation.map(|value| value.to_string()), input.to_string(), at, execution_mode, traceparent],
        )?;
        transaction.execute(
            "DELETE FROM __konae_calls WHERE deployment = ?1 AND state <> 'pending' AND COALESCE(then_state, '') NOT IN ('pending', 'processing') AND id NOT IN
               (SELECT id FROM __konae_calls WHERE deployment = ?1 ORDER BY created_at DESC, rowid DESC LIMIT ?2)",
            rusqlite::params![deployment_id, KEEP_PER_DEPLOYMENT],
        )?;
        transaction.commit()?;
        Ok(Some(id)) }).await;
    match queued {
        Ok(Ok(Some(id))) => {
            crate::usage::count(&state.data_root, &deployment.id, crate::usage::Operation::Call(name.to_owned()));
            state.dispatcher.wake(crate::execution::WorkResource::Calls, deployment.id.clone());
            Ok(json!({"callId": id, "queued": true}))
        }
        Ok(Ok(None)) => Err(ActionFailure::CallQueueFull(RATE_LIMITED)),
        Ok(Err(error_value)) => Err(ActionFailure::Internal(error_value.to_string())),
        Err(error_value) => Err(ActionFailure::Internal(error_value.to_string())),
    }
}

struct Claimed {
    id: String,
    deployment: String,
    action: String,
    release: String,
    declaration: Value,
    continuation: Option<Value>,
    input: Value,
    attempts: i64,
    leased_until: i64,
    stored_response: Option<StoredResponse>,
    traceparent: Option<String>,
}

#[derive(Clone)]
struct StoredResponse {
    status: Option<u16>,
    error: Option<&'static str>,
    answer: Vec<u8>,
}

fn stored_error(value: &str) -> Option<&'static str> {
    Some(match value {
        "network" => "network",
        "timeout" => "timeout",
        "dns-failed" => "dns-failed",
        "address-refused" => "address-refused",
        "editor-host" => "editor-host",
        "app-not-found" => "app-not-found",
        "secret-unset" => "secret-unset",
        "secret-unavailable" => "secret-unavailable",
        "answer-too-large" => "answer-too-large",
        "invalid-header" => "invalid-header",
        "http-outside" => "http-outside",
        _ => return None,
    })
}

#[derive(Default)]
struct Attempt {
    method: Option<String>,
    url: Option<String>,
    status: Option<u16>,
    error: Option<&'static str>,
    answer: Vec<u8>,
}

impl Attempt {
    fn ok(&self) -> bool {
        self.error.is_none() && self.status.is_some_and(|status| (200..300).contains(&status))
    }

    fn retryable(&self, retry: bool) -> bool {
        match self.status {
            Some(status) if self.error.is_none() => matches!(status, 408 | 425 | 429) || status >= 500,
            _ => retry,
        }
    }

    fn retry_delay(&self, number: i64, retry: bool) -> Option<i64> {
        (!self.ok() && self.retryable(retry) && number < MAX_ATTEMPTS)
            .then(|| FIRST_BACKOFF_MS << (number - 1).clamp(0, 10))
    }

    fn excerpt(&self) -> Option<String> {
        (!self.answer.is_empty()).then(|| String::from_utf8_lossy(&self.answer).chars().take(EXCERPT_CHARS).collect())
    }
}

#[cfg(any(test, feature = "testing"))]
pub async fn run_once(state: &AppState) -> Result<usize> {
    let mut deployments = state.deployments.read().await.values().cloned().collect::<Vec<_>>();
    deployments.sort_by(|left, right| left.id.cmp(&right.id));
    if deployments.is_empty() {
        return Ok(0);
    }
    if state.execution_mode.is_test() {
        for deployment in &deployments {
            let root = state.data_root.clone();
            let app_id = deployment.id.clone();
            if let Some(job) =
                tokio::task::spawn_blocking(move || claim_recovery(&root, &app_id, ExecutionMode::Test)).await??
            {
                process(state, job).await?;
            }
        }
        mark_interrupted_test_continuations(state).await?;
        let data_root = state.data_root.clone();
        return tokio::task::spawn_blocking(move || {
            deployments.iter().try_fold(0usize, |total, deployment| {
                Ok::<_, anyhow::Error>(total + capture_test_requests(&data_root, deployment)?)
            })
        })
        .await?;
    }
    let data_root = state.data_root.clone();
    static LAST_APP: OnceLock<std::sync::Mutex<Option<String>>> = OnceLock::new();
    let cursor = LAST_APP.get_or_init(|| std::sync::Mutex::new(None)).lock().unwrap().clone();
    let start = cursor
        .as_ref()
        .and_then(|last| deployments.iter().position(|deployment| &deployment.id == last))
        .map_or(0, |index| (index + 1) % deployments.len());
    deployments.rotate_left(start);
    let mut claimed = Vec::new();
    let mut last_app = cursor;
    for deployment in deployments {
        if claimed.len() >= BATCH as usize {
            break;
        }
        let app_id = deployment.id.clone();
        let root = data_root.clone();
        let job = tokio::task::spawn_blocking(move || claim_live_work(&root, &app_id)).await??;
        if let Some(job) = job {
            last_app = Some(deployment.id);
            claimed.push(job);
        }
    }
    *LAST_APP.get().expect("initialized").lock().unwrap() = last_app;
    let count = claimed.len();
    let mut tasks = tokio::task::JoinSet::new();
    for job in claimed {
        let state = state.clone();
        tasks.spawn(async move {
            if let Err(error_value) = process_live(&state, job).await {
                eprintln!("Call worker pass failed: {error_value}");
            }
        });
    }
    while tasks.join_next().await.is_some() {}
    Ok(count)
}

#[cfg(any(test, feature = "testing"))]
async fn mark_interrupted_test_continuations(state: &AppState) -> Result<()> {
    let root = state.data_root.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let app_ids = std::fs::read_dir(crate::layout::apps(&root))?.filter_map(|entry| entry.ok().map(|entry| entry.file_name().to_string_lossy().into_owned())).collect::<Vec<_>>();
        for app_id in app_ids {
        let path = crate::layout::database(&root, &app_id);
        if !path.exists() { continue; }
        let db = app_connection(&root, &app_id)?;
        db.execute(
            "UPDATE __konae_calls SET then_state = 'interrupted', then_message = 'The process stopped while the continuation outcome was unknown. Reset local data before retrying.', leased_until = NULL, updated_at = ?1
             WHERE execution_mode = 'test' AND state IN ('delivered', 'failed') AND then_state = 'processing' AND response_body IS NULL
               AND (leased_until IS NULL OR leased_until < ?1)",
            [now()],
        )?;
        }
        Ok(()) }).await??;
    Ok(())
}

fn capture_test_requests(data_root: &Path, deployment_row: &Deployment) -> Result<usize> {
    let app_id = &deployment_row.id;
    let db = app_connection(data_root, app_id)?;
    let mut statement = db.prepare(
        "SELECT id, action, input, declaration FROM __konae_calls
         WHERE deployment=?3 AND state = 'pending' AND execution_mode = 'test' AND next_attempt_at <= ?1
           AND (error IS NULL OR error <> 'awaiting-response')
         ORDER BY created_at LIMIT ?2",
    )?;
    let rows = statement
        .query_map(rusqlite::params![now(), BATCH, app_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut captured = 0;
    for (id, action, input, declaration) in rows {
        let input: Value = serde_json::from_str(&input).unwrap_or(json!({}));
        let definition: ActionDefinition = serde_json::from_str(&declaration)?;
        let Some(call) = check_kind(&action, &definition).ok().flatten() else { continue };
        let (url, body) = request_parts(&call, &input);
        let mut headers = Vec::new();
        if call.method != "GET" {
            headers.push(("content-type".to_owned(), "application/json".to_owned()));
        }
        headers.extend(request_headers(&call, &input));
        let redacted_headers: Vec<(String, String)> = headers
            .into_iter()
            .map(|(name, value)| {
                let value = if sensitive_name(&name) { "[redacted]".to_owned() } else { value };
                (name, value)
            })
            .collect();
        let body_text = String::from_utf8_lossy(&body).into_owned();
        let changed = db.execute(
            "UPDATE __konae_calls SET method = ?1, url = ?2, request_body = ?3, request_headers = ?4, then_action = ?5,
               error = 'awaiting-response', updated_at = ?6
             WHERE id = ?7 AND state = 'pending' AND execution_mode = 'test'
               AND (error IS NULL OR error <> 'awaiting-response')",
            rusqlite::params![
                call.method,
                redact_url(&url),
                if body.is_empty() { None } else { Some(redact_body(&body_text)) },
                serde_json::to_string(&redacted_headers)?,
                call.then.as_ref().map(|then| then.action.as_str()),
                now(),
                id
            ],
        )?;
        captured += changed;
    }
    Ok(captured)
}

pub fn spawn_worker(state: AppState) {
    use crate::execution::{NextTurn, TimerOnWake, WorkResource, serve_serial_work};

    tokio::spawn(async move {
        let resource = WorkResource::Calls;
        let mut timers = crate::execution::AppTimers::default();
        if let Err(error) = recover_wakes(&state, &mut timers).await {
            eprintln!("Could not recover Call deadlines: {error:#}");
            for app in crate::deployments::deployment_ids(&state).await {
                state.dispatcher.wake(resource, app);
            }
        }
        serve_serial_work(&state, resource, TimerOnWake::Cancel, timers, async |state, app| {
            if !crate::deployments::deployment_exists(state, app).await {
                return NextTurn::Disabled;
            }
            if let Err(error_value) = run_app_once(state, app).await {
                eprintln!("Call worker pass failed for {app}: {error_value}");
                return NextTurn::Retry;
            }
            let _app_handle = match state.open_app(app).await {
                Ok(handle) => handle,
                Err(error) => {
                    eprintln!("Call worker could not reopen app {app}: {error:#}");
                    return NextTurn::Retry;
                }
            };
            match schedule_next_call(state, app).await {
                Ok(Some(deadline)) => NextTurn::CheckAt(deadline),
                Ok(None) => NextTurn::Idle,
                Err(error_value) => {
                    eprintln!("Call retry schedule failed for {app}: {error_value}");
                    NextTurn::Retry
                }
            }
        })
        .await;
    });
}

async fn call_deadline(state: &AppState, app: &str) -> Result<Option<i64>> {
    if crate::maintenance::pause(&state.data_root, app).is_some() {
        return Ok(Some(now() + PAUSE_WAIT_MS));
    }
    let root = state.data_root.clone();
    let query_app = app.to_owned();
    let mode = mode_key(state.execution_mode);
    tokio::task::spawn_blocking(move || -> Result<Option<i64>> {
        let path = crate::layout::database(&root, &query_app);
        let Some(db) = crate::app_db::read_optional(&path)? else { return Ok(None) };
        if !crate::table_exists(&db, "__konae_calls")? { return db.verified_read(None); }
        let due = db.query_row(
            "SELECT MIN(due_at) FROM (
               SELECT CASE WHEN leased_until IS NOT NULL AND leased_until >= ?1 THEN leased_until + 1 ELSE next_attempt_at END AS due_at
                 FROM __konae_calls WHERE deployment=?2 AND state='pending' AND execution_mode=?3
                   AND (?3='live' OR COALESCE(error,'') <> 'awaiting-response')
               UNION ALL
               SELECT CASE WHEN leased_until IS NOT NULL AND leased_until >= ?1 THEN leased_until + 1 ELSE ?1 END AS due_at
                 FROM __konae_calls WHERE deployment=?2 AND execution_mode=?3
                   AND state IN ('delivered','failed') AND then_state='processing'
             )",
            rusqlite::params![now(), query_app, mode], |row| row.get::<_, Option<i64>>(0),
)?;
        db.verified_read(due)
    }).await?
}

async fn schedule_next_call(state: &AppState, app: &str) -> Result<Option<std::time::Instant>> {
    use crate::{execution::WorkResource, installation::app_wakes};
    let _operation = state.copies.operations.read().await;
    let due = app_wakes::reconcile(state, WorkResource::Calls, app, async || call_deadline(state, app).await).await?;
    match due {
        Some(at) if at <= now() => {
            state.dispatcher.wake(WorkResource::Calls, app);
            Ok(None)
        }
        Some(at) => Ok(Some(std::time::Instant::now() + Duration::from_millis(at.saturating_sub(now()).max(0) as u64))),
        None => Ok(None),
    }
}

async fn recover_wakes(state: &AppState, timers: &mut crate::execution::AppTimers) -> Result<()> {
    use crate::{execution::WorkResource, installation::app_wakes};
    let resource = WorkResource::Calls;
    if !app_wakes::recover_timers(state, resource, timers).await? {
        for (app, at) in app_wakes::deadlines(state, resource).await? {
            timers.schedule(app, app_wakes::instant(at));
        }
        let mut apps = crate::deployments::deployment_ids(state).await;
        let after = app_wakes::backfill_after(state, resource).await?;
        for batch in app_wakes::backfill_batches(&mut apps, after.as_deref()) {
            for app in batch {
                let _app_handle = state.open_app(app).await?;
                state.app_recovery.allow_store_change(app, "backfill app call deadlines")?;
                let deadline = call_deadline(state, app).await?;
                app_wakes::record_backfill(state, resource, app, deadline).await?;
                if let Some(deadline) = deadline {
                    timers.schedule(app.clone(), app_wakes::instant(deadline));
                }
            }
            tokio::task::yield_now().await;
        }
        app_wakes::finish_migration(state, resource).await?;
    }
    Ok(())
}

async fn run_app_once(state: &AppState, app_id: &str) -> Result<usize> {
    let _app_handle = state.open_app(app_id).await?;
    state.app_recovery.allow_store_change(app_id, "deliver app calls")?;
    let Some(deployment) = crate::deployment_by_id(state, app_id).await else { return Ok(0) };
    let operation = state.copies.operations.clone().read_owned().await;
    let claim_lock = crate::database_lock(state, app_id).await;
    if !crate::layout::database(&state.data_root, app_id).is_file()
        || crate::maintenance::pause(&state.data_root, app_id).is_some()
    {
        return Ok(0);
    }
    let root = state.data_root.clone();
    let id = app_id.to_owned();
    let test = state.execution_mode.is_test();
    let job = tokio::task::spawn_blocking(move || {
        let _operation = operation;
        if test { claim_recovery(&root, &id, ExecutionMode::Test) } else { claim_live_work(&root, &id) }
    })
    .await??;
    drop(claim_lock);
    if test {
        if let Some(job) = job {
            process(state, job).await?;
        }
        let operation = state.copies.operations.clone().read_owned().await;
        let root = state.data_root.clone();
        return tokio::task::spawn_blocking(move || {
            let _operation = operation;
            capture_test_requests(&root, &deployment)
        })
        .await?;
    }
    let Some(job) = job else { return Ok(0) };
    process_live(state, job).await?;
    Ok(1)
}

async fn process_live(state: &AppState, job: Claimed) -> Result<()> {
    let subject = format!("{}/{} job {}", job.deployment, job.action, job.id);
    let pending =
        crate::copies::Pending::begin(&state.data_root, &subject, "delivering a call and committing its continuation")?;
    let processed = crate::usage::confirmed_signals(process(state, job)).await;
    pending.finish()?;
    processed?
}

fn resolve_sent(sent: &BodyValue, input: &Value) -> Option<Value> {
    match sent {
        BodyValue::Constant(value) => Some(value.clone()),
        BodyValue::Input(input_key) => input.get(input_key).filter(|value| !value.is_null()).cloned(),
    }
}

fn nest_body(flat: Vec<(String, Value)>) -> Value {
    let mut root = Value::Object(serde_json::Map::new());
    for (path, value) in flat {
        if !path.contains('.') {
            root.as_object_mut().expect("object").insert(path, value);
            continue;
        }
        let segments: Vec<&str> = path.split('.').collect();
        let mut cursor = &mut root;
        for (index, segment) in segments.iter().enumerate() {
            let last = index + 1 == segments.len();
            let array_index = segment
                .bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| segment.parse::<usize>().expect("digit segment"));
            if let Some(at) = array_index {
                if !cursor.is_array() {
                    *cursor = Value::Array(Vec::new());
                }
                let array = cursor.as_array_mut().expect("array");
                while array.len() <= at {
                    array.push(Value::Null);
                }
                if last {
                    array[at] = value;
                    break;
                }
                if array[at].is_null() {
                    let next = segments[index + 1];
                    array[at] = if next.bytes().all(|byte| byte.is_ascii_digit()) {
                        Value::Array(Vec::new())
                    } else {
                        Value::Object(serde_json::Map::new())
                    };
                }
                cursor = &mut array[at];
            } else {
                if !cursor.is_object() {
                    *cursor = Value::Object(serde_json::Map::new());
                }
                let object = cursor.as_object_mut().expect("object");
                if last {
                    object.insert(segment.to_string(), value);
                    break;
                }
                if !object.contains_key(*segment) {
                    let next = segments[index + 1];
                    object.insert(
                        segment.to_string(),
                        if next.bytes().all(|byte| byte.is_ascii_digit()) {
                            Value::Array(Vec::new())
                        } else {
                            Value::Object(serde_json::Map::new())
                        },
                    );
                }
                cursor = object.get_mut(*segment).expect("just inserted");
            }
        }
    }
    root
}

fn request_parts(call: &Call, input: &Value) -> (url::Url, Vec<u8>) {
    let mut url = call.url.clone();
    let mut flat = Vec::new();
    for (key, sent) in &call.body {
        if let Some(value) = resolve_sent(sent, input) {
            flat.push((key.clone(), value));
        }
    }
    if call.method == "GET" {
        if !flat.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in &flat {
                let text = match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                pairs.append_pair(key, &text);
            }
        }
        (url, Vec::new())
    } else {
        (url, nest_body(flat).to_string().into_bytes())
    }
}

fn request_headers(call: &Call, input: &Value) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    for (name, sent) in &call.headers {
        let Some(value) = resolve_sent(sent, input) else { continue };
        let text = match value {
            Value::String(text) => text,
            other => other.to_string(),
        };
        headers.push((name.clone(), text));
    }
    headers
}

fn nonce() -> String {
    Uuid::new_v4().simple().to_string()
}

fn caller_address(deployment_id: &str) -> IpAddr {
    let digest = crate::digest(deployment_id.as_bytes());
    let bytes = hex::decode(&digest[..14]).unwrap_or_default();
    let mut octets = [0u8; 16];
    octets[0] = 0xfd;
    octets[1..8].copy_from_slice(&bytes[..7]);
    octets[15] = 1;
    IpAddr::V6(Ipv6Addr::from(octets))
}

async fn process(state: &AppState, mut job: Claimed) -> Result<()> {
    let data_root = state.data_root.clone();
    let deployment = crate::deployment_by_id(state, &job.deployment).await;
    let Some(mut deployment) = deployment else {
        let attempt = Attempt { error: Some("app-gone"), ..Default::default() };
        return finish(&data_root, &job, &attempt, None);
    };
    deployment.artifact_version = job.release.clone();
    if crate::maintenance::pause(&data_root, &deployment.id).is_some() {
        return release(&data_root, &job, PAUSE_WAIT_MS, false, &Attempt::default());
    }
    let definition: ActionDefinition = serde_json::from_value(job.declaration.clone())?;
    let call = check_kind(&job.action, &definition).ok().flatten();
    let Some(call) = call else {
        let attempt = Attempt { error: Some("action-gone"), ..Default::default() };
        return finish(&data_root, &job, &attempt, None);
    };
    let (url, body) = request_parts(&call, &job.input);
    let attempt = if let Some(stored) = &job.stored_response {
        Attempt {
            method: Some(call.method.clone()),
            url: Some(url.to_string()),
            status: stored.status,
            error: stored.error,
            answer: stored.answer.clone(),
        }
    } else {
        let extra_headers = request_headers(&call, &job.input);
        let mut attempt =
            Attempt { method: Some(call.method.clone()), url: Some(url.to_string()), ..Default::default() };
        let mut retry = false;
        match send(state, &deployment, &call, &url, &body, &extra_headers, job.traceparent.as_deref()).await {
            Ok((status, answer)) => {
                attempt.status = Some(status);
                attempt.answer = answer;
            }
            Err((kind, retryable)) => {
                attempt.error = Some(kind);
                retry = retryable;
            }
        }
        if let Some(backoff) = attempt.retry_delay(job.attempts, retry) {
            return release(&data_root, &job, backoff, true, &attempt);
        }
        if call.then.is_some() && job.continuation.is_some() {
            let Some(leased_until) = store_response(&data_root, &job, &attempt)? else {
                return Ok(());
            };
            job.leased_until = leased_until;
        }
        attempt
    };
    let Some(then) = &call.then else {
        return finish(&data_root, &job, &attempt, None);
    };
    let Some(continuation) = &job.continuation else {
        return finish(
            &data_root,
            &job,
            &attempt,
            Some((&then.action, "failed", Some("The accepted continuation declaration is missing."))),
        );
    };
    let definition = serde_json::from_value(continuation["definition"].clone())?;
    run_then(
        state,
        &deployment,
        &definition,
        then,
        &job.input,
        &attempt,
        ThenAttempt { call_id: &job.id, release: &job.release, number: job.attempts, leased_until: job.leased_until },
    )
    .await
}

async fn send(
    state: &AppState,
    deployment: &Deployment,
    call: &Call,
    url: &url::Url,
    body: &[u8],
    extra_headers: &[(String, String)],
    traceparent: Option<&str>,
) -> Result<(u16, Vec<u8>), (&'static str, bool)> {
    let target = target(state, url).await?;
    send_to_target(state, deployment, call, url, body, extra_headers, traceparent, target).await
}

#[allow(clippy::too_many_arguments)]
async fn send_to_target(
    state: &AppState,
    deployment: &Deployment,
    call: &Call,
    url: &url::Url,
    body: &[u8],
    extra_headers: &[(String, String)],
    traceparent: Option<&str>,
    target: Target,
) -> Result<(u16, Vec<u8>), (&'static str, bool)> {
    let secret = match &call.auth {
        None => None,
        Some(auth) => {
            let found = crate::http::read_secrets(&state.data_root, &deployment.id)
                .and_then(|db| crate::http::project_secret(&db, auth.secret()));
            match found {
                Ok(Some(value)) => Some(value),
                Ok(None) => return Err(("secret-unset", false)),
                Err(_) => return Err(("secret-unavailable", true)),
            }
        }
    };
    let path = url.path().to_owned();
    let query = url.query().unwrap_or("").to_owned();
    let mut headers: Vec<(String, String)> = vec![("content-type".into(), "application/json".into())];
    headers.extend(extra_headers.iter().cloned());
    match (&call.auth, secret) {
        (Some(Auth::Sign { header, .. }), Some(secret)) => {
            let signed = crate::http::SignedRequest { method: &call.method, path: &path, query: &query, body };
            headers.push((header.clone(), crate::http::sign(&secret, now_ms() / 1000, &nonce(), &signed)));
        }
        (Some(Auth::Key { .. }), Some(secret)) => headers.push(("authorization".into(), format!("Bearer {secret}"))),
        _ => {}
    }
    if let Some(traceparent) =
        traceparent.filter(|_| !headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("traceparent")))
        && let Some(attempt_traceparent) = crate::functions::trace::child_traceparent(traceparent)
    {
        headers.push(("traceparent".into(), attempt_traceparent));
    }
    match target {
        Target::App(app) => {
            Ok(send_in_process(state, deployment, &app, &call.method, &path, &query, &headers, body).await?)
        }
        Target::Outside(address) => send_outside(url, address, &call.method, &headers, body).await,
    }
}

#[allow(clippy::too_many_arguments)]
async fn send_in_process(
    state: &AppState,
    caller: &Deployment,
    app: &Deployment,
    method: &str,
    path: &str,
    query: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<(u16, Vec<u8>), (&'static str, bool)> {
    if crate::maintenance::pause(&state.data_root, &app.id).is_some() {
        return Ok((503, br#"{"error":"This app is paused."}"#.to_vec()));
    }
    let mut map = HeaderMap::new();
    map.insert(header::HOST, HeaderValue::from_str(&app.hostname).map_err(|_| ("app-not-found", false))?);
    for (name, value) in headers {
        let name = axum::http::HeaderName::from_bytes(name.as_bytes()).map_err(|_| ("invalid-header", false))?;
        map.insert(name, HeaderValue::from_str(value).map_err(|_| ("invalid-header", false))?);
    }
    #[cfg(test)]
    if let Some(value) = map.get("traceparent").and_then(|value| value.to_str().ok()) {
        TEST_IN_PROCESS_TRACEPARENTS
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(value.to_owned());
    }
    let response =
        crate::http::call_route(state, app, method, path, query, body, &map, caller_address(&caller.id)).await;
    let status = response.status().as_u16();
    match axum::body::to_bytes(response.into_body(), MAX_ANSWER_BYTES).await {
        Ok(bytes) => Ok((status, bytes.to_vec())),
        Err(_) => Err(("answer-too-large", false)),
    }
}

pub async fn send_outside(
    url: &url::Url,
    address: SocketAddr,
    method: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<(u16, Vec<u8>), (&'static str, bool)> {
    let host = url.host_str().unwrap_or("");
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(TIMEOUT)
        .user_agent("Konae-Kernel")
        .resolve(host, address)
        .build()
        .map_err(|_| ("network", true))?;
    let mut request =
        if method == "GET" { client.get(url.clone()) } else { client.post(url.clone()).body(body.to_vec()) };
    for (name, value) in headers {
        if method == "GET" && name == "content-type" {
            continue;
        }
        request = request.header(name.as_str(), value.as_str());
    }
    let failure =
        |error_value: reqwest::Error| if error_value.is_timeout() { ("timeout", true) } else { ("network", true) };
    let mut response = request.send().await.map_err(failure)?;
    let status = response.status().as_u16();
    if response.content_length().is_some_and(|length| length as usize > MAX_ANSWER_BYTES) {
        return Err(("answer-too-large", false));
    }
    let mut answer = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failure)? {
        if answer.len() + chunk.len() > MAX_ANSWER_BYTES {
            return Err(("answer-too-large", false));
        }
        answer.extend_from_slice(&chunk);
    }
    Ok((status, answer))
}

fn answer_document(input: &Value, attempt: &Attempt) -> Value {
    let body = serde_json::from_slice::<Value>(&attempt.answer).ok().filter(|_| !attempt.answer.is_empty());
    json!({
        "ok": attempt.ok(),
        "status": attempt.status,
        "error": attempt.error,
        "body": body,
        "input": input,
    })
}

async fn run_then(
    state: &AppState,
    deployment: &Deployment,
    mutation: &ActionDefinition,
    then: &Then,
    input: &Value,
    attempt: &Attempt,
    identity: ThenAttempt<'_>,
) -> Result<()> {
    if let Err(refused) = crate::modules::require_on(&deployment.modules, "calls") {
        return persist_then_outcome(state, deployment, identity, &then.action, ThenOutcome::Failed(refused.message))
            .await;
    }
    let execution = crate::execution::Context::new(
        deployment.id.clone(),
        identity.release.to_owned(),
        crate::execution::Actor::Job {
            id: format!("call:{}", then.action),
            authority: crate::execution::JobAuthority::CallContinuation,
        },
        [then.action.clone()],
    );
    if let Err(code) = execution.authorize_action(&then.action, &mutation.access) {
        let message = format!("Continuation action is not authorized: {code}.");
        return persist_then_outcome(state, deployment, identity, &then.action, ThenOutcome::Failed(message)).await;
    }
    let document = answer_document(input, attempt);
    let mut values = serde_json::Map::new();
    for (key, pointer) in &then.inputs {
        let Some(value) = document.pointer(pointer).filter(|value| !value.is_null()) else { continue };
        let declared = mutation
            .bindings
            .iter()
            .find(|binding| binding.key.as_deref() == Some(key.as_str()))
            .and_then(|binding| binding.value_type.as_deref());
        let value = match (declared, value) {
            (Some("string"), Value::String(_)) => value.clone(),
            (Some("string"), other) => Value::String(other.to_string()),
            _ => value.clone(),
        };
        values.insert(key.clone(), value);
    }
    let values = Value::Object(values);
    let params = match resolve_bindings(mutation, &values, None) {
        Ok(params) => params,
        Err(message) => {
            return persist_then_outcome(state, deployment, identity, &then.action, ThenOutcome::Failed(message)).await;
        }
    };
    let path = database_path(state, &deployment.id);
    let action = mutation.clone();
    let notify_context = crate::notify::MutationContext {
        app: deployment.id.clone(),
        release: identity.release.to_owned(),
        action: then.action.clone(),
        input: values.clone(),
        account: None,
        actor_id: None,
        at: crate::now_ms(),
        documents_rule: None,
    };
    let operation = {
        let guard = action_lock(state, &deployment.id, &mutation.kind).await;
        match state.guards.statement_permit(&deployment.id).await {
            Ok(permit) => {
                let parameters = params;
                let call_name = then.action.clone();
                let receipt_call_id = identity.call_id.to_owned();
                let receipt_app_id = deployment.id.clone();
                let receipt_release = identity.release.to_owned();
                let number = identity.number;
                let leased_until = identity.leased_until;
                let wakes = crate::installation::app_wakes::reserve_mutation(state, &deployment.id, &action).await?;
                tokio::task::spawn_blocking(move || -> anyhow::Result<crate::Ran> {
                    let (_guard, _permit, _wakes) = (guard, permit, wakes);
                    let mut connection = crate::app_db::open(&path)?;
                    let internal_access = connection.kernel_effect_token();
                    let transaction = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    let ran = crate::actions::run_mutation_effects_on_connection(
                        &transaction,
                        &internal_access,
                        &action,
                        parameters,
                        action.notify.as_ref().map(|_| notify_context),
                    )?;
                    if let crate::guard::Outcome::Refused(message) =
                        crate::guard::outcome(&call_name, &action, &ran.answer)
                    {
                        return Err(GuardRefused(message).into());
                    }
                    let identity =
                        ThenAttempt { call_id: &receipt_call_id, release: &receipt_release, number, leased_until };
                    crate::app_data::with_kernel_effect_access(&internal_access, || {
                        identity.complete(&transaction, &receipt_app_id, &call_name, &ThenOutcome::Done)
                    })?;
                    transaction.commit()?;
                    Ok(ran)
                })
                .await
            }
            Err(_) => anyhow::bail!("Continuation {} waits for a free SQL slot.", then.action),
        }
    };
    match operation {
        Ok(Ok(ran)) => {
            let outcome = crate::guard::outcome(&then.action, mutation, &ran.answer);
            crate::usage::execution(&state.data_root, &deployment.id, &then.action, "continuation", "ok");
            crate::usage::count(&state.data_root, &deployment.id, crate::usage::Operation::Action(then.action.clone()));
            if matches!(outcome, crate::guard::Outcome::Changed) {
                crate::usage::signal(&state.data_root, &deployment.id, &then.action, mutation, &values, None);
                if ran.notify_intent.is_some() {
                    crate::notify::wake_for_commit(state, &deployment.id);
                }
            }
            Ok(())
        }
        Ok(Err(error)) if crate::actions::database_unavailable(&error) => {
            Err(error.context(format!("Continuation {} could not use the app's database.", then.action)))
        }
        Ok(Err(error_value)) => {
            let outcome = continuation_error(&error_value);
            let refused = matches!(outcome, ThenOutcome::Refused(_));
            persist_then_outcome(state, deployment, identity, &then.action, outcome).await?;
            if refused {
                crate::usage::execution(&state.data_root, &deployment.id, &then.action, "continuation", "refused");
                crate::usage::count(
                    &state.data_root,
                    &deployment.id,
                    crate::usage::Operation::Refused(then.action.clone()),
                );
            } else {
                crate::usage::execution(&state.data_root, &deployment.id, &then.action, "continuation", "failed");
            }
            Ok(())
        }
        Err(error_value) => {
            persist_then_outcome(
                state,
                deployment,
                identity,
                &then.action,
                ThenOutcome::Failed(error_value.to_string()),
            )
            .await
        }
    }
}

async fn persist_then_outcome(
    state: &AppState,
    deployment: &Deployment,
    identity: ThenAttempt<'_>,
    action: &str,
    outcome: ThenOutcome,
) -> Result<()> {
    let root = state.data_root.clone();
    let app = deployment.id.clone();
    let call = identity.call_id.to_owned();
    let action = action.to_owned();
    let revision = identity.release.to_owned();
    let number = identity.number;
    let leased_until = identity.leased_until;
    tokio::task::spawn_blocking(move || {
        let identity = ThenAttempt { call_id: &call, release: &revision, number, leased_until };
        let db = app_connection(&root, &app)?;
        identity.complete(&db, &app, &action, &outcome)
    })
    .await?
}

pub fn page_before(a: &Value) -> Result<i64> {
    crate::row_page::before(a.get("cursor").and_then(Value::as_str))
}

pub async fn admin_call(state: &AppState, deployment: &Deployment, a: &Value) -> Result<Value> {
    let before = page_before(a)?;
    let data_root = state.data_root.clone();
    let id = deployment.id.clone();
    tokio::task::spawn_blocking(move || read_outbox(&data_root, &id, before)).await?
}
#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("{label}-{}", Uuid::new_v4()))
    }

    async fn apps_state(label: &str, public_origin: &str) -> (AppState, PathBuf) {
        let root = temp_root(label);
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        (test_state(&root, public_origin), root)
    }

    async fn editor_apps_state(label: &str) -> (AppState, PathBuf) {
        apps_state(label, "https://editor.example.org").await
    }

    fn notes_pending_calls_db(root: &Path) -> (PathBuf, rusqlite::Connection) {
        std::fs::create_dir_all(root).unwrap();
        let database = root.join("database.sqlite");
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE notes (id INTEGER PRIMARY KEY);
                 CREATE TABLE __konae_calls (id TEXT, continuation TEXT, state TEXT, then_state TEXT, created_at INTEGER);",
).unwrap();
        (database, connection)
    }

    #[test]
    fn recovery_retires_claimed_calls_without_resending_unconfirmed_outcomes() {
        let root = temp_root("konae-recovered-calls");
        {
            let db = app_connection(&root, "app").unwrap();
            db.execute_batch("INSERT INTO __konae_calls(id,deployment,action,input,state,next_attempt_at,leased_until,created_at,updated_at)
                VALUES('claimed','app','send','{}','pending',0,1,1,1),('waiting','app','send','{}','pending',0,NULL,1,1)").unwrap();
        }
        retire_recovered_outcomes(&root, "app").unwrap();
        retire_recovered_outcomes(&root, "app").unwrap();
        let claimed = claim(&root, "app").unwrap().unwrap();
        assert_eq!(claimed.id, "waiting");
        let db = app_connection(&root, "app").unwrap();
        let row: (String, String) = db
            .query_row("SELECT state,error FROM __konae_calls WHERE id='claimed'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(row, ("failed".into(), "recovery-outcome-unknown".into()));
        drop(db);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn continuation_error_only_classifies_typed_guard_refusals_as_refused() {
        let action: ActionDefinition = serde_json::from_value(json!({
            "kind": "mutation",
            "access": "anonymous",
            "statement": "UPDATE items SET value='miss' WHERE id=999",
            "bindings": [],
            "guard": "No item changed." }))
        .unwrap();
        let guard_error = match crate::guard::outcome("items.guarded", &action, &json!({"changes": 0})) {
            crate::guard::Outcome::Refused(message) => anyhow::Error::new(GuardRefused(message)),
            _ => panic!("expected a guard refusal"),
        };
        assert_eq!(continuation_error(&guard_error), ThenOutcome::Refused("No item changed.".into()));
        assert_eq!(
            continuation_error(&anyhow::anyhow!("guard-refused:database is locked")),
            ThenOutcome::Failed("guard-refused:database is locked".into()),
        );
    }

    #[tokio::test]
    async fn continuation_persistence_requires_a_matching_active_attempt() {
        let (state, root) = editor_apps_state("konae-continuation-persist").await;
        let app = publish(
            &state,
            call_action("https://hooks.invalid/send"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();

        app_connection(&root, &app.id).unwrap().execute(
            "INSERT INTO __konae_calls (id,deployment,release,action,input,state,attempts,next_attempt_at,leased_until,then_state,created_at,updated_at)
             VALUES ('expired-call',?1,?2,'hook.send','{}','delivered',1,0,0,'processing',0,0)",
            rusqlite::params![app.id, app.artifact_version],
        ).unwrap();
        for call_id in ["missing-call", "expired-call"] {
            let error = persist_then_outcome(
                &state,
                &app,
                ThenAttempt { call_id, release: &app.artifact_version, number: 1, leased_until: 0 },
                "hook.logged",
                ThenOutcome::Failed("synthetic persistence check".into()),
            )
            .await
            .unwrap_err();
            assert!(error.to_string().contains("no longer owns its continuation"));
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn call_worker_schedules_the_lease_expiry_of_a_processing_continuation() {
        let (state, root) = editor_apps_state("konae-continuation-lease").await;
        let app = publish(
            &state,
            call_action("https://hooks.invalid/send"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();
        let lease = now() + LEASE_MS;
        app_connection(&root, &app.id)
            .unwrap()
            .execute(
                "INSERT INTO __konae_calls (id,deployment,action,input,state,next_attempt_at,leased_until,then_state,created_at,updated_at)
                 VALUES ('continuation',?1,'hook.send','{}','delivered',0,?2,'processing',?3,?3)",
                rusqlite::params![app.id, lease, now()],
).unwrap();

        assert!(schedule_next_call(&state, &app.id).await.unwrap().is_some());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recovering_a_continuation_does_not_restore_the_previous_lease() -> Result<()> {
        let root = temp_root("konae-call-lease");
        let db = app_connection(&root, "app")?;
        db.execute(
            "INSERT INTO __konae_calls(id,deployment,action,release,input,state,attempts,next_attempt_at,leased_until,then_state,created_at,updated_at)
             VALUES ('job','app','hook.send','published','{}','delivered',2,0,1,'processing',0,0)",
            [],
        )?;
        drop(db);

        let old = ThenAttempt { call_id: "job", release: "published", number: 2, leased_until: 1 };
        let claimed = claim_recovery(&root, "app", ExecutionMode::Live)?
            .context("The expired continuation was not reclaimed.")?;
        assert_eq!(claimed.attempts, old.number);
        assert!(claimed.leased_until > old.leased_until);
        let db = app_connection(&root, "app")?;
        assert!(old.complete(&db, "app", "hook.logged", &ThenOutcome::Done).is_err());
        let current = ThenAttempt { leased_until: claimed.leased_until, ..old };
        current.complete(&db, "app", "hook.logged", &ThenOutcome::Done)?;
        assert!(claim_recovery(&root, "app", ExecutionMode::Live)?.is_none());
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_calls_do_not_rearm_the_live_worker() -> Result<()> {
        let root = temp_root("konae-test-call-deadline");
        let db = app_connection(&root, "app")?;
        db.execute(
            "INSERT INTO __konae_calls(id,deployment,action,input,state,execution_mode,next_attempt_at,created_at,updated_at)
             VALUES ('fixture','app','hook.send','{}','pending','test',?1,0,0)",
            [now() + PAUSE_WAIT_MS],
        )?;
        drop(db);
        let mut state = AppState::for_test(&root);
        state.execution_mode = crate::execution::ExecutionMode::Live;
        assert!(schedule_next_call(&state, "app").await?.is_none());
        let db = app_connection(&root, "app")?;
        db.execute(
            "UPDATE __konae_calls SET state='delivered',then_state='processing',leased_until=?1",
            [now() + PAUSE_WAIT_MS],
        )?;
        assert!(schedule_next_call(&state, "app").await?.is_none());
        state.execution_mode = crate::execution::ExecutionMode::Test;
        assert!(schedule_next_call(&state, "app").await?.is_some());
        db.execute("UPDATE __konae_calls SET leased_until=0", [])?;
        assert!(claim_recovery(&root, "app", ExecutionMode::Live)?.is_none());
        assert!(claim_recovery(&root, "app", ExecutionMode::Test)?.is_some());
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn direct_upgrade_backfill_schedules_an_overdue_legacy_call() -> Result<()> {
        let (state, root) = editor_apps_state("konae-call-wake-upgrade").await;
        drop(Connection::open(root.join(crate::installation::database::FILE))?);
        state.app_recovery.mark_unavailable(crate::app_recovery::storage::INSTALLATION_ID);
        let app = publish(
            &state,
            call_action("https://hooks.invalid/backfill"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();
        let db = app_connection(&root, &app.id)?;
        let deadline = now() - 10;
        db.execute(
            "INSERT INTO __konae_calls(id,deployment,action,input,state,execution_mode,next_attempt_at,created_at,updated_at)
             VALUES ('legacy-due',?1,'hook.send','{}','pending','live',?2,0,0)",
            rusqlite::params![app.id, deadline],
        )?;
        drop(db);

        let mut timers = crate::execution::AppTimers::default();
        recover_wakes(&state, &mut timers).await?;
        assert!(crate::installation::app_wakes::migrated(&state, crate::execution::WorkResource::Calls).await?);
        assert_eq!(
            crate::installation::app_wakes::deadlines(&state, crate::execution::WorkResource::Calls).await?,
            vec![(app.id.clone(), deadline)],
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn pending_continuations_block_schema_removal_until_the_job_finishes() {
        let root = temp_root("konae-pending-continuation");
        let (database, connection) = notes_pending_calls_db(&root);
        let continuation = json!({"action":"notes.finish","definition":{"kind":"mutation","access":"anonymous","bindings":[],"statement":"UPDATE notes SET retired = 1 WHERE id = 1"}}).to_string();
        connection
            .execute("INSERT INTO __konae_calls VALUES ('job-a', ?1, 'pending', NULL, 1)", [&continuation])
            .unwrap();
        drop(connection);

        let refused = check_pending_continuations(&database).unwrap_err();
        let refusal = crate::refusal::of(&refused).unwrap();
        assert_eq!(refusal.code, "schema.pending-work");
        assert!(refusal.message.contains("job-a"));
        let unchanged: i64 = rusqlite::Connection::open(&database)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM notes", [], |row| row.get(0))
            .unwrap();
        assert_eq!(unchanged, 0, "rehearsal must not alter the app database");

        rusqlite::Connection::open(&database)
            .unwrap()
            .execute("UPDATE __konae_calls SET state='delivered', then_state='done' WHERE id='job-a'", [])
            .unwrap();
        check_pending_continuations(&database).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pending_continuation_keeps_columns_used_only_by_its_notice() {
        let root = temp_root("konae-pending-notice");
        let (database, connection) = notes_pending_calls_db(&root);
        let continuation = json!({"action":"notes.finish","definition":{
            "kind":"mutation","access":"anonymous","bindings":[],"statement":"UPDATE notes SET id=1 WHERE id=1",
            "notify":{"to":"owner","changes":["retired"],"subject":"Updated","body":"{changes}"}
        }})
        .to_string();
        connection
            .execute("INSERT INTO __konae_calls VALUES ('job-notice', ?1, 'delivered', 'pending', 1)", [&continuation])
            .unwrap();
        let refused = check_pending_continuations(&database).unwrap_err();
        assert_eq!(crate::refusal::of(&refused).unwrap().code, "schema.pending-work");
        connection.execute("ALTER TABLE notes ADD COLUMN retired TEXT", []).unwrap();
        check_pending_continuations(&database).unwrap();
        drop(connection);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn program(actions: &Value) -> ActionProgram {
        serde_json::from_value(json!({"version": 1, "actions": actions})).unwrap()
    }

    /// The Validation Gate runs the same file in src/agent/gate-release.test.ts.
    /// The rules come from the file, not from the environment, so the
    /// test does not race other tests that set it.
    #[test]
    fn release_checks_refuse_what_the_gate_refuses_with_the_same_message() {
        use base64::Engine;
        let file: Value = serde_json::from_str(include_str!("../release-cases.json")).unwrap();
        let hosts = file["rules"]["installationHosts"].as_array().unwrap();
        let rules = crate::domain::Rules {
            suffix: file["rules"]["suffix"].as_str().unwrap().to_owned(),
            installation_hosts: hosts.iter().map(|host| host.as_str().unwrap().to_owned()).collect(),
            reserved_namespace: None,
        };
        let cases = file["cases"].as_array().unwrap();
        assert!(cases.len() >= 20);
        for case in cases {
            let name = case["case"].as_str().unwrap();
            let root = temp_root("konae-release-case");
            let db = crate::http::secrets_store(&root, "project_a").unwrap();
            for (index, secret) in case["secrets"].as_array().unwrap().iter().enumerate() {
                // A value that is not base64 when the case says it is no svix key.
                let value = if secret["svixKey"] == json!(false) {
                    format!("whsec_not*base64*{index}")
                } else {
                    format!(
                        "whsec_{}",
                        base64::engine::general_purpose::STANDARD.encode(format!("release-case-key-{index}"))
                    )
                };
                let set = json!({"name": secret["name"], "value": value, "use": secret["use"]});
                crate::http::secrets_call(&db, "project_a", None, "secret_set", &set).unwrap();
            }
            let listed = crate::http::secrets_call(&db, "project_a", None, "secrets_list", &json!({})).unwrap();
            for secret in case["secrets"].as_array().unwrap() {
                let row =
                    listed["secrets"].as_array().unwrap().iter().find(|row| row["name"] == secret["name"]).unwrap();
                assert_eq!(row["use"], secret["use"], "{name}: secrets_list answers the use the case set");
                if let Some(flag) = secret.get("svixKey") {
                    assert_eq!(&row["svixKey"], flag, "{name}: secrets_list answers whether the value is a svix key");
                }
            }
            let outcome = check_release(&rules, &db, &program(&case["actions"])).map_err(|error| {
                crate::refusal::of(&error).cloned().unwrap_or_else(|| panic!("{name}: {error} carries no code"))
            });
            crate::refusal::assert_case(case, outcome);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    /// The editor runs the same file in src/kernel/calls.test.ts.
    #[test]
    fn declarations_refuse_what_the_editor_refuses_with_the_same_message() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../call-cases.json")).unwrap();
        assert!(cases.len() >= 40);
        for case in cases {
            let outcome = if let Some(connects) = case.get("connects") {
                check_connects(&json!({"connects": connects}))
            } else {
                crate::action_shape::check_program(&program(&case["actions"]))
            };
            crate::refusal::assert_case(&case, outcome);
        }
    }

    #[test]
    fn private_loopback_link_local_and_disguised_addresses_are_not_public() {
        let refused = [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "0.1.2.3",
            "255.255.255.255",
            "224.0.0.1",
            "240.0.0.1",
            "192.0.0.8",
            "198.18.0.1",
            "192.0.2.1",
            "::1",
            "::",
            "fc00::1",
            "fd00:ec2::254",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
            "2001:db8::1",
            "::127.0.0.1",
        ];
        for address in refused {
            assert!(!public_address(address.parse().unwrap()), "{address}");
        }
        for address in
            ["93.184.216.34", "1.1.1.1", "2606:4700:4700::1111", "::ffff:93.184.216.34", "64:ff9b::5db8:d822"]
        {
            assert!(public_address(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn the_answer_document_carries_status_body_error_and_input() {
        let attempt = Attempt { status: Some(403), answer: br#"{"error":"No."}"#.to_vec(), ..Default::default() };
        let document = answer_document(&json!({"id": 7}), &attempt);
        assert_eq!(
            document,
            json!({"ok": false, "status": 403, "error": null, "body": {"error": "No."}, "input": {"id": 7}})
        );
        let attempt = Attempt { error: Some("timeout"), ..Default::default() };
        assert_eq!(answer_document(&json!({}), &attempt)["error"], "timeout");
        assert!(attempt.retryable(true));
        assert!(!Attempt { status: Some(404), ..Default::default() }.retryable(false));
        assert!(Attempt { status: Some(503), ..Default::default() }.retryable(false));
        assert!(Attempt { status: Some(429), ..Default::default() }.retryable(false));
    }

    #[test]
    fn a_get_carries_its_body_keys_as_query_parameters_and_a_post_as_json() {
        let action: ActionDefinition = serde_json::from_value(json!({
            "kind": "call", "access": "anonymous", "method": "GET", "url": "https://api.example.com/v1/items?fixed=1",
            "bindings": [{"source": "input", "key": "q", "type": "string"}, {"source": "input", "key": "n", "type": "number", "nullable": true}],
            "body": {"query": "q", "limit": "n", "source": {"value": "tasks"}}
        })).unwrap();
        let call = declaration("items.find", &action).unwrap();
        let (url, body) = request_parts(&call, &json!({"q": "a b", "n": null}));
        assert_eq!(url.as_str(), "https://api.example.com/v1/items?fixed=1&query=a+b&source=tasks");
        assert!(body.is_empty());
        let post = Call { method: "POST".into(), ..call };
        let (_, body) = request_parts(&post, &json!({"q": "x", "n": 3}));
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"query": "x", "limit": 3, "source": "tasks"})
        );
    }

    #[test]
    fn a_post_expands_dotted_body_keys_and_sets_idempotency_key() {
        let action: ActionDefinition = serde_json::from_value(json!({
            "kind": "call", "access": "authenticated", "method": "POST", "url": "https://api.stripe.com/v1/checkout/sessions",
            "bindings": [
                {"source": "input", "key": "orderId", "type": "string"},
                {"source": "input", "key": "qty", "type": "number"},
                {"source": "input", "key": "price", "type": "string"},
                {"source": "input", "key": "idempotency", "type": "string"}
            ],
            "body": {
                "mode": {"value": "payment"},
                "client_reference_id": "orderId",
                "line_items.0.price": "price",
                "line_items.0.quantity": "qty"
            },
            "headers": {"Idempotency-Key": "idempotency"},
            "auth": {"key": "stripe_secret"}
        })).unwrap();
        let call = declaration("orders.checkout", &action).unwrap();
        let (_, body) = request_parts(
            &call,
            &json!({"orderId": "42", "qty": 2, "price": "price_print", "idempotency": "order-42"}),
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({ "mode": "payment", "client_reference_id": "42", "line_items": [{"price": "price_print", "quantity": 2}] })
        );
        assert_eq!(
            request_headers(&call, &json!({"idempotency": "order-42"})),
            vec![("Idempotency-Key".into(), "order-42".into())]
        );
    }

    #[test]
    fn each_calling_app_gets_its_own_synthetic_client_address() {
        let first = caller_address("dep_one");
        assert_eq!(first, caller_address("dep_one"));
        assert_ne!(crate::limits::client_key(first), crate::limits::client_key(caller_address("dep_two")));
        assert!(!public_address(first));
    }

    /// A one-request HTTP server on loopback. `send_outside` takes the address
    /// it connects to, so it can be pointed here without the address check.
    async fn server(answer: Vec<u8>, delay: Duration) -> (SocketAddr, tokio::task::JoinHandle<Vec<u8>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 8192];
            let read = socket.read(&mut request).await.unwrap();
            tokio::time::sleep(delay).await;
            let _ = socket.write_all(&answer).await;
            request.truncate(read);
            request
        });
        (address, handle)
    }

    #[tokio::test]
    async fn an_outside_call_reads_the_answer_follows_no_redirect_and_caps_the_body() {
        let url = url::Url::parse("https://api.example.com/hook").unwrap();
        let plain = url::Url::parse("http://api.example.com/hook").unwrap();
        let (address, request) =
            server(b"HTTP/1.1 201 Created\r\ncontent-length: 11\r\n\r\n{\"ok\":true}".to_vec(), Duration::ZERO).await;
        let answer = send_outside(&plain, address, "POST", &[("x-sig".into(), "t=1".into())], b"{}").await.unwrap();
        assert_eq!(answer, (201, br#"{"ok":true}"#.to_vec()));
        let sent = String::from_utf8(request.await.unwrap()).unwrap();
        assert!(sent.starts_with("POST /hook HTTP/1.1"), "{sent}");
        assert!(sent.to_ascii_lowercase().contains("x-sig: t=1"), "{sent}");

        let (address, _) = server(
            b"HTTP/1.1 302 Found\r\nlocation: http://169.254.169.254/\r\ncontent-length: 0\r\n\r\n".to_vec(),
            Duration::ZERO,
        )
        .await;
        assert_eq!(send_outside(&plain, address, "GET", &[], b"").await.unwrap().0, 302);

        let big = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{}",
            MAX_ANSWER_BYTES + 1,
            "x".repeat(MAX_ANSWER_BYTES + 1)
        );
        let (address, _) = server(big.into_bytes(), Duration::ZERO).await;
        assert_eq!(send_outside(&plain, address, "GET", &[], b"").await, Err(("answer-too-large", false)));

        // https to a server that speaks plain HTTP fails as a network error, which retries.
        let (address, _) = server(b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), Duration::ZERO).await;
        assert!(send_outside(&url, address, "GET", &[], b"").await.unwrap_err().1);
    }

    fn test_state(root: &Path, public_origin: &str) -> AppState {
        AppState {
            public_origin: public_origin.into(),
            host_suffix: "apps.example.org".into(),
            ..AppState::for_test(root)
        }
    }

    #[test]
    fn call_claims_give_each_ready_app_one_turn_per_batch() {
        let root = temp_root("konae-call-fair");
        std::fs::create_dir_all(&root).unwrap();
        for app in ["app-a", "app-b"] {
            let db = app_connection(&root, app).unwrap();
            for index in 0..3 {
                db.execute(
                    "INSERT INTO __konae_calls (id, deployment, action, input, state, next_attempt_at, created_at, updated_at)
                     VALUES (?1, ?2, 'send', '{}', 'pending', 0, 0, 0)",
                    rusqlite::params![format!("{app}-{index}"), app],
                ).unwrap();
            }
            drop(db);
        }

        for app in ["app-a", "app-b"] {
            assert!(claim(&root, app).unwrap().is_some());
            assert!(claim(&root, app).unwrap().is_some());
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn stale_attempts_cannot_commit_a_call_result() {
        let root = temp_root("konae-call-stale");
        let db = app_connection(&root, "app").unwrap();
        db.execute(
            "INSERT INTO __konae_calls (id,deployment,action,input,state,next_attempt_at,created_at,updated_at)
             VALUES ('call-stale','app','hook.send','{}','pending',0,0,0)",
            [],
        )
        .unwrap();
        drop(db);
        let job = claim(&root, "app").unwrap().unwrap();
        let success = Attempt {
            method: Some("POST".into()),
            url: Some("https://example.test".into()),
            status: Some(200),
            ..Default::default()
        };
        let stale = Claimed { attempts: job.attempts - 1, ..job };
        finish(&root, &stale, &success, None).unwrap();
        let db = app_connection(&root, "app").unwrap();
        let state: String =
            db.query_row("SELECT state FROM __konae_calls WHERE id='call-stale'", [], |row| row.get(0)).unwrap();
        assert_eq!(state, "pending", "an old attempt cannot complete a job claimed by another attempt");
        let installation = AppState::for_test(&root);
        let blocked = crate::modules::prepare_transfer(&installation, "app").unwrap_err();
        assert!(blocked.to_string().contains("Call call-stale has an in-flight attempt"), "{blocked}");
        db.execute("UPDATE __konae_calls SET leased_until = 0 WHERE id = 'call-stale'", []).unwrap();
        crate::modules::prepare_transfer(&installation, "app").unwrap();
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }

    async fn publish(state: &AppState, actions: Value, schema: &str) -> Result<Deployment, String> {
        publish_as(state, "caller", actions, schema).await
    }

    async fn publish_as(state: &AppState, id: &str, actions: Value, schema: &str) -> Result<Deployment, String> {
        publish_named(state, id, id, id, actions, schema).await
    }

    async fn publish_named(
        state: &AppState,
        id: &str,
        name: &str,
        slug: &str,
        actions: Value,
        schema: &str,
    ) -> Result<Deployment, String> {
        let body = json!({
            "project": {"id": id, "name": name, "slug": slug, "manifest": {},
                "files": {"actions.json": actions.to_string(), "schema.sql": schema}},
            "visibility": "public",
            "artifact": {"version": 1, "entrypoint": "index.html", "files": {"index.html": "<p>app</p>"}}
        });
        let response = deploy(state, body.to_string().as_bytes()).await;
        if response.status() != StatusCode::OK {
            let bytes = axum::body::to_bytes(response.into_body(), 100_000).await.unwrap();
            return Err(serde_json::from_slice::<Value>(&bytes).unwrap()["error"].as_str().unwrap_or("").to_owned());
        }
        state
            .deployments
            .read()
            .await
            .values()
            .find(|deployment| deployment.project_id == id)
            .cloned()
            .ok_or_else(|| "Published Deployment was not loaded.".to_owned())
    }

    fn call_action(url: &str) -> Value {
        json!({"version": 1, "actions": {
            "hook.send": {"kind": "call", "access": "anonymous", "method": "POST", "url": url, "bindings": [],
                "then": {"action": "hook.logged", "inputs": {"status": "/status", "error": "/error"}}},
            "hook.logged": {"kind": "mutation", "access": "anonymous", "statement": "INSERT INTO log (status, error) VALUES (?1, ?2)",
                "bindings": [{"source": "input", "key": "status", "type": "number", "nullable": true},
                             {"source": "input", "key": "error", "type": "string", "nullable": true}]}
        }})
    }

    fn captured_headers(request: &[u8]) -> (std::collections::HashMap<String, String>, Vec<u8>) {
        let text = String::from_utf8_lossy(request);
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let headers = head
            .lines()
            .skip(1)
            .filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                Some((name.to_ascii_lowercase(), value.trim().to_owned()))
            })
            .collect();
        (headers, body.as_bytes().to_vec())
    }

    async fn verify_captured_signature(root: &Path, signature: &str, body: &[u8]) {
        let db = crate::http::secrets_store(root, "caller").unwrap();
        let request = crate::http::SignedRequest { method: "POST", path: "/hook", query: "", body };
        let result =
            crate::http::verify_signature(&db, &request, "synthetic-call-secret", Some(signature), now_ms() / 1000)
                .unwrap();
        assert_eq!(result, crate::http::SignatureCheck::Valid);
    }

    #[tokio::test]
    async fn pending_outbox_trace_context_retries_deliver_signed_requests_with_fresh_children() {
        let (state, root) = editor_apps_state("konae-call-trace").await;
        std::fs::create_dir_all(&root).unwrap();
        let parent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let action_json = json!({"version":1,"actions":{
            "hook.send":{"kind":"call","access":"anonymous","method":"POST","url":"https://hooks.example.net/hook",
                "bindings":[{"source":"input","key":"message","type":"string"}],"body":{"message":"message"},
                "auth":{"secret":"hook_secret","header":"X-Signature"}}
        }});
        let secrets = crate::http::secrets_store(&root, "caller").unwrap();
        crate::http::secrets_call(
            &secrets,
            "caller",
            None,
            "secret_set",
            &json!({"name":"hook_secret","value":"synthetic-call-secret","use":"call"}),
        )
        .unwrap();
        let deployment =
            publish(&state, action_json.clone(), "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);")
                .await
                .unwrap();
        let action_program: ActionProgram = serde_json::from_str(&deployment.actions).unwrap();
        let call = declaration("hook.send", &action_program.actions["hook.send"]).unwrap();
        let url = url::Url::parse("http://hooks.example.net/hook").unwrap();
        let body = br#"{"message":"synthetic"}"#;
        let db = app_connection(&root, &deployment.id).unwrap();
        db.execute(
            "INSERT INTO __konae_calls (id, deployment, action, input, state, next_attempt_at, traceparent, created_at, updated_at) VALUES ('pending', 'caller', 'hook.send', '{\"message\":\"synthetic\"}', 'pending', 0, ?1, 1, 1)",
            [parent],
        ).unwrap();
        drop(db);
        let first = claim(&root, &deployment.id).unwrap().unwrap();
        assert_eq!(first.traceparent.as_deref(), Some(parent));
        let (address, request) =
            server(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n".to_vec(), Duration::ZERO).await;
        let first_answer = send_to_target(
            &state,
            &deployment,
            &call,
            &url,
            body,
            &[],
            first.traceparent.as_deref(),
            Target::Outside(address),
        )
        .await
        .unwrap();
        assert_eq!(first_answer.0, 503);
        let (first_headers, first_body) = captured_headers(&request.await.unwrap());
        assert_eq!(first_body, body);
        verify_captured_signature(&root, &first_headers["x-signature"], &first_body).await;
        let first_attempt = first_headers["traceparent"].clone();
        assert_eq!(
            crate::functions::trace::traceparent_id(&first_attempt),
            crate::functions::trace::traceparent_id(parent)
        );
        release(&root, &first, FIRST_BACKOFF_MS, true, &Attempt { status: Some(503), ..Default::default() }).unwrap();
        app_connection(&root, &deployment.id)
            .unwrap()
            .execute("UPDATE __konae_calls SET next_attempt_at = 0 WHERE id = 'pending'", [])
            .unwrap();
        let retry = claim(&root, &deployment.id).unwrap().unwrap();
        assert_eq!(retry.traceparent, first.traceparent);
        assert_eq!(retry.attempts, first.attempts + 1);
        let (address, request) =
            server(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}".to_vec(), Duration::ZERO).await;
        assert_eq!(
            send_to_target(
                &state,
                &deployment,
                &call,
                &url,
                body,
                &[],
                retry.traceparent.as_deref(),
                Target::Outside(address)
            )
            .await
            .unwrap(),
            (200, b"{}".to_vec())
        );
        let (retry_headers, retry_body) = captured_headers(&request.await.unwrap());
        verify_captured_signature(&root, &retry_headers["x-signature"], &retry_body).await;
        let retry_attempt = &retry_headers["traceparent"];
        assert_eq!(
            crate::functions::trace::traceparent_id(retry_attempt),
            crate::functions::trace::traceparent_id(parent)
        );
        assert_ne!(&first_attempt[36..52], &retry_attempt[36..52]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn declared_in_process_trace_context_route_receives_signed_payload_on_retries() {
        let (state, root) = editor_apps_state("konae-call-in-process-trace").await;
        let parent = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let receiver_actions = json!({"version":1,"actions":{
            "hook.receive":{"kind":"mutation","access":"anonymous","statement":"INSERT INTO received(message) VALUES (?1)",
                "bindings":[{"source":"input","key":"message","type":"string"}],
                "http":{"method":"POST","path":"/hooks/signed","signature":{"header":"X-Signature","secret":"hook_secret"},"callers":["signature"]}}
        }});
        let receiver_secrets = crate::http::secrets_store(&root, "receiver").unwrap();
        crate::http::secrets_call(
            &receiver_secrets,
            "receiver",
            None,
            "secret_set",
            &json!({"name":"hook_secret","value":"synthetic-call-secret","use":"route"}),
        )
        .unwrap();
        let receiver = publish_named(
            &state,
            "receiver",
            "Receiver",
            "receiver",
            receiver_actions,
            "CREATE TABLE IF NOT EXISTS received (message TEXT);",
        )
        .await
        .unwrap();
        let caller_actions = json!({"version":1,"actions":{
            "hook.send":{"kind":"call","access":"anonymous","method":"POST","url":"https://receiver.apps.example.org/hooks/signed",
                "bindings":[{"source":"input","key":"message","type":"string"}],"body":{"message":"message"},
                "auth":{"secret":"hook_secret","header":"X-Signature"}}
        }});
        let caller_secrets = crate::http::secrets_store(&root, "caller").unwrap();
        crate::http::secrets_call(
            &caller_secrets,
            "caller",
            None,
            "secret_set",
            &json!({"name":"hook_secret","value":"synthetic-call-secret","use":"call"}),
        )
        .unwrap();
        let caller =
            publish(&state, caller_actions.clone(), "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);")
                .await
                .unwrap();
        let action_program: ActionProgram = serde_json::from_str(&caller.actions).unwrap();
        let call = declaration("hook.send", &action_program.actions["hook.send"]).unwrap();
        let url = call.url.clone();
        let body = br#"{"message":"synthetic"}"#;
        TEST_IN_PROCESS_TRACEPARENTS.get_or_init(Default::default).lock().unwrap().clear();
        for _ in 0..2 {
            let answer = send_to_target(
                &state,
                &caller,
                &call,
                &url,
                body,
                &[],
                Some(parent),
                Target::App(Box::new(receiver.clone())),
            )
            .await
            .unwrap();
            assert_eq!(answer.0, 200);
        }
        assert_eq!(
            send_to_target(&state, &caller, &call, &url, body, &[], None, Target::App(Box::new(receiver.clone())))
                .await
                .unwrap()
                .0,
            200
        );
        let observed = TEST_IN_PROCESS_TRACEPARENTS.get_or_init(Default::default).lock().unwrap().clone();
        assert_eq!(observed.len(), 2);
        assert!(
            observed.iter().all(|header| crate::functions::trace::traceparent_id(header)
                == crate::functions::trace::traceparent_id(parent))
        );
        assert_ne!(&observed[0][36..52], &observed[1][36..52]);
        let db = Connection::open(crate::layout::database(&root, &receiver.id)).unwrap();
        let received =
            db.query_row("SELECT group_concat(message, ',') FROM received", [], |row| row.get::<_, String>(0)).unwrap();
        assert_eq!(received, "synthetic,synthetic,synthetic");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn a_call_that_keeps_failing_retries_with_backoff_then_fails_and_runs_its_then_once() {
        let (state, root) = editor_apps_state("konae-calls-retry").await;
        // .invalid never resolves (RFC 2606), so every attempt fails DNS, which retries.
        let app = publish(
            &state,
            call_action("https://hooks.invalid/send"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();
        let queued = enqueue(&state, &app, "hook.send", &json!({})).await;
        assert_eq!(queued.status(), StatusCode::OK);
        let row = |root: &Path| {
            connection(root)
                .unwrap()
                .query_row(
                    "SELECT state, attempts, error, next_attempt_at - updated_at FROM __konae_calls",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, i64>(3)?,
                        ))
                    },
                )
                .unwrap()
        };
        let logged = |root: &Path| -> Vec<(Option<i64>, Option<String>)> {
            let db = Connection::open(crate::layout::database(root, &app.id)).unwrap();
            let mut query = db.prepare("SELECT status, error FROM log").unwrap();
            query
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        for attempt in 1..MAX_ATTEMPTS {
            assert_eq!(run_once(&state).await.unwrap(), 1);
            let (state_name, attempts, error, wait) = row(&root);
            assert_eq!((state_name.as_str(), attempts, error.as_deref()), ("pending", attempt, Some("dns-failed")));
            assert_eq!(
                wait,
                FIRST_BACKOFF_MS << (attempt - 1),
                "attempt {attempt} waits twice as long as the one before"
            );
            assert!(logged(&root).is_empty(), "the then mutation waits for the last attempt");
            // Not due yet: a pass leaves it alone.
            assert_eq!(run_once(&state).await.unwrap(), 0);
            connection(&root).unwrap().execute("UPDATE __konae_calls SET next_attempt_at = 0", []).unwrap();
        }
        assert_eq!(run_once(&state).await.unwrap(), 1);
        assert_eq!(row(&root).0, "failed");
        assert_eq!(row(&root).1, MAX_ATTEMPTS);
        assert_eq!(logged(&root), vec![(None, Some("dns-failed".to_owned()))]);
        assert_eq!(run_once(&state).await.unwrap(), 0, "a finished call is never sent again");
        let outbox = read_outbox(&root, &app.id, i64::MAX).unwrap();
        assert_eq!(outbox["calls"][0]["then"], json!({"action": "hook.logged", "state": "done", "message": null}));

        // A paused app keeps its call waiting, uncounted.
        crate::maintenance::pause_for_test(&root, &app.id, true);
        assert_eq!(enqueue(&state, &app, "hook.send", &json!({})).await.status(), StatusCode::OK);
        assert_eq!(run_once(&state).await.unwrap(), 1);
        let waiting = connection(&root)
            .unwrap()
            .query_row("SELECT state, attempts FROM __konae_calls ORDER BY rowid DESC LIMIT 1", [], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .unwrap();
        assert_eq!(waiting, ("pending".to_owned(), 0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_continuation_without_a_free_sql_slot_stays_pending() {
        let (mut state, root) = editor_apps_state("konae-calls-busy").await;
        let app = publish(
            &state,
            call_action("https://hooks.invalid/send"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();
        assert_eq!(enqueue(&state, &app, "hook.send", &json!({})).await.status(), StatusCode::OK);
        let (call_id, revision): (String, String) = connection(&root)
            .unwrap()
            .query_row("SELECT id, release FROM __konae_calls", [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        let leased_until = now() + LEASE_MS;
        connection(&root)
            .unwrap()
            .execute(
                "UPDATE __konae_calls SET state='delivered', attempts=1, then_state='processing', leased_until=?1",
                [leased_until],
            )
            .unwrap();
        state.guards = Arc::new(crate::limits::Guards::new(Vec::new()).with_statement_wait(Duration::from_millis(5)));
        let program: ActionProgram = serde_json::from_value(call_action("https://hooks.invalid/send")).unwrap();
        let then = Then { action: "hook.logged".into(), inputs: Vec::new() };
        let input = json!({});
        let attempt = Attempt::default();
        let continuation = async || {
            run_then(
                &state,
                &app,
                &program.actions[&then.action],
                &then,
                &input,
                &attempt,
                ThenAttempt { call_id: &call_id, release: &revision, number: 1, leased_until },
            )
            .await
        };
        let outcome = || {
            connection(&root)
                .unwrap()
                .query_row("SELECT then_state FROM __konae_calls", [], |row| row.get::<_, String>(0))
                .unwrap()
        };
        let mut slots = Vec::new();
        while let Ok(slot) = state.guards.statement_permit(&app.id).await {
            slots.push(slot);
        }
        assert!(continuation().await.is_err());
        assert_eq!(outcome(), "processing");
        drop(slots);
        continuation().await.unwrap();
        assert_eq!(outcome(), "done");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn accepted_calls_keep_their_declaration_when_calls_is_turned_off() {
        let (state, root) = editor_apps_state("konae-calls-module-off").await;
        let mut app = publish(
            &state,
            call_action("https://hooks.invalid/send"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();
        assert_eq!(enqueue(&state, &app, "hook.send", &json!({})).await.status(), StatusCode::OK);
        assert_eq!(run_once(&state).await.unwrap(), 1, "the first failed send remains in the outbox for retry");
        connection(&root).unwrap().execute("UPDATE __konae_calls SET next_attempt_at = 0", []).unwrap();
        app.modules.get_mut("calls").unwrap()["on"] = json!(false);
        state.deployments.write().await.insert(app.hostname.clone(), app.clone());
        assert_eq!(
            enqueue(&state, &app, "hook.send", &json!({})).await.status(),
            StatusCode::BAD_REQUEST,
            "new calls refuse before entering the outbox"
        );
        assert_eq!(run_once(&state).await.unwrap(), 1, "the accepted call still uses its saved declaration");
        let (state_name, error, attempts): (String, Option<String>, i64) = connection(&root)
            .unwrap()
            .query_row("SELECT state, error, attempts FROM __konae_calls", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
        assert_eq!((state_name.as_str(), error.as_deref(), attempts), ("pending", Some("dns-failed"), 2));
        let (call_id, revision): (String, String) = connection(&root)
            .unwrap()
            .query_row("SELECT id, release FROM __konae_calls", [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        let leased_until = now() + LEASE_MS;
        connection(&root)
            .unwrap()
            .execute(
                "UPDATE __konae_calls SET state='delivered', then_state='processing', leased_until=?1 WHERE id=?2",
                rusqlite::params![leased_until, call_id],
            )
            .unwrap();
        let program: ActionProgram = serde_json::from_value(call_action("https://hooks.invalid/send")).unwrap();
        let then = Then { action: "hook.logged".into(), inputs: Vec::new() };
        run_then(
            &state,
            &app,
            &program.actions[&then.action],
            &then,
            &json!({}),
            &Attempt::default(),
            ThenAttempt { call_id: &call_id, release: &revision, number: attempts, leased_until },
        )
        .await
        .unwrap();
        let saved: (String, Option<String>) = connection(&root)
            .unwrap()
            .query_row("SELECT then_state, then_message FROM __konae_calls WHERE id=?1", [&call_id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(saved.0, "failed");
        assert_eq!(
            saved.1.as_deref(),
            Some(
                "Module calls is off. Turn it on with module_set or in Settings > Features for a published app, or in the folder's konae.json for a local run."
            )
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn test_calls_are_captured_across_restart_and_replies_run_then_once() {
        let (mut state, root) = editor_apps_state("konae-captured-calls").await;
        state.execution_mode = crate::execution::ExecutionMode::Test;
        let actions = json!({"version": 1, "actions": {
            "hook.send": {"kind": "call", "access": "anonymous", "method": "POST", "url": "https://hooks.invalid/send?token=private",
                "bindings": [{"source":"input","key":"password","type":"string"}, {"source":"input","key":"message","type":"string"}],
                "body": {"password":"password", "message":"message"},
                "then": {"action":"hook.logged", "inputs":{"status":"/status", "error":"/error", "ok":"/ok"}}},
            "hook.logged": {"kind":"mutation", "access":"anonymous", "statement":"INSERT INTO log (status, error, ok) VALUES (?1, ?2, ?3)",
                "bindings":[{"source":"input","key":"status","type":"number","nullable":true}, {"source":"input","key":"error","type":"string","nullable":true}, {"source":"input","key":"ok","type":"boolean"}],
                "notify":{"to":"owner","subject":"Call completed","body":"The continuation committed."}}
        }});
        let app = publish(&state, actions, "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT, ok INTEGER);")
            .await
            .unwrap();
        enqueue(&state, &app, "hook.send", &json!({"password":"owner-secret", "message":"hello"})).await;
        assert_eq!(run_once(&state).await.unwrap(), 1);
        let request = list_captured_requests(&state).await.unwrap().remove(0);
        let call_id = request["callId"].as_str().unwrap().to_owned();
        assert_eq!(request["url"], "https://hooks.invalid/send?token=%5Bredacted%5D");
        assert_eq!(request["body"], json!({"message":"hello","password":"[redacted]"}));
        assert_eq!(request["input"]["password"], "[redacted]");
        let readback = list_test_calls_for_app(&state, &app.id).await.unwrap().remove(0);
        assert_eq!(readback["input"], request["input"]);
        assert_eq!(readback["deployment"], app.id);
        assert!(readback["awaitingAt"].is_i64());
        assert_eq!(
            connection(&root)
                .unwrap()
                .query_row("SELECT attempts, error FROM __konae_calls WHERE id = ?1", [&call_id], |row| Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?
                )))
                .unwrap(),
            (0, "awaiting-response".into())
        );

        // A restarted live worker must not drain a job captured in test mode.
        let mut restarted = test_state(&root, "https://editor.example.org");
        restarted.deployments.write().await.insert(app.hostname.clone(), app.clone());
        assert_eq!(run_once(&restarted).await.unwrap(), 0);
        assert!(list_captured_requests(&restarted).await.is_err());
        assert!(
            submit_synthetic_response(
                &restarted,
                &app.id,
                &call_id,
                1,
                SyntheticOutcome::Http { status: 200, body: Vec::new() }
            )
            .await
            .is_err()
        );

        // Retry classification and backoff stay the same as a delivered call.
        restarted.execution_mode = crate::execution::ExecutionMode::Test;
        assert_eq!(
            submit_synthetic_response(
                &restarted,
                "another-app",
                &call_id,
                1,
                SyntheticOutcome::Http { status: 200, body: Vec::new() }
            )
            .await
            .unwrap(),
            SyntheticSubmission::Unchanged
        );
        assert_eq!(
            submit_synthetic_response(
                &restarted,
                &app.id,
                &call_id,
                1,
                SyntheticOutcome::Http { status: 503, body: b"busy".to_vec() }
            )
            .await
            .unwrap(),
            SyntheticSubmission::Accepted
        );
        let (attempts, error, state_name): (i64, Option<String>, String) = connection(&root)
            .unwrap()
            .query_row("SELECT attempts, error, state FROM __konae_calls WHERE id = ?1", [&call_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
        assert_eq!((attempts, error, state_name.as_str()), (1, None, "pending"));
        let retry_state = list_test_calls_for_app(&restarted, &app.id).await.unwrap().remove(0);
        assert!(retry_state["awaitingAt"].is_null());
        let wait = retry_state["nextAttemptAt"].as_i64().unwrap() - now();
        assert!((FIRST_BACKOFF_MS - 1000..=FIRST_BACKOFF_MS).contains(&wait));
        assert_eq!(retry_state["responseNumber"], 2);
        connection(&root)
            .unwrap()
            .execute("UPDATE __konae_calls SET next_attempt_at = 0 WHERE id = ?1", [&call_id])
            .unwrap();
        assert_eq!(run_once(&restarted).await.unwrap(), 1);
        assert_eq!(list_captured_requests(&restarted).await.unwrap().len(), 1);
        connection(&root).unwrap().execute(
            "UPDATE __konae_calls SET state='delivered', status=200, error=NULL, answer='{\"ok\":true}', response_body=?1,
               then_action='hook.logged', then_state='processing', leased_until=NULL WHERE id=?2 AND state='pending' AND error='awaiting-response'",
            rusqlite::params![br#"{"ok":true}"#.as_slice(), call_id],
        ).unwrap();
        assert_eq!(
            run_once(&restarted).await.unwrap(),
            0,
            "a restarted worker resumes the stored provider response without capturing another request"
        );
        assert_eq!(
            submit_synthetic_response(
                &restarted,
                &app.id,
                &call_id,
                2,
                SyntheticOutcome::Http { status: 200, body: br#"{"ok":true}"#.to_vec() }
            )
            .await
            .unwrap(),
            SyntheticSubmission::Unchanged
        );
        assert_eq!(
            submit_synthetic_response(
                &restarted,
                &app.id,
                &call_id,
                1,
                SyntheticOutcome::Http { status: 200, body: br#"{"ok":true}"#.to_vec() }
            )
            .await
            .unwrap(),
            SyntheticSubmission::Unchanged
        );
        assert_eq!(
            submit_synthetic_response(
                &restarted,
                &app.id,
                &call_id,
                2,
                SyntheticOutcome::Http { status: 200, body: br#"{"ok":true}"#.to_vec() }
            )
            .await
            .unwrap(),
            SyntheticSubmission::Unchanged
        );
        let logged: Vec<(Option<i64>, Option<String>, bool)> = {
            let db = Connection::open(crate::layout::database(&root, &app.id)).unwrap();
            let mut query = db.prepare("SELECT status, error, ok FROM log").unwrap();
            query
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, i64>(2)? != 0)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        assert_eq!(logged, vec![(Some(200), None, true)]);
        let app_db = app_connection(&root, &app.id).unwrap();
        let pending_notify: i64 = app_db
            .query_row("SELECT COUNT(*) FROM __konae_notify_intents WHERE state='pending'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(pending_notify, 1, "the continuation commits its notice intent with the log row");
        assert!(list_captured_requests(&restarted).await.unwrap().is_empty());
        let mut after_restart = test_state(&root, "https://editor.example.org");
        after_restart.execution_mode = crate::execution::ExecutionMode::Test;
        after_restart.deployments.write().await.insert(app.hostname.clone(), app.clone());
        assert_eq!(run_once(&after_restart).await.unwrap(), 0);
        let recovered: i64 = app_db.query_row("SELECT COUNT(*) FROM log", [], |row| row.get(0)).unwrap();
        assert_eq!(recovered, 1, "restart must not replay an ambiguous committed continuation");
        let state_name: String =
            app_db.query_row("SELECT then_state FROM __konae_calls WHERE id=?1", [&call_id], |row| row.get(0)).unwrap();
        assert_eq!(state_name, "done");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn call_continuations_keep_guard_and_sql_failures_out_of_the_commit() {
        for (case, statement, guard, drop_table, expected_state) in [
            ("guard", "UPDATE counter SET value=value+1 WHERE id=999", Some("No counter."), false, "refused"),
            ("sql", "UPDATE counter SET value=value+1 WHERE id=1", None, true, "failed"),
        ] {
            let (mut state, root) = editor_apps_state(&format!("konae-call-atomic-{case}")).await;
            state.execution_mode = crate::execution::ExecutionMode::Test;
            let mut continuation = json!({"kind":"mutation","access":"anonymous","statement":statement,"bindings":[],
                "notify":{"to":"owner","subject":"Call result","body":"A continuation ran."}});
            if let Some(guard) = guard {
                continuation["guard"] = json!(guard);
            }
            let actions = json!({"version":1,"actions":{
                "hook.send":{"kind":"call","access":"anonymous","method":"POST","url":"https://hooks.invalid/send","bindings":[],
                    "then":{"action":"hook.logged","inputs":{}}},
                "hook.logged":continuation }});
            let app = publish(
                &state,
                actions,
                "CREATE TABLE IF NOT EXISTS counter (id INTEGER PRIMARY KEY, value INTEGER NOT NULL);",
            )
            .await
            .unwrap();
            enqueue(&state, &app, "hook.send", &json!({})).await;
            assert_eq!(run_once(&state).await.unwrap(), 1);
            let request = list_captured_requests(&state).await.unwrap().remove(0);
            let call_id = request["callId"].as_str().unwrap();
            if drop_table {
                Connection::open(crate::layout::database(&root, &app.id))
                    .unwrap()
                    .execute("DROP TABLE counter", [])
                    .unwrap();
            }
            assert_eq!(
                submit_synthetic_response(
                    &state,
                    &app.id,
                    call_id,
                    1,
                    SyntheticOutcome::Http { status: 200, body: Vec::new() }
                )
                .await
                .unwrap(),
                SyntheticSubmission::Accepted
            );
            let db = Connection::open(crate::layout::database(&root, &app.id)).unwrap();
            let then_state: String =
                db.query_row("SELECT then_state FROM __konae_calls WHERE id=?1", [call_id], |row| row.get(0)).unwrap();
            assert_eq!(then_state, expected_state);
            let has_intents: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='__konae_notify_intents')",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            let intents: i64 = if has_intents {
                db.query_row("SELECT COUNT(*) FROM __konae_notify_intents", [], |row| row.get(0)).unwrap()
            } else {
                0
            };
            assert_eq!(intents, 0, "a refused or failed continuation commits no notify intention");
            if !drop_table {
                let count: i64 = db.query_row("SELECT COUNT(*) FROM counter", [], |row| row.get(0)).unwrap();
                assert_eq!(count, 0);
            }
            drop(db);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[tokio::test]
    async fn accepted_call_survives_a_new_release_and_export_import() {
        let (state, root) = editor_apps_state("konae-call-portable").await;
        let receiver_actions = json!({"version":1,"actions":{
            "receiver.accept":{"kind":"mutation","access":"anonymous","statement":"INSERT INTO received (message) VALUES (?1)",
                "bindings":[{"source":"input","key":"message","type":"string"}],
                "http":{"method":"POST","path":"/receive"}}
        }});
        let receiver =
            publish_as(&state, "receiver", receiver_actions, "CREATE TABLE IF NOT EXISTS received (message TEXT);")
                .await
                .unwrap();
        let accepted = json!({"version":1,"actions":{
            "hook.send":{"kind":"call","access":"anonymous","method":"POST","url":format!("https://{}/receive", receiver.hostname),
                "bindings":[{"source":"input","key":"message","type":"string"}],"body":{"message":"message"},
                "auth":{"key":"receiver_credential"},
                "then":{"action":"hook.logged","inputs":{"status":"/status","error":"/error"}}},
            "hook.logged":{"kind":"mutation","access":"anonymous","statement":"INSERT INTO log (status, error) VALUES (?1, ?2)",
                "bindings":[{"source":"input","key":"status","type":"number","nullable":true},{"source":"input","key":"error","type":"string","nullable":true}]}
        }});
        let secrets = crate::http::secrets_store(&root, "caller").unwrap();
        secrets.execute("INSERT INTO secrets(name,value,updated_at,use) VALUES ('receiver_credential','credential-value-never-exported',0,'call')", []).unwrap();
        drop(secrets);
        let app_a =
            publish(&state, accepted, "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);").await.unwrap();
        let response = enqueue(&state, &app_a, "hook.send", &json!({"message":"from A"})).await;
        let call_id = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let call_id =
            serde_json::from_slice::<Value>(&call_id).unwrap()["result"]["callId"].as_str().unwrap().to_owned();
        let app_b = publish(
            &state,
            call_action("https://hooks.invalid/b"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();
        assert_ne!(app_a.artifact_version, app_b.artifact_version);

        let export = root.join("portable-export");
        let source_data = crate::layout::data(&root, &app_b.id);
        let store: std::sync::Arc<dyn crate::file_store::FileStore> =
            std::sync::Arc::new(crate::file_store::LocalFolder::new(&root));
        let blobs = crate::file_store::BlockingFiles::new(store, &app_b.id);
        crate::package::snapshot(&source_data, &export.join("data"), &blobs, &app_b.modules).unwrap();
        let destination = publish_as(
            &state,
            "receiving_app",
            call_action("https://hooks.invalid/b"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();
        let secrets = crate::http::secrets_store(&root, &destination.id).unwrap();
        secrets.execute("INSERT INTO secrets(name,value,updated_at,use) VALUES ('receiver_credential','destination-fixture-credential',0,'call')", []).unwrap();
        drop(secrets);
        let target = crate::import::Target::live(&state, &destination).unwrap();
        let imported = crate::import::import_folder(&state, &destination, &export, &target, None).await.unwrap();
        assert!(matches!(imported, crate::import::Outcome::Imported { .. }));
        assert_eq!(read_outbox(&root, &destination.id, i64::MAX).unwrap()["calls"][0]["callId"], call_id);
        assert_eq!(run_app_once(&state, &destination.id).await.unwrap(), 1);
        let receiver_db = Connection::open(crate::layout::database(&root, &receiver.id)).unwrap();
        let message: String = receiver_db.query_row("SELECT message FROM received", [], |row| row.get(0)).unwrap();
        assert_eq!(message, "from A", "the post-import delivery used the body saved by release A");
        let db = Connection::open(crate::layout::database(&root, &destination.id)).unwrap();
        let (status, method, url, release): (Option<i64>, String, String, String) = db
            .query_row("SELECT status, method, url, release FROM __konae_calls WHERE id=?1", [&call_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap();
        assert_eq!(status, Some(200), "the continuation accepted with release A ran after import under release B");
        assert_eq!(method, "POST");
        assert_eq!(url, format!("https://{}/receive", receiver.hostname));
        assert_eq!(release, app_a.artifact_version);
        let completed = read_outbox(&root, &destination.id, i64::MAX).unwrap();
        assert_eq!(completed["calls"][0]["then"]["state"], "done");
        let rows: Vec<(i64, Option<String>)> = db
            .prepare("SELECT status, error FROM log")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows, vec![(200, None)]);
        let declaration: String =
            db.query_row("SELECT declaration FROM __konae_calls WHERE id=?1", [&call_id], |row| row.get(0)).unwrap();
        assert!(declaration.contains(&receiver.hostname));
        assert!(declaration.contains("receiver_credential"));
        assert!(!declaration.contains("credential-value-never-exported"));
        assert!(!declaration.contains("owner-secret"));
        let original = read_outbox(&root, &app_b.id, i64::MAX).unwrap();
        assert_eq!(original["calls"][0]["state"], "pending");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn legacy_installation_jobs_move_once_into_the_app_database() {
        let (mut state, root) = editor_apps_state("konae-call-migration").await;
        state.execution_mode = crate::execution::ExecutionMode::Test;
        let app = publish(
            &state,
            call_action("https://hooks.invalid/legacy"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();
        let legacy = legacy_connection(&root).unwrap();
        legacy.execute(
            "INSERT INTO calls (id,deployment,action,input,state,next_attempt_at,execution_mode,created_at,updated_at)
             VALUES ('call_legacy','caller','hook.send','{}','pending',0,'test',1,1)", [],
        ).unwrap();
        drop(legacy);

        assert_eq!(
            run_once(&state).await.unwrap(),
            0,
            "ordinary worker startup leaves legacy rows untouched until preflighted migration"
        );
        let legacy = Connection::open(root.join(CALLS_DATABASE)).unwrap();
        assert_eq!(
            legacy
                .query_row("SELECT count(*) FROM calls WHERE id='call_legacy'", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        drop(legacy);
        migrate_legacy_calls_explicit(&root, &app).unwrap();
        assert_eq!(run_once(&state).await.unwrap(), 1);
        let captured = list_captured_requests_for_app(&state, &app.id).await.unwrap();
        assert_eq!(captured[0]["callId"], "call_legacy");
        assert_eq!(captured[0]["url"], "https://hooks.invalid/legacy");
        let legacy = Connection::open(root.join(CALLS_DATABASE)).unwrap();
        assert_eq!(
            legacy
                .query_row("SELECT COUNT(*) FROM calls WHERE id='call_legacy'", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        let app_db = Connection::open(crate::layout::database(&root, &app.id)).unwrap();
        assert_eq!(
            app_db
                .query_row("SELECT COUNT(*) FROM __konae_calls WHERE id='call_legacy'", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn migration_refuses_a_pending_call_without_its_accepted_declaration() {
        let (state, root) = editor_apps_state("konae-call-migration-preflight").await;
        let app = publish(
            &state,
            call_action("https://hooks.invalid/current"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();
        let legacy = legacy_connection(&root).unwrap();
        legacy
            .execute(
                "INSERT INTO calls (id,deployment,action,input,state,next_attempt_at,created_at,updated_at)
             VALUES ('call_old_release','caller','hook.removed','{}','pending',0,1,1)",
                [],
            )
            .unwrap();
        drop(legacy);

        let report = crate::installation::queue_migration::preflight(&root, std::slice::from_ref(&app)).unwrap();
        assert_eq!(report.affected_apps, vec!["caller"]);
        assert!(
            report
                .blockers
                .iter()
                .any(|blocker| blocker.contains("accepted declaration is missing")
                    && blocker.contains("previous release")),
            "{:?}",
            report.blockers
        );
        let legacy = Connection::open(root.join(CALLS_DATABASE)).unwrap();
        assert_eq!(
            legacy
                .query_row("SELECT count(*) FROM calls WHERE id='call_old_release'", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn queue_migration_resumes_without_duplicates_and_rolls_back_from_backup() {
        let (mut state, root) = editor_apps_state("konae-queue-migration").await;
        state.execution_mode = crate::execution::ExecutionMode::Test;
        let app = publish(
            &state,
            call_action("https://hooks.invalid/migrate"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();
        let legacy = legacy_connection(&root).unwrap();
        for id in ["call_first", "call_second"] {
            legacy.execute(
                "INSERT INTO calls (id,deployment,action,input,state,next_attempt_at,execution_mode,created_at,updated_at)
                 VALUES (?1,'caller','hook.send','{}','pending',0,'test',1,1)", [id],
            ).unwrap();
        }
        legacy.execute(
            "INSERT INTO calls (id,deployment,action,input,state,attempts,next_attempt_at,method,url,status,error,answer,then_state,execution_mode,response_body,created_at,updated_at)
             VALUES ('call_terminal','caller','hook.send','{\"note\":\"carry\"}','failed',4,0,'POST','https://hooks.invalid/old',502,'network','old answer','interrupted','test',X'6f6c64',2,3)", [],
        ).unwrap();
        drop(legacy);
        assert!(
            !crate::installation::queue_migration::preflight(&root, std::slice::from_ref(&app))
                .unwrap()
                .consumers_paused,
            "preflight reports that affected consumers still need pausing"
        );
        crate::maintenance::set(&root, &app.id, true).unwrap();
        let mail = Connection::open(root.join(crate::mail::MAIL_DATABASE)).unwrap();
        crate::mail::install(&mail).unwrap();
        mail.execute("INSERT INTO jobs(id,purpose,recipient,scope,app_name,token_hash,link_expires_at,state,next_attempt_at,created_at,updated_at)
            VALUES ('mail_keep','notify','reader@example.invalid','deployment:caller','Caller','hash',0,'pending',1,1,1)", []).unwrap();
        drop(mail);
        std::fs::write(root.join("preserved.marker"), b"leave this file untouched").unwrap();

        let app_db = app_connection(&root, &app.id).unwrap();
        app_db.execute_batch("CREATE TRIGGER fail_second BEFORE INSERT ON __konae_calls WHEN NEW.id='call_second' BEGIN SELECT RAISE(ABORT,'simulated interruption'); END;").unwrap();
        drop(app_db);
        assert!(crate::installation::queue_migration::migrate(&root, std::slice::from_ref(&app)).is_err());
        let backup_root = root.join(".konae-queue-migration");
        let interrupted_backup = std::fs::read_dir(&backup_root).unwrap().next().unwrap().unwrap().path();
        let legacy = Connection::open(root.join(CALLS_DATABASE)).unwrap();
        assert_eq!(legacy.query_row("SELECT count(*) FROM calls", [], |row| row.get::<_, i64>(0)).unwrap(), 2);
        drop(legacy);
        let app_db = Connection::open(crate::layout::database(&root, &app.id)).unwrap();
        app_db.execute_batch("DROP TRIGGER fail_second;").unwrap();
        drop(app_db);

        let resumed = crate::installation::queue_migration::migrate(&root, std::slice::from_ref(&app)).unwrap();
        assert_eq!(resumed.calls_rows, 2);
        let report_again = crate::installation::queue_migration::migrate(&root, std::slice::from_ref(&app)).unwrap();
        assert_eq!(report_again.calls_rows, 0, "a second migration sees no legacy source rows");
        let app_db = Connection::open(crate::layout::database(&root, &app.id)).unwrap();
        assert_eq!(
            app_db
                .query_row(
                    "SELECT count(*) FROM __konae_calls WHERE id IN ('call_first','call_second','call_terminal')",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            3
        );
        let terminal: (String, Option<String>, Option<String>, i64) = app_db
            .query_row(
                "SELECT state,error,then_state,attempts FROM __konae_calls WHERE id='call_terminal'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(terminal, ("failed".to_owned(), Some("network".to_owned()), Some("interrupted".to_owned()), 4));
        #[derive(Debug, PartialEq)]
        struct StoredCallContent {
            input: String,
            method: Option<String>,
            url: Option<String>,
            status: Option<i64>,
            answer: Option<String>,
            response_body: Option<Vec<u8>>,
        }
        let content = app_db
            .query_row(
                "SELECT input,method,url,status,answer,response_body FROM __konae_calls WHERE id='call_terminal'",
                [],
                |row| {
                    Ok(StoredCallContent {
                        input: row.get(0)?,
                        method: row.get(1)?,
                        url: row.get(2)?,
                        status: row.get(3)?,
                        answer: row.get(4)?,
                        response_body: row.get(5)?,
                    })
                },
            )
            .unwrap();
        assert_eq!(
            content,
            StoredCallContent {
                input: "{\"note\":\"carry\"}".into(),
                method: Some("POST".into()),
                url: Some("https://hooks.invalid/old".into()),
                status: Some(502),
                answer: Some("old answer".into()),
                response_body: Some(b"old".to_vec()),
            }
        );
        let legacy = Connection::open(root.join(CALLS_DATABASE)).unwrap();
        assert_eq!(legacy.query_row("SELECT count(*) FROM calls", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
        drop(legacy);
        let mail = Connection::open(root.join(crate::mail::MAIL_DATABASE)).unwrap();
        let recipient: String =
            mail.query_row("SELECT recipient FROM jobs WHERE id='mail_keep'", [], |row| row.get(0)).unwrap();
        assert_eq!(recipient, "reader@example.invalid");
        assert_eq!(std::fs::read(root.join("preserved.marker")).unwrap(), b"leave this file untouched");

        crate::installation::queue_migration::rollback(&root, &interrupted_backup).unwrap();
        let legacy = Connection::open(root.join(CALLS_DATABASE)).unwrap();
        assert_eq!(legacy.query_row("SELECT count(*) FROM calls", [], |row| row.get::<_, i64>(0)).unwrap(), 3);
        let restored_app = Connection::open(crate::layout::database(&root, &app.id)).unwrap();
        assert_eq!(
            restored_app
                .query_row(
                    "SELECT count(*) FROM __konae_calls WHERE id IN ('call_first','call_second','call_terminal')",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        drop(restored_app);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_failed_synthetic_reply_runs_then_with_failure_values() {
        let (mut state, root) = editor_apps_state("konae-failed-reply").await;
        state.execution_mode = crate::execution::ExecutionMode::Test;
        let app = publish(
            &state,
            call_action("https://hooks.invalid/send"),
            "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);",
        )
        .await
        .unwrap();
        enqueue(&state, &app, "hook.send", &json!({})).await;
        run_once(&state).await.unwrap();
        let call_id = list_captured_requests(&state).await.unwrap()[0]["callId"].as_str().unwrap().to_owned();
        submit_synthetic_response(
            &state,
            &app.id,
            &call_id,
            1,
            SyntheticOutcome::Http { status: 400, body: br#"{"message":"bad request"}"#.to_vec() },
        )
        .await
        .unwrap();
        submit_synthetic_response(
            &state,
            &app.id,
            &call_id,
            1,
            SyntheticOutcome::Http { status: 400, body: Vec::new() },
        )
        .await
        .unwrap();
        let row = connection(&root)
            .unwrap()
            .query_row("SELECT state, then_state, status FROM __konae_calls WHERE id = ?1", [&call_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, i64>(2)?))
            })
            .unwrap();
        assert_eq!(row, ("failed".into(), Some("done".into()), 400));
        let db = Connection::open(crate::layout::database(&root, &app.id)).unwrap();
        let logged: (Option<i64>, Option<String>) =
            db.query_row("SELECT status, error FROM log", [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        assert_eq!(logged.0, Some(400));
        assert_eq!(logged.1, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn local_reset_retires_unfinished_live_and_test_jobs_without_running_then() {
        let (mut state, root) = editor_apps_state("konae-reset-calls").await;
        let db = app_connection(&root, "app").unwrap();
        for (id, mode, status, then_state) in [
            ("live_pending", "live", "pending", "processing"),
            ("test_pending", "test", "pending", "processing"),
            ("done", "test", "delivered", "done"),
        ] {
            db.execute("INSERT INTO __konae_calls (id, deployment, action, input, state, execution_mode, next_attempt_at, then_action, then_state, created_at, updated_at) VALUES (?1, 'app', 'hook.send', '{}', ?2, ?3, 0, 'hook.logged', ?4, 1, 1)", rusqlite::params![id, status, mode, then_state]).unwrap();
        }
        assert!(retire_after_local_reset(&state, "app").await.is_err());
        state.execution_mode = crate::execution::ExecutionMode::Test;
        assert_eq!(retire_after_local_reset(&state, "app").await.unwrap(), 2);
        let db = app_connection(&root, "app").unwrap();
        let rows: Vec<(String, String, Option<String>)> = {
            let mut query = db.prepare("SELECT id, state, error FROM __konae_calls ORDER BY id").unwrap();
            query
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        assert_eq!(
            rows,
            vec![
                ("done".into(), "delivered".into(), None),
                ("live_pending".into(), "failed".into(), Some("local-reset".into())),
                ("test_pending".into(), "failed".into(), Some("local-reset".into())),
            ]
        );
        assert_eq!(
            db.query_row("SELECT then_state FROM __konae_calls WHERE id = 'test_pending'", [], |row| row
                .get::<_, Option<String>>(0))
                .unwrap(),
            Some("skipped".into())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn the_installation_rules_refuse_at_release_and_a_private_answer_refuses_at_run() {
        let (state, root) = editor_apps_state("konae-calls-installation-rules").await;
        let schema = "CREATE TABLE IF NOT EXISTS log (status INTEGER, error TEXT);";
        assert_eq!(
            publish(&state, call_action("https://editor.example.org/oauth2/x"), schema).await.err().unwrap(),
            "Action hook.send calls editor.example.org, the editor's host. A call reaches an app or an outside service, never the editor."
        );
        assert_eq!(
            publish(&state, call_action("http://api.example.com/send"), schema).await.err().unwrap(),
            "Action hook.send calls http://api.example.com, which is not an app of this installation. Use https."
        );
        let mut keyed = call_action("https://api.example.com/send");
        keyed["actions"]["hook.send"]["auth"] = json!({"key": "api_key"});
        assert_eq!(
            publish(&state, keyed, schema).await.err().unwrap(),
            "Action hook.send calls with the secret api_key, which is not set for this project. Set it with secret_set before publishing."
        );
        assert!(publish(&state, call_action("http://gone-1.apps.example.org/send"), schema).await.is_ok());
        let url = |text: &str| url::Url::parse(text).unwrap();
        assert!(matches!(
            target(&state, &url("http://gone-1.apps.example.org/send")).await,
            Err(("app-not-found", false))
        ));
        assert!(matches!(target(&state, &url("https://editor.example.org/x")).await, Err(("editor-host", false))));
        assert!(matches!(target(&state, &url("https://localhost/x")).await, Err(("address-refused", false))));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn an_outside_call_that_answers_too_late_times_out() {
        let plain = url::Url::parse("http://api.example.com/slow").unwrap();
        let (address, _) =
            server(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n".to_vec(), TIMEOUT + Duration::from_secs(2)).await;
        let started = std::time::Instant::now();
        assert_eq!(send_outside(&plain, address, "GET", &[], b"").await, Err(("timeout", true)));
        assert!(started.elapsed() < TIMEOUT + Duration::from_secs(2));
    }

    #[tokio::test]
    async fn a_call_to_a_previous_hostname_reaches_the_moved_app() {
        let (state, root) = apps_state("konae-call-moved", "https://konae.example.com").await;
        let state = AppState { host_suffix: "apps.example.com".into(), ..state };
        let body = serde_json::json!({
            "project": {"id": "notes", "name": "notes", "slug": "notes", "manifest": {},
                "files": {"actions.json": "{\"version\":1,\"actions\":{}}", "schema.sql": ""}},
            "visibility": "public",
            "artifact": {"version": 1, "entrypoint": "index.html", "files": {"index.html": "<p>shell</p>"}}
        });
        assert_eq!(crate::deploy(&state, body.to_string().as_bytes()).await.status(), axum::http::StatusCode::OK);
        crate::hostname::set(&state, "notes", "journal").await.unwrap();
        for host in ["journal.apps.example.com", "notes.apps.example.com"] {
            let url = url::Url::parse(&format!("https://{host}/api")).unwrap();
            assert!(
                matches!(target(&state, &url).await, Ok(Target::App(app)) if app.id == "notes" && app.hostname == "journal.apps.example.com"),
                "{host}"
            );
        }
        let _ = tokio::fs::remove_dir_all(root).await;
    }
}
