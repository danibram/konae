use std::collections::BTreeMap;
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::{Map, Value, json};

use crate::Settings;

pub(crate) fn registry() -> &'static Value {
    static REGISTRY: OnceLock<Value> = OnceLock::new();
    REGISTRY
        .get_or_init(|| serde_json::from_str(include_str!("../modules.json")).expect("modules.json is generated JSON"))
}

pub fn configuration_permission(module: &str) -> Option<&'static str> {
    registry()["modules"][module]["permission"].as_str()
}

pub enum ConfigurationAccess {
    Fixed,
    Scope(&'static str),
}

fn read_configuration_access(description: &'static Value) -> Option<ConfigurationAccess> {
    match description["switch"].as_bool()? {
        false => Some(ConfigurationAccess::Fixed),
        true => description["permission"].as_str().map(ConfigurationAccess::Scope),
    }
}

pub fn configuration_access(module: &str) -> Option<ConfigurationAccess> {
    read_configuration_access(&registry()["modules"][module])
}

pub fn switchable_permissions() -> impl Iterator<Item = &'static str> {
    registry()["modules"].as_object().into_iter().flat_map(Map::values).filter_map(|module| {
        match read_configuration_access(module) {
            Some(ConfigurationAccess::Scope(scope)) => Some(scope),
            _ => None,
        }
    })
}

mod data;
pub(crate) use data::{blob_bytes, blob_references_for_copy};

#[cfg(test)]
pub(crate) use data::blob_references_with;
pub use data::{
    BlobReference, blob_references, blob_references_in_data_dir, blob_references_in_files_dir, check_data_versions,
    data_version, data_versions, data_versions_for_components, export_components, has_migration, is_reserved_name,
    object_inventory, reserved_names,
};

type CheckPending = fn(&rusqlite::Connection) -> Result<()>;
type PrepareDatabase = fn(&std::path::Path) -> Result<()>;
type ResumeImport = fn(&std::path::Path, &str) -> Result<()>;
type PrepareTransfer = fn(&crate::AppState, &str) -> Result<()>;

struct DurableWork {
    resource: crate::execution::WorkResource,
    limits: crate::execution::WorkLimits,
    start: fn(crate::AppState),
    check_pending: Option<CheckPending>,
    prepare_transfer: PrepareTransfer,
    pause_export: Option<PrepareDatabase>,
    resume_import: ResumeImport,
}

const DURABLE_WORK: &[DurableWork] = &[
    DurableWork {
        resource: crate::execution::WorkResource::Calls,
        limits: crate::execution::WorkLimits::SERIAL,
        start: crate::calls::spawn_worker,
        check_pending: Some(crate::calls::check_pending_continuations_on_connection),
        prepare_transfer: crate::calls::prepare_transfer,
        pause_export: None,
        resume_import: crate::calls::resume_import,
    },
    DurableWork {
        resource: crate::execution::WorkResource::Notices,
        limits: crate::execution::WorkLimits::SERIAL,
        start: crate::notify::spawn_worker,
        check_pending: None,
        prepare_transfer: crate::notify::prepare_transfer,
        pause_export: Some(crate::notify::pause_exported_intents),
        resume_import: crate::notify::resume_imported_intents,
    },
    DurableWork {
        resource: crate::execution::WorkResource::FileIntake,
        limits: crate::execution::WorkLimits::SERIAL,
        start: crate::file_intake::spawn_worker,
        check_pending: Some(crate::file_intake::check_pending),
        prepare_transfer: crate::file_intake::prepare_transfer,
        pause_export: Some(crate::file_intake::pause_export),
        resume_import: |database, _| crate::file_intake::resume_import(database),
    },
    DurableWork {
        resource: crate::execution::WorkResource::Documents,
        limits: crate::execution::WorkLimits::new(std::num::NonZeroUsize::new(2).unwrap(), std::num::NonZeroUsize::MIN),
        start: crate::documents::spawn_worker,
        check_pending: Some(crate::documents::check_pending_on_connection),
        prepare_transfer: crate::documents::prepare_transfer,
        pause_export: Some(crate::documents::pause_export),
        resume_import: |database, _| crate::documents::resume_import(database),
    },
];

pub(crate) fn work_resources() -> impl Iterator<Item = (crate::execution::WorkResource, crate::execution::WorkLimits)> {
    DURABLE_WORK.iter().map(|module| (module.resource, module.limits))
}

pub(crate) fn start_durable_work(state: &crate::AppState) {
    for module in DURABLE_WORK {
        (module.start)(state.clone());
    }
}

pub(crate) fn wake_durable_work(state: &crate::AppState, app: &str) {
    for (resource, _) in work_resources() {
        state.dispatcher.wake(resource, app);
    }
}

pub(crate) fn prepare_transfer(state: &crate::AppState, app: &str) -> Result<()> {
    for module in DURABLE_WORK {
        (module.prepare_transfer)(state, app)?;
    }
    Ok(())
}

pub(crate) fn pause_exported_work(database: &std::path::Path) -> Result<()> {
    for pause in DURABLE_WORK.iter().filter_map(|module| module.pause_export) {
        pause(database)?;
    }
    Ok(())
}

pub(crate) fn resume_imported_work(database: &std::path::Path, app: &str) -> Result<()> {
    for module in DURABLE_WORK {
        (module.resume_import)(database, app)?;
    }
    Ok(())
}

pub fn check_pending_work(connection: &rusqlite::Connection) -> Result<()> {
    for check in DURABLE_WORK.iter().filter_map(|module| module.check_pending) {
        check(connection)?;
    }
    Ok(())
}

pub(crate) fn reserved_sql_names() -> String {
    reserved_names()
        .iter()
        .map(|name| format!("'{}'", name.to_ascii_lowercase().replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn defaults() -> BTreeMap<String, Value> {
    let mut modules = BTreeMap::new();
    for (name, description) in
        registry()["modules"].as_object().into_iter().flatten().filter(|(_, description)| description["switch"] == true)
    {
        let mut state = Map::new();
        state.insert("on".into(), Value::Bool(false));
        for option in description["options"].as_array().into_iter().flatten() {
            if let (Some(key), Some(default)) = (option["key"].as_str(), option.get("default")) {
                state.insert(key.to_owned(), default.clone());
            }
        }
        modules.insert(name.clone(), Value::Object(state));
    }
    modules
}

pub fn auth_enabled_defaults() -> BTreeMap<String, Value> {
    let mut modules = defaults();
    modules.get_mut("auth").expect("auth is switchable")["on"] = json!(true);
    modules
}

pub fn initial_for_release(
    initial: Option<&BTreeMap<String, Value>>,
    uses_files: bool,
    uses_auth: bool,
    uses_http: bool,
    uses_calls: bool,
) -> BTreeMap<String, Value> {
    let mut modules = initial.cloned().unwrap_or_else(defaults);
    complete(&mut modules);
    enable_inferred_modules(
        &mut modules,
        initial,
        [("files", uses_files), ("auth", uses_auth || uses_files), ("http", uses_http), ("calls", uses_calls)],
    );
    modules
}

pub(crate) fn enable_inferred_modules(
    modules: &mut BTreeMap<String, Value>,
    initial: Option<&BTreeMap<String, Value>>,
    used: impl IntoIterator<Item = (&'static str, bool)>,
) {
    for (name, enabled) in used {
        if enabled && initial.is_none_or(|state| !state.contains_key(name)) {
            modules.get_mut(name).expect("inferred module is switchable")["on"] = Value::Bool(true);
        }
    }
}

pub fn artifact_uses_files<'a>(files: impl IntoIterator<Item = &'a [u8]>) -> bool {
    files.into_iter().any(|bytes| contains(bytes, b"miniapp.files"))
}

pub fn sources_use_actions<'a>(files: impl IntoIterator<Item = &'a [u8]>) -> bool {
    files
        .into_iter()
        .any(|bytes| contains(bytes, b"miniapp.actions") || try_action_source_use(bytes, |_| true).unwrap_or(false))
}

pub fn named_sources_use_actions<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> bool {
    files.into_iter().any(|(name, bytes)| match name {
        "schema.sql" => creates_schema_object(bytes),
        "actions.json" => sources_use_actions([bytes]),
        _ => contains(bytes, b"miniapp.actions"),
    })
}

fn declares_http(action: &Value) -> bool {
    action["http"].is_object()
}
fn declares_call(action: &Value) -> bool {
    action["kind"] == "call"
}

pub fn sources_use_http<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> bool {
    named_action_use(files, declares_http)
}

pub fn sources_use_calls<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> bool {
    named_action_use(files, declares_call)
}

pub fn sources_use_documents<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> bool {
    named_action_use(files, |action| !action["issue"].is_null())
}

fn named_action_use<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    predicate: impl Fn(&Value) -> bool,
) -> bool {
    files
        .into_iter()
        .any(|(name, bytes)| name == "actions.json" && try_action_source_use(bytes, &predicate).unwrap_or(false))
}

pub(crate) fn action_source_uses_mcp(source: &[u8]) -> bool {
    try_action_source_use(source, |action| !action["mcp"].is_null()).unwrap_or(false)
}

fn creates_schema_object(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    let words = text
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    words.windows(2).any(|words| {
        words[0].eq_ignore_ascii_case("CREATE")
            && (words[1].eq_ignore_ascii_case("TABLE") || words[1].eq_ignore_ascii_case("INDEX"))
    }) || words.windows(3).any(|words| {
        words[0].eq_ignore_ascii_case("CREATE")
            && (words[1].eq_ignore_ascii_case("TEMP")
                || words[1].eq_ignore_ascii_case("TEMPORARY")
                || words[1].eq_ignore_ascii_case("UNIQUE"))
            && (words[2].eq_ignore_ascii_case("TABLE") || words[2].eq_ignore_ascii_case("INDEX"))
    })
}

pub fn sources_use_files<'a>(files: impl IntoIterator<Item = &'a [u8]>) -> bool {
    files.into_iter().any(|bytes| contains(bytes, b"/_konae/files/"))
}

pub fn artifact_uses_auth<'a>(files: impl IntoIterator<Item = &'a [u8]>) -> bool {
    files.into_iter().any(|bytes| {
        contains(bytes, b"miniapp.auth") || contains(bytes, b"miniapp.files") || contains(bytes, b"/_konae/files/")
    })
}

pub fn sources_use_auth<'a>(files: impl IntoIterator<Item = &'a [u8]>) -> bool {
    files.into_iter().any(|bytes| {
        artifact_uses_auth([bytes])
            || contains(bytes, b"\"access\":\"authenticated\"")
            || contains(bytes, b"\"access\": \"authenticated\"")
            || contains(bytes, b"\"source\":\"actor\"")
            || contains(bytes, b"\"source\": \"actor\"")
    })
}

fn contains(bytes: &[u8], marker: &[u8]) -> bool {
    bytes.windows(marker.len()).any(|window| window == marker)
}

pub fn complete(modules: &mut BTreeMap<String, Value>) {
    for (name, state) in defaults() {
        modules.entry(name).or_insert(state);
    }
}

pub(crate) fn same_recovered_state(left: &BTreeMap<String, Value>, right: &BTreeMap<String, Value>) -> bool {
    if left == right {
        return true;
    }
    let defaults = defaults();
    left.keys().chain(right.keys()).all(|name| match (left.get(name), right.get(name)) {
        (Some(a), Some(b)) => a == b,
        (Some(state), None) | (None, Some(state)) => state["on"] == false && defaults.get(name) == Some(state),
        (None, None) => unreachable!(),
    })
}

pub fn uses_files(root: &std::path::Path, id: &str, options: &Value) -> bool {
    if options["fileAccess"] == "app-users" || file_index_has_files(root, id) {
        return true;
    }
    let dist = crate::layout::dist(root, id);
    if walk(&dist, &|bytes| artifact_uses_files([bytes])) {
        return true;
    }
    let sources = crate::layout::sources(root, id);
    walk(&sources, &|bytes| sources_use_files([bytes]))
}

pub fn uses_auth(root: &std::path::Path, id: &str) -> bool {
    let settings_path = crate::layout::settings(root, id);
    if let Ok(bytes) = std::fs::read(settings_path) {
        if let Ok(settings) = serde_json::from_slice::<Value>(&bytes) {
            if settings["visibility"] != "public"
                || settings["released"].get("visibility").is_some_and(|visibility| visibility != "public")
            {
                return true;
            }
            if settings["manifest"]["fileAccess"] == "app-users"
                || settings["released"]["manifest"]["fileAccess"] == "app-users"
            {
                return true;
            }
        } else {
            return true;
        }
    } else {
        return true;
    }
    installed_auth_use(root, id) || walk(&crate::layout::sources(root, id), &|bytes| sources_use_auth([bytes]))
}

fn installed_auth_use(root: &std::path::Path, id: &str) -> bool {
    identity_has_accounts(root, id).unwrap_or(true)
        || file_index_has_files(root, id)
        || walk(&crate::layout::dist(root, id), &|bytes| artifact_uses_auth([bytes]))
}

fn identity_has_accounts(root: &std::path::Path, id: &str) -> Result<bool> {
    identity_in_use(root, id, false)
}

pub(crate) fn check_method_change(
    root: &std::path::Path,
    id: &str,
    before: &[crate::SignInMethod],
    after: &[crate::SignInMethod],
) -> Result<()> {
    use crate::SignInMethod::{Passkey, Password};
    if before.contains(&Password) && !after.contains(&Password) {
        ensure!(
            !identity_in_use(root, id, true)?,
            "Keep email and password enabled while accounts or pending invitations exist. To add passkeys, keep email and password and turn on Passkeys as well."
        );
    }
    if before.contains(&Passkey) && !after.contains(&Passkey) {
        if let Some(db) = crate::app_db::read_optional(&crate::layout::identity(root, id))? {
            if !crate::table_exists(&db, "passkeys")? {
                return db.verify_read();
            }
            let needed = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM app_users WHERE email IS NULL)
                OR EXISTS(SELECT 1 FROM passkeys WHERE revoked IS NULL)
                OR EXISTS(SELECT 1 FROM passkey_links WHERE expires > unixepoch())",
                [],
                |r| r.get::<_, bool>(0),
            )?;
            db.verify_read()?;
            ensure!(
                !needed,
                "Keep passkeys enabled while an account has no email, a live key or a pending link. Revoke the keys and cancel the links. An account without email always needs passkeys."
            );
        }
    }
    Ok(())
}

pub(crate) fn identity_in_use(root: &std::path::Path, id: &str, switching_method: bool) -> Result<bool> {
    let path = crate::layout::identity(root, id);
    let Some(connection) = crate::app_db::read_optional(&path)? else {
        return Ok(false);
    };
    for (table, sql) in [
        ("app_users", "SELECT EXISTS(SELECT 1 FROM app_users)"),
        (
            "app_invitations",
            if switching_method {
                "SELECT EXISTS(SELECT 1 FROM app_invitations WHERE state='pending' AND expires_at>unixepoch())"
            } else {
                "SELECT EXISTS(SELECT 1 FROM app_invitations)"
            },
        ),
    ] {
        if crate::table_exists(&connection, table)? && connection.query_row(sql, [], |row| row.get(0))? {
            return connection.verified_read(true);
        }
    }
    connection.verified_read(false)
}

fn file_index_has_files(root: &std::path::Path, id: &str) -> bool {
    let index = crate::layout::files(root, id).join("index.json");
    match std::fs::read(index) {
        Ok(bytes) => serde_json::from_slice::<Vec<Value>>(&bytes).map_or(true, |files| !files.is_empty()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    }
}

fn walk(directory: &std::path::Path, matches: &dyn Fn(&[u8]) -> bool) -> bool {
    crate::app_folders::tree::any_entry(
        directory,
        |_| true,
        |entry, kind| Ok(kind.is_symlink() || matches(&std::fs::read(entry.path())?)),
    )
    .unwrap_or(true)
}

pub fn check_expected(
    module: &str,
    current: &Value,
    expected: Option<&Value>,
) -> std::result::Result<(), crate::refusal::Refusal> {
    if expected.is_some_and(|expected| expected != current) {
        return Err(crate::refusal::refuse(
            "module.changed",
            format!("Module {module} changed since it was read. Read modules_read and try again."),
        ));
    }
    Ok(())
}

pub fn check_switch(module: &str, switch: bool) -> std::result::Result<(), crate::refusal::Refusal> {
    if !switch {
        return Err(crate::refusal::refuse("module.not-switch", format!("Module {module} cannot be changed yet.")));
    }
    Ok(())
}

pub fn check_known(module: &str, known: bool) -> std::result::Result<(), crate::refusal::Refusal> {
    if !known {
        return Err(crate::refusal::refuse("module.unknown", format!("Unknown module {module}.")));
    }
    Ok(())
}

pub fn check_requires(module: &str, required: &str, on: bool) -> std::result::Result<(), crate::refusal::Refusal> {
    if !on {
        return Err(crate::refusal::refuse(
            "module.requires",
            format!("Module {module} requires {required}, which is off. Turn {required} on first."),
        ));
    }
    Ok(())
}

pub fn check_dependent_requires(
    module: &str,
    dependent: &str,
    dependent_on: bool,
) -> std::result::Result<(), crate::refusal::Refusal> {
    if dependent_on {
        return Err(crate::refusal::refuse(
            "module.requires",
            format!("Module {module} is required by {dependent}, which is on. Turn {dependent} off first."),
        ));
    }
    Ok(())
}

pub fn check_in_use_action(module: &str, action: &str) -> std::result::Result<(), crate::refusal::Refusal> {
    let message = match module {
        "http" => format!(
            "Module http is in use by action {action}, which declares an HTTP route. Remove its route before turning it off."
        ),
        "search" => {
            format!("Module search is in use by action {action}. Remove its search query before turning it off.")
        }
        "calls" => format!(
            "Module calls is in use by action {action}, which sends an outgoing call. Remove its call before turning it off."
        ),
        _ => return Err(crate::refusal::refuse("module.unknown", format!("Unknown module {module}."))),
    };
    Err(crate::refusal::refuse("module.in-use", message))
}

pub fn release_use_order() -> Vec<String> {
    serde_json::from_str(include_str!("../module-release-order.json")).expect("module release order is valid JSON")
}

pub fn check_private_auth(on: bool) -> std::result::Result<(), crate::refusal::Refusal> {
    if !on {
        return Err(crate::refusal::refuse(
            "module.requires",
            "A private app requires auth, which is off. Turn auth on first.",
        ));
    }
    Ok(())
}

pub fn check_requirements(modules: &BTreeMap<String, Value>) -> std::result::Result<(), crate::refusal::Refusal> {
    for (module, description) in registry()["modules"].as_object().into_iter().flatten() {
        if description["switch"] != true || !is_on(modules, module) {
            continue;
        }
        check_module_requirements(modules, module, description)?;
    }
    Ok(())
}

fn check_module_requirements(
    modules: &BTreeMap<String, Value>,
    module: &str,
    description: &Value,
) -> std::result::Result<(), crate::refusal::Refusal> {
    for required in description["requires"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        check_requires(module, required, is_on(modules, required))?;
    }
    Ok(())
}

pub fn is_on(modules: &BTreeMap<String, Value>, module: &str) -> bool {
    let description = &registry()["modules"][module];
    description["switch"] != true || modules.get(module).is_some_and(|state| state["on"] == true)
}

pub fn require_on(modules: &BTreeMap<String, Value>, module: &str) -> std::result::Result<(), crate::refusal::Refusal> {
    if is_on(modules, module) {
        return Ok(());
    }
    Err(crate::refusal::refuse(
        "module.off",
        format!(
            "Module {module} is off. Turn it on with module_set or in Settings > Features for a published app, or in the folder's konae.json for a local run."
        ),
    ))
}

pub fn require_not_in_use(module: &str, used: bool) -> std::result::Result<(), crate::refusal::Refusal> {
    if !used {
        return Ok(());
    }
    let message = if module == "actions" {
        "Module actions is in use by actions.json, which declares Server Actions, HTTP routes, calls, schedules, notices, Signals or page paths, or by schema.sql or miniapp.actions. Remove those uses before turning it off.".to_owned()
    } else {
        format!("Module {module} is in use by the published app. Remove its use before turning it off.")
    };
    Err(crate::refusal::refuse("module.in-use", message))
}

/// Saved module state never holds visibility. A release and the live app do, so a copy here could disagree with them.
const LIVE_VISIBILITY: &str = "Module auth option visibility changes a published app and is not saved with the module. Before the first deploy, set visibility in konae.json.";

fn check_option(
    module: &str,
    description: &Value,
    key: &str,
    value: &Value,
) -> std::result::Result<(), crate::refusal::Refusal> {
    let Some(option) =
        description["options"].as_array().into_iter().flatten().find(|item| item["key"].as_str() == Some(key))
    else {
        return Err(crate::refusal::refuse(
            "module.option-unknown",
            format!("Unknown option {key} for module {module}."),
        ));
    };
    if option["type"] == "visibility" {
        return Err(crate::refusal::refuse("module.option-invalid", LIVE_VISIBILITY));
    }
    let valid = (value.is_null() && option.get("default").is_some_and(Value::is_null))
        || match option["type"].as_str() {
            Some("boolean") => value.is_boolean(),
            Some("string") => value.is_string(),
            Some("number") => value.is_number(),
            Some("enum") => option["values"].as_array().into_iter().flatten().any(|candidate| candidate == value),
            Some("signup-policy") => {
                value.is_null()
                    || (matches!(value["mode"].as_str(), Some("open" | "invitation" | "closed" | "allowlist"))
                        && value["allowlist"].as_array().is_some_and(|items| items.iter().all(Value::is_string))
                        && value.get("passkeys").is_none_or(Value::is_boolean))
            }
            Some("sign-in-methods") => {
                serde_json::from_value::<Vec<crate::SignInMethod>>(value.clone()).is_ok_and(|methods| {
                    crate::sign_in_methods_from_input(&methods).is_ok_and(|canonical| canonical == methods)
                })
            }
            Some("path") => value.is_null() || value.as_str().is_some_and(crate::safe_relative_path),
            _ => false,
        };
    if !valid {
        let message = if option["type"] == "enum" {
            let values =
                option["values"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>();
            format!("Module {module} option {key} must be one of {}.", values.join(", "))
        } else if option["type"] == "path" {
            format!("Module {module} option {key} must be a relative app path or null.")
        } else {
            format!("Module {module} option {key} must be a {}.", option["type"].as_str().unwrap_or("valid value"))
        };
        return Err(crate::refusal::refuse("module.option-invalid", message));
    }
    Ok(())
}

pub fn validate_state(modules: &BTreeMap<String, Value>) -> std::result::Result<(), crate::refusal::Refusal> {
    for (module, state) in modules {
        let description = &registry()["modules"][module];
        if description.is_null() {
            if state["on"] != false {
                check_known(module, false)?;
            }
            continue;
        }
        let Some(object) = state.as_object() else {
            return Err(crate::refusal::refuse(
                "module.option-invalid",
                format!("Module {module} state must be an object."),
            ));
        };
        if !object.get("on").is_some_and(Value::is_boolean) {
            return Err(crate::refusal::refuse(
                "module.option-invalid",
                format!("Module {module} option on must be a boolean."),
            ));
        }
        for (key, value) in object.iter().filter(|(key, _)| key.as_str() != "on") {
            check_option(module, description, key, value)?;
        }
    }
    Ok(())
}

pub fn preserve_release_state(
    next: &mut Settings,
    previous: Option<Settings>,
    initial: Option<&BTreeMap<String, Value>>,
) {
    if let Some(previous) = previous {
        next.updated_at = previous.updated_at;
        next.modules = if previous.released.is_none() { next.modules.clone() } else { previous.modules };
    } else if let Some(initial) = initial {
        next.modules = initial.clone();
    }
    complete(&mut next.modules);
}

pub fn read(state: &crate::AppState, deployment: &crate::Deployment) -> Value {
    let descriptions = registry();
    let modules = descriptions["modules"].as_object().into_iter().flatten().map(|(name, description)| {
        let switch = description["switch"] == true;
        let mut module_state = if switch { deployment.modules.get(name).cloned().unwrap_or_else(|| defaults()[name].clone()) } else { json!({"on":true}) };
        if name == "auth" {
            module_state["signupPolicy"] = serde_json::to_value(&deployment.signup_policy).unwrap_or(Value::Null);
            module_state["signInMethods"] = serde_json::to_value(&deployment.sign_in_methods).unwrap_or(Value::Null);
        }
        let mut module = json!({
            "state": module_state,
            "switch": switch,
            "message": if switch { Value::Null } else { json!("This module cannot be changed yet.") },
            "summary": description["summary"],
            "options": description["options"],
            "uses": description["uses"],
            "requires": description["requires"],
            "permission": description["permission"],
            "agentRule": description["agentRule"],
        });
        if name == "auth" { module["current"] = json!({"visibility": if crate::is_private(deployment) { "private" } else { "public" }}); }
        if name == "seo" {
            let address = crate::seo::address(state, deployment);
            let root = crate::layout::dist(&state.data_root, &deployment.id);
            let mut excluded = Vec::new();
            crate::seo::visit_html(&root, |path, relative| {
                let has_title = std::fs::read(path).ok().is_some_and(|html| crate::seo::title(&html).is_some());
                if !has_title {
                    excluded.push(json!({"page":relative,"reason":"The page has no title."}));
                }
            });
            module["current"] = json!({"canonical":{"url":address.url,"reason":address.reason},"listed":module["state"]["on"] == true && !crate::is_private(deployment),"excluded":excluded});
        }
        if name == "search" {
            module["current"] = json!({"indexes": deployment.manifest.get(crate::app_data::search::MANIFEST).and_then(|search| search.get("indexes")).cloned().unwrap_or_else(|| json!({}))});
        }
        if name == "functions" {
            let manifest = deployment.server.as_ref().map(|server| &server.manifest);
            let functions = manifest.into_iter().flat_map(|manifest| manifest.functions.keys()).collect::<Vec<_>>();
            let crons = manifest.into_iter().flat_map(|manifest| manifest.crons.keys()).collect::<Vec<_>>();
            module["current"] = json!({"functions": functions, "crons": crons});
        }
        (name.clone(), module) }).collect::<Map<String, Value>>();
    json!({"projectId":deployment.id,"modules":modules})
}

#[cfg(test)]
pub(crate) async fn set(
    root: &std::path::Path,
    id: &str,
    module: &str,
    on: Option<bool>,
    options: Option<&Value>,
    expected: Option<&Value>,
) -> Result<Value> {
    let settings = Settings::read(root, id)?;
    let settings = prepare_change(root, settings, None, module, on, options, expected)?;
    settings.write(root).await?;
    Ok(change_response(&settings, module))
}

pub async fn set_for_app(
    state: &crate::AppState,
    id: &str,
    module: &str,
    on: Option<bool>,
    options: Option<&Value>,
    expected: Option<&Value>,
) -> Result<Value> {
    let _publication = crate::AppLock::lock_project_publication(state, id, id, true).await;
    state.app_recovery.ensure_available(id)?;
    let deployment = {
        let deployments = state.deployments.read().await;
        crate::find_project_deployment(&deployments, id)
    };
    let root = &state.data_root;
    ensure!(
        deployment.is_some() || !crate::layout::record(root, id).try_exists()?,
        "Rebuild the published app before changing its modules."
    );
    let settings = Settings::read(root, id)?;
    ensure!(settings.id == id, "The app configuration names another project.");
    let switch = if deployment.is_some() { Some(crate::app_data::lock_release_switch(state, id).await) } else { None };
    let _identity = if module == "auth" { Some(crate::AppLock::Identity.acquire(state, id, true).await) } else { None };
    let settings = prepare_change(root, settings, deployment.as_ref(), module, on, options, expected)?;
    let response = change_response(&settings, module);
    if module == "mcp" && on == Some(false) {
        crate::server::app_oauth::revoke_app_tokens_at(root, id)?;
    }
    if let Some(mut deployment) = deployment {
        let switch = switch.context("Missing release lock")?;
        let search_change = if module == "search" {
            let before = crate::app_data::search::Search::published(&deployment)?;
            let after = crate::app_data::search::Search::from_manifest(
                &deployment.manifest,
                is_on(&settings.modules, "search"),
            )?;
            Some((crate::layout::database(root, id), before, after))
        } else {
            None
        };
        if let Some((path, _, after)) = &search_change
            && after.active()
        {
            crate::app_data::search::synchronize(path, after)?;
        }
        let before = deployment.clone();
        deployment.modules = settings.modules;
        deployment.manifest["visibility"] = json!(settings.visibility);
        deployment.signup_policy = settings.signup_policy;
        deployment.sign_in_methods = settings.sign_in_methods;
        crate::app_accounts::policy::validate_app(&deployment)?;
        if crate::app_accounts::policy::passkeys(&deployment) {
            ensure!(
                !crate::path::read_record(state, id).is_some_and(|p| p.enabled),
                "Turn off the shared path before enabling passkeys."
            );
        }
        crate::path::check_shared_sessions(state, &before, &deployment)?;
        if let Err(failure) =
            Box::pin(crate::deployments::persist_deployment_in_switch(state, &deployment, &switch)).await
        {
            if let Some((path, before, after)) = search_change
                && after.active()
            {
                crate::app_data::search::synchronize(&path, &before).with_context(|| {
                    format!("Could not restore the search indexes after module configuration failed: {failure:#}")
                })?;
            }
            return Err(failure);
        }
        state.deployments.write().await.insert(deployment.hostname.clone(), deployment);
        if let Some((path, _, after)) = search_change
            && !after.active()
        {
            crate::app_data::search::synchronize(&path, &after)?;
        }
    } else {
        persist_draft_configuration(root, &settings).await?;
    }
    Ok(response)
}

fn change_response(settings: &Settings, module: &str) -> Value {
    json!({"projectId":settings.id,"module":module,"state":settings.modules[module]})
}

async fn persist_draft_configuration(root: &std::path::Path, settings: &Settings) -> Result<()> {
    let id = &settings.id;
    let path = crate::layout::settings(root, id);
    let previous = tokio::fs::read(&path).await?;
    settings.write(root).await?;
    let result = async {
        let references = crate::installation::source_objects::capture_configuration(root, id).await?;
        crate::installation::source_objects::confirm_configuration(root, id, references.as_ref())
    }
    .await;
    if let Err(failure) = result {
        crate::write_atomic(&path, &previous).await.with_context(|| {
            format!("Could not restore the app configuration after its confirmation failed: {failure:#}")
        })?;
        return Err(failure);
    }
    Ok(())
}

fn prepare_change(
    root: &std::path::Path,
    mut settings: Settings,
    deployment: Option<&crate::Deployment>,
    module: &str,
    on: Option<bool>,
    options: Option<&Value>,
    expected: Option<&Value>,
) -> Result<Settings> {
    if let Some(deployment) = deployment {
        settings.modules.clone_from(&deployment.modules);
        complete(&mut settings.modules);
        settings.signup_policy.clone_from(&deployment.signup_policy);
        settings.sign_in_methods.clone_from(&deployment.sign_in_methods);
        settings.visibility = if crate::is_private(deployment) { "private" } else { "public" }.to_owned();
        settings.sync_auth_options();
    }
    let id = settings.id.as_str();
    let description = &registry()["modules"][module];
    check_known(module, !description.is_null())?;
    check_switch(module, description["switch"] == true)?;
    let mut current = settings.modules.get(module).cloned().unwrap_or_else(|| defaults()[module].clone());
    check_expected(module, &current, expected)?;
    if let Some(on) = on {
        if on {
            check_module_requirements(&settings.modules, module, description)?;
        } else {
            for (dependent, description) in registry()["modules"].as_object().into_iter().flatten() {
                let depends_on_module = description["switch"] == true
                    && description["requires"].as_array().into_iter().flatten().any(|required| required == module);
                if depends_on_module && is_on(&settings.modules, dependent) {
                    check_dependent_requires(module, dependent, true)?;
                }
            }
            match published_module_use(root, &settings, deployment, module, &current) {
                ModuleUse::Unused => {}
                ModuleUse::Action(name) => check_in_use_action(module, &name)?,
                ModuleUse::Published => require_not_in_use(module, true)?,
            }
        }
        current["on"] = json!(on);
    }
    let mut requested_visibility = None;
    if let Some(options) = options {
        let incoming = options.as_object().ok_or_else(|| anyhow!("Module options must be an object."))?;
        for (key, value) in incoming {
            if module == "auth" && key == "signInMethods" {
                let methods = crate::google::requested_sign_in_methods(root, id, value)?;
                check_method_change(root, id, &settings.sign_in_methods, &methods)?;
                settings.sign_in_methods = methods;
                continue;
            }
            if module == "auth" && key == "visibility" && deployment.is_some() {
                let visibility =
                    value.as_str().filter(|value| matches!(*value, "public" | "private")).ok_or_else(|| {
                        crate::refusal::refuse(
                            "module.option-invalid",
                            "Module auth option visibility must be one of public, private.",
                        )
                    })?;
                requested_visibility = Some(visibility.to_owned());
                continue;
            }
            check_option(module, description, key, value)?;
            if module == "auth" && key == "signupPolicy" {
                if value.is_null() {
                    continue;
                }
                let policy: crate::SignupPolicy = serde_json::from_value(value.clone())?;
                settings.signup_policy = policy.normalized().map_err(anyhow::Error::msg)?;
                continue;
            }
            current[key] = value.clone();
        }
    }
    settings.modules.insert(module.to_owned(), current);
    if let Some(visibility) = requested_visibility {
        if visibility == "private" {
            check_private_auth(is_on(&settings.modules, "auth"))?;
        }
        if options.is_none_or(|options| options["signupPolicy"].is_null()) {
            settings.signup_policy =
                settings.signup_policy.for_republish(settings.visibility == "private", &visibility);
        }
        settings.visibility = visibility;
    }
    settings.check_draft_access()?;
    settings.sync_auth_options();
    Ok(settings)
}

enum ModuleUse {
    Unused,
    Published,
    Action(String),
}

fn published_module_use(
    root: &std::path::Path,
    settings: &Settings,
    deployment: Option<&crate::Deployment>,
    module: &str,
    state: &Value,
) -> ModuleUse {
    let id = &settings.id;
    let released_manifest =
        deployment.map(|app| &app.manifest).or_else(|| settings.released.as_ref().map(|release| &release.manifest));
    if crate::functions::published_use(root, id, module) {
        return ModuleUse::Published;
    }
    if matches!(module, "files" | "actions" | "auth")
        && released_manifest.is_some_and(crate::files::manifest_uses_destinations)
    {
        return ModuleUse::Published;
    }
    let used = match module {
        "files" => {
            uses_files(root, id, state) || released_manifest.is_some_and(crate::ftps_declaration::manifest_uses_member)
        }
        "auth" => {
            if let Some(deployment) = deployment {
                crate::is_private(deployment)
                    || deployment.manifest["fileAccess"] == "app-users"
                    || crate::ftps_declaration::manifest_uses_member(&deployment.manifest)
                    || action_source_uses(deployment.actions.as_bytes(), |action| {
                        action["access"] == "authenticated"
                            || action["bindings"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .any(|binding| binding["source"] == "actor")
                    })
                    || installed_auth_use(root, id)
            } else {
                uses_auth(root, id) || released_manifest.is_some_and(crate::ftps_declaration::manifest_uses_member)
            }
        }
        "actions" => uses_actions(root, id),
        "http" => return released_action_use(root, id, declares_http, false),
        "calls" => return released_action_use(root, id, declares_call, false),
        "search" => {
            let actions = deployment
                .map(|app| app.actions.as_str())
                .or_else(|| settings.released.as_ref().map(|release| release.actions.as_str()));
            return actions
                .and_then(crate::app_data::search::first_action)
                .map_or(ModuleUse::Unused, ModuleUse::Action);
        }
        "mcp" => !matches!(released_action_use(root, id, |action| action["mcp"].is_object(), true), ModuleUse::Unused),
        "documents" => uses_documents(root, id),
        "file-intake" => released_manifest.is_some_and(|manifest| manifest.get("fileIntake").is_some()),
        _ => false,
    };
    if used { ModuleUse::Published } else { ModuleUse::Unused }
}

fn action_source_uses(source: &[u8], predicate: impl Fn(&Value) -> bool) -> bool {
    try_action_source_use(source, predicate).unwrap_or(true)
}

fn try_action_source_use(source: &[u8], predicate: impl Fn(&Value) -> bool) -> Option<bool> {
    Some(crate::actions::shape::action_entries(source)?.values().any(predicate))
}

fn released_action_use(
    root: &std::path::Path,
    id: &str,
    predicate: impl Fn(&Value) -> bool,
    missing_source: bool,
) -> ModuleUse {
    match released_action_program(root, id) {
        Ok(Some(actions)) => actions
            .into_iter()
            .find_map(|(name, action)| predicate(&action).then_some(ModuleUse::Action(name)))
            .unwrap_or(ModuleUse::Unused),
        Ok(None) if !source_action_use(root, id, &predicate, missing_source) => ModuleUse::Unused,
        Ok(None) | Err(_) => ModuleUse::Published,
    }
}

fn released_action_program(root: &std::path::Path, id: &str) -> Result<Option<Map<String, Value>>> {
    let Some(bytes) = crate::optional_file(std::fs::read(crate::layout::record(root, id)))? else {
        return Ok(None);
    };
    let installed: Value = serde_json::from_slice(&bytes)?;
    let source = installed["actions"].as_str().context("Missing published actions")?;
    crate::actions::shape::action_entries(source.as_bytes()).map(Some).context("Invalid published action program")
}

pub fn uses_http(root: &std::path::Path, id: &str) -> bool {
    !matches!(released_action_use(root, id, declares_http, false), ModuleUse::Unused)
}

pub fn uses_calls(root: &std::path::Path, id: &str) -> bool {
    !matches!(released_action_use(root, id, declares_call, false), ModuleUse::Unused)
}

pub fn folder_uses_actions(root: &std::path::Path, id: &str) -> bool {
    let sources = crate::layout::sources(root, id);
    let Ok(actions) = crate::optional_file(std::fs::read(sources.join("actions.json"))) else {
        return true;
    };
    let Ok(schema) = crate::optional_file(std::fs::read(sources.join("schema.sql"))) else {
        return true;
    };
    released_actions_used(
        root,
        id,
        actions.as_deref().unwrap_or(br#"{"version":1,"actions":{}}"#),
        schema.as_deref().unwrap_or_default(),
        true,
    )
}

fn released_actions_used(
    root: &std::path::Path,
    id: &str,
    actions: &[u8],
    schema: &[u8],
    check_database: bool,
) -> bool {
    crate::action_shape::read(std::str::from_utf8(actions).unwrap_or("")).is_err()
        || sources_use_actions([actions])
        || creates_schema_object(schema)
        || walk(&crate::layout::dist(root, id), &|bytes| contains(bytes, b"miniapp.actions"))
        || (check_database && database_has_tables(&crate::layout::database(root, id)))
}

pub fn folder_uses_http(root: &std::path::Path, id: &str) -> bool {
    source_action_use(root, id, declares_http, false)
}

pub fn folder_uses_calls(root: &std::path::Path, id: &str) -> bool {
    source_action_use(root, id, declares_call, false)
}

fn source_action_use(
    root: &std::path::Path,
    id: &str,
    predicate: impl Fn(&Value) -> bool,
    missing_source: bool,
) -> bool {
    let path = crate::layout::sources(root, id).join("actions.json");
    match std::fs::read(path) {
        Ok(bytes) => action_source_uses(&bytes, predicate),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => missing_source,
        Err(_) => true,
    }
}

pub fn uses_actions(root: &std::path::Path, id: &str) -> bool {
    if let Ok(bytes) = std::fs::read(crate::layout::record(root, id)) {
        if let Ok(installed) = serde_json::from_slice::<Value>(&bytes) {
            let actions = installed.get("actions").and_then(Value::as_str).unwrap_or("");
            let record_schema = installed.pointer("/released/schemaSql").and_then(Value::as_str);
            let settings_schema = record_schema
                .is_none()
                .then(|| {
                    std::fs::read(crate::layout::settings(root, id))
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                        .and_then(|settings| {
                            settings.pointer("/released/schemaSql").and_then(Value::as_str).map(str::to_owned)
                        })
                })
                .flatten();
            let schema_snapshot = record_schema.or(settings_schema.as_deref());
            return released_actions_used(
                root,
                id,
                actions.as_bytes(),
                schema_snapshot.unwrap_or("").as_bytes(),
                schema_snapshot.is_none(),
            );
        }
        return true;
    }
    let sources = crate::layout::sources(root, id);
    let actions = std::fs::read(sources.join("actions.json")).unwrap_or_default();
    let schema = std::fs::read(sources.join("schema.sql")).unwrap_or_default();
    sources_use_actions([actions.as_slice()]) || creates_schema_object(&schema)
}

pub fn uses_documents(root: &std::path::Path, id: &str) -> bool {
    !matches!(released_action_use(root, id, |action| action["issue"].is_object(), false), ModuleUse::Unused)
}

fn database_has_tables(path: &std::path::Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Ok(connection) = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return true;
    };
    match connection.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name NOT GLOB 'sqlite_*' LIMIT 1",
        [],
        |_| Ok(()),
    ) {
        Ok(()) => true,
        Err(rusqlite::Error::QueryReturnedNoRows) => false,
        Err(_) => true,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn module_configuration_checks_google_credentials_before_writing() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-module-auth-{}", uuid::Uuid::new_v4()));
        let state = crate::AppState::for_test(&root);
        let app = "app_module_auth";
        let options = json!({"signInMethods":["google","password","google"]});
        Settings::new(app, "Auth", "auth", &json!({"version":1,"visibility":"private"})).write(&root).await?;
        let changed =
            set_for_app(&state, app, "auth", None, Some(&options), Some(&json!({"on":false}))).await.unwrap_err();
        assert_eq!(crate::refusal::of(&changed).unwrap().code, "module.changed");
        let error = set_for_app(&state, app, "auth", None, Some(&options), None).await.unwrap_err();
        let refused = crate::refusal::of(&error).unwrap();
        assert_eq!(refused.code, "signin.google-client-unset");
        assert_eq!(refused.message, crate::google::NEEDS_CLIENT);
        assert_eq!(Settings::read(&root, app)?.sign_in_methods, vec![crate::SignInMethod::Password]);
        let secrets = crate::http::secrets_store(&root, app)?;
        for (name, value) in [
            (crate::google::CLIENT_ID, "fixture.apps.googleusercontent.com"),
            (crate::google::CLIENT_SECRET, "fixture-google-client-secret"),
        ] {
            crate::http::secrets_call(
                &secrets,
                app,
                None,
                "secret_set",
                &json!({"name":name,"value":value,"use":"google"}),
            )?;
        }
        drop(secrets);
        let input: crate::DeployInput = serde_json::from_value(json!({
            "project":{"id":app,"name":"Auth","slug":"auth","manifest":{"version":1,"routing":"pages"},
                "files":{"index.html":"<p>Auth</p>"}},
            "visibility":"private",
            "artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<p>Auth</p>"}}
        }))?;
        crate::runtime::response_value(crate::deploy_input(&state, input).await).await?;
        let canonical = json!(["password", "google"]);
        let changed = set_for_app(&state, app, "auth", None, Some(&options), None).await?;
        assert_eq!(changed["state"]["signInMethods"], canonical);
        let saved: Value = serde_json::from_slice(&std::fs::read(crate::layout::settings(&root, app))?)?;
        assert_eq!(saved["signInMethods"], canonical);
        let deployment = crate::find_project_deployment(&*state.deployments.read().await, app).unwrap();
        let auth = read(&state, &deployment)["modules"]["auth"]["state"].clone();
        assert_eq!(auth["signInMethods"], canonical);
        let retained = set_for_app(&state, app, "auth", None, Some(&json!({"signupPolicy":null})), Some(&auth)).await?;
        let active = crate::find_project_deployment(&*state.deployments.read().await, app).unwrap();
        assert_eq!(retained["state"], auth);
        assert_eq!(read(&state, &active)["modules"]["auth"]["state"], auth);
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_draft_cannot_hide_published_auth_or_file_intake_use() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-module-use-{}", uuid::Uuid::new_v4()));
        let state = crate::AppState::for_test(&root);
        let id = "app_module_use";
        let mut release = json!({
            "project":{"id":id,"name":"Modules","slug":"module-use","manifest":{"version":1,"routing":"pages"},
                "files":{"index.html":"<p>Modules</p>",
                    "actions.json":json!({"version":1,"actions":{"notes.list":{
                        "kind":"query","access":"authenticated","statement":"SELECT 1 LIMIT 1","bindings":[]
                    }}}).to_string(),
                    "file-intake.json":json!({"version":1,"sources":[{"id":"camera","version":1}],"consumers":[]}).to_string()
                }
            },
            "initialModules":{"auth":{"on":true},"actions":{"on":true},"file-intake":{"on":true}},
            "visibility":"public",
            "artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<p>Modules</p>"}}
        });
        crate::runtime::response_value(crate::deploy_input(&state, serde_json::from_value(release.clone())?).await)
            .await?;
        let mut draft = crate::sources::read(&root, id).await?.unwrap();
        draft["files"].as_object_mut().unwrap().remove("actions.json");
        draft["files"].as_object_mut().unwrap().remove("file-intake.json");
        crate::sources::write(&root, id, &draft).await?;
        for module in ["auth", "file-intake"] {
            let failure = set_for_app(&state, id, module, Some(false), None, None).await.unwrap_err();
            assert_eq!(crate::refusal::of(&failure).unwrap().code, "module.in-use", "{failure:#}");
        }

        release.as_object_mut().unwrap().remove("initialModules");
        release["project"]["files"] = draft["files"].clone();
        crate::runtime::response_value(crate::deploy_input(&state, serde_json::from_value(release)?).await).await?;
        let mut draft = crate::sources::read(&root, id).await?.unwrap();
        draft["files"]["draft.js"] = json!("miniapp.auth.session()");
        crate::sources::write(&root, id, &draft).await?;
        for module in ["auth", "file-intake"] {
            let changed = set_for_app(&state, id, module, Some(false), None, None).await?;
            assert_eq!(changed["state"]["on"], false);
        }
        assert_eq!(crate::sources::read(&root, id).await?.unwrap(), draft);
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn module_configuration_preserves_the_saved_draft_and_rejects_stale_options() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-module-config-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let state = crate::AppState::for_test(&root);
        let id = "app_module_config";
        let input: crate::DeployInput = serde_json::from_value(json!({
            "project":{"id":id,"name":"Published","slug":"module-config","manifest":{"version":1,"routing":"pages"},"files":{"index.html":"<p>published</p>"}},
            "visibility":"public",
            "artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<p>published build</p>"}}
        }))?;
        crate::runtime::response_value(crate::deploy_input(&state, input).await).await?;
        let mut draft = crate::sources::read(&root, id).await?.unwrap();
        draft["files"]["index.html"] = json!("draft page");
        draft["files"]["schema.sql"] = json!("DROP TABLE unpublished;");
        crate::sources::write(&root, id, &draft).await?;
        let before = Settings::read(&root, id)?;
        let current = before.modules["seo"].clone();
        let result = set_for_app(&state, id, "seo", Some(true), None, Some(&current)).await?;
        assert_eq!(result["state"]["on"], true);
        let updated = Settings::read(&root, id)?;
        assert_eq!(updated.modules["seo"]["on"], true);
        assert_eq!(updated.released.as_ref().unwrap().schema_sql, before.released.as_ref().unwrap().schema_sql);
        assert_eq!(crate::sources::read(&root, id).await?.unwrap(), draft);
        assert_eq!(
            std::fs::read_to_string(crate::layout::dist(&root, id).join("index.html"))?,
            "<p>published build</p>"
        );
        let loaded = crate::load_deployments(&root, "http://localhost").await?;
        assert_eq!(loaded.values().next().unwrap().modules["seo"]["on"], true);
        assert_eq!(state.deployments.read().await.values().next().unwrap().modules["seo"]["on"], true);
        assert!(set_for_app(&state, id, "seo", Some(false), None, Some(&current)).await.is_err());
        assert_eq!(Settings::read(&root, id)?.modules["seo"]["on"], true);
        assert_eq!(crate::sources::read(&root, id).await?.unwrap(), draft);
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn visibility_changes_the_live_app_and_a_release_never_opens_it() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-visibility-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let state = crate::AppState::for_test(&root);
        let id = "app_visibility";
        let release = |visibility: &str| -> crate::DeployInput {
            serde_json::from_value(json!({
                "project":{"id":id,"name":"Published","slug":"visibility","manifest":{"version":1,"visibility":visibility},"files":{"index.html":"<p>published</p>"}},
                "visibility":visibility,
                "artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<p>published</p>"}}
            })).unwrap()
        };
        let live = async || crate::find_project_deployment(&*state.deployments.read().await, id).unwrap();
        crate::runtime::response_value(crate::deploy_input(&state, release("public")).await).await?;
        let version = live().await.artifact_version;

        let off =
            set_for_app(&state, id, "auth", None, Some(&json!({"visibility":"private"})), None).await.unwrap_err();
        assert!(off.to_string().contains("A private app requires auth"));
        assert!(
            set_for_app(&state, id, "auth", Some(true), Some(&json!({"visibility":"hidden"})), None).await.is_err()
        );
        assert!(!crate::is_private(&live().await));

        set_for_app(
            &state,
            id,
            "auth",
            Some(true),
            Some(&json!({"signupPolicy":{"mode":"open","allowlist":[]}})),
            None,
        )
        .await?;
        let mut draft = crate::sources::read(&root, id).await?.unwrap();
        draft["files"]["index.html"] = json!("draft page");
        crate::sources::write(&root, id, &draft).await?;
        let changed = set_for_app(&state, id, "auth", None, Some(&json!({"visibility":"private"})), None).await?;
        assert!(changed["state"].get("visibility").is_none(), "an older Kernel refuses an option it does not know");
        let app = live().await;
        assert!(crate::is_private(&app));
        assert_eq!(
            app.signup_policy.mode,
            crate::SignupMode::Invitation,
            "a private app does not keep open signup by accident"
        );
        assert_eq!(app.artifact_version, version, "nothing was released");
        assert_eq!(read(&state, &app)["modules"]["auth"]["current"]["visibility"], "private");
        assert!(crate::is_private(crate::load_deployments(&root, "http://localhost").await?.values().next().unwrap()));
        let saved = crate::sources::read(&root, id).await?.unwrap();
        assert_eq!(saved["manifest"]["visibility"], "private");
        assert_eq!(saved["files"]["index.html"], "draft page");

        set_for_app(
            &state,
            id,
            "auth",
            None,
            Some(&json!({"signupPolicy":{"mode":"open","allowlist":[]},"visibility":"private"})),
            None,
        )
        .await?;
        assert_eq!(live().await.signup_policy.mode, crate::SignupMode::Open, "an explicit policy wins");
        crate::runtime::response_value(crate::deploy_input(&state, release("public")).await).await?;
        assert!(crate::is_private(&live().await), "a folder that was public before cannot reopen the app");
        assert_eq!(Settings::read(&root, id)?.visibility, "private");

        set_for_app(&state, id, "auth", None, Some(&json!({"visibility":"public"})), None).await?;
        assert!(!crate::is_private(&live().await));
        assert_eq!(live().await.signup_policy.mode, crate::SignupMode::Open);
        crate::runtime::response_value(crate::deploy_input(&state, release("private")).await).await?;
        assert!(crate::is_private(&live().await), "a release can still close the app");
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[test]
    fn completing_settings_preserves_disabled_unknown_module_state() {
        let saved = json!({"on": false, "futureOption": {"value": 4}});
        let mut modules = BTreeMap::from([("future-module".to_owned(), saved.clone())]);
        complete(&mut modules);
        assert_eq!(modules["future-module"], saved);
        assert!(validate_state(&modules).is_ok());
        modules.get_mut("future-module").unwrap()["on"] = json!(true);
        assert!(validate_state(&modules).unwrap_err().to_string().contains("Unknown module future-module"));
        for malformed in [json!({}), json!({"on": null}), json!({"on": "false"}), json!(false)] {
            let state = BTreeMap::from([("future-module".to_owned(), malformed)]);
            assert!(validate_state(&state).unwrap_err().to_string().contains("Unknown module future-module"));
        }
    }

    #[test]
    fn module_cases_match_the_editor_answers() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../module-cases.json")).unwrap();
        assert!(cases.len() >= 6);
        for case in cases {
            if case["rule"] == "release-order" {
                continue;
            }
            if case["rule"] == "requirements" {
                let modules = serde_json::from_value(case["modules"].clone()).unwrap();
                crate::refusal::assert_case(&case, check_requirements(&modules));
                continue;
            }
            let module = case["module"].as_str().unwrap();
            let outcome = match case["rule"].as_str().unwrap() {
                "on" => require_on(&BTreeMap::from([(module.to_owned(), case["state"].clone())]), module),
                "passkeys" => {
                    let policy = if case["state"]["signupPolicy"].is_null() {
                        crate::SignupPolicy::initial()
                    } else {
                        serde_json::from_value(case["state"]["signupPolicy"].clone()).unwrap()
                    };
                    crate::app_accounts::policy::check_passkeys(
                        &case["state"]["signInMethods"],
                        case["state"]["on"] == true,
                        &policy,
                    )
                }
                "private-auth" => check_private_auth(case["requiredState"]["on"] == true),
                _ => panic!("unknown module case {}", case["case"]),
            };
            crate::refusal::assert_case(&case, outcome);
        }
    }

    #[test]
    fn release_module_use_order_matches_the_shared_case() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../module-cases.json")).unwrap();
        let order = cases.into_iter().find(|case| case["rule"] == "release-order").unwrap()["order"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(release_use_order(), order);
    }

    #[test]
    fn file_use_cases_match_the_kernel_rule() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../module-use-cases.json")).unwrap();
        for case in cases {
            if case.get("usesFiles").is_none() {
                continue;
            }
            let sources = case["sources"].as_array().unwrap().iter().filter_map(Value::as_str).map(str::as_bytes);
            let artifact = case["artifact"].as_array().unwrap().iter().filter_map(Value::as_str).map(str::as_bytes);
            let used = sources_use_files(sources) || artifact_uses_files(artifact);
            assert_eq!(used, case["usesFiles"], "{}", case["case"]);
        }
    }

    #[test]
    fn auth_use_cases_match_the_kernel_rule() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../module-use-cases.json")).unwrap();
        for case in cases {
            let Some(expected) = case.get("usesAuth") else { continue };
            let sources = case["sources"].as_array().unwrap().iter().filter_map(Value::as_str).map(str::as_bytes);
            let artifact = case["artifact"].as_array().unwrap().iter().filter_map(Value::as_str).map(str::as_bytes);
            assert_eq!(sources_use_auth(sources) || artifact_uses_auth(artifact), *expected, "{}", case["case"]);
        }
    }

    #[test]
    fn actions_use_cases_match_the_kernel_rule() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../module-use-cases.json")).unwrap();
        for case in cases {
            let Some(expected) = case.get("usesActions") else { continue };
            let sources = case["sources"].as_array().unwrap().iter().filter_map(Value::as_str).map(str::as_bytes);
            let artifact = case["artifact"].as_array().unwrap().iter().filter_map(Value::as_str).map(str::as_bytes);
            let source_action = if let Some(files) = case.get("sourceFiles").and_then(Value::as_object) {
                named_sources_use_actions(
                    files.iter().map(|(name, value)| (name.as_str(), value.as_str().unwrap().as_bytes())),
                )
            } else {
                sources_use_actions(sources)
            };
            assert_eq!(source_action || sources_use_actions(artifact), *expected, "{}", case["case"]);
        }
    }

    #[test]
    fn http_and_calls_use_cases_match_the_kernel_rule() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../module-use-cases.json")).unwrap();
        for case in cases {
            let Some(files) = case.get("sourceFiles").and_then(Value::as_object) else { continue };
            let files = files
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str().unwrap().as_bytes()))
                .collect::<Vec<_>>();
            if let Some(expected) = case.get("usesHttp") {
                assert_eq!(sources_use_http(files.iter().copied()), *expected, "{}", case["case"]);
            }
            if let Some(expected) = case.get("usesCalls") {
                assert_eq!(sources_use_calls(files.iter().copied()), *expected, "{}", case["case"]);
            }
        }
    }

    #[test]
    fn missing_actions_sources_do_not_make_a_static_app_use_http_or_calls() {
        let root = std::env::temp_dir().join(format!("konae-missing-actions-use-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(crate::layout::sources(&root, "app")).unwrap();
        assert!(!uses_http(&root, "app"));
        assert!(!uses_calls(&root, "app"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recovered_module_states_accept_only_absent_disabled_defaults() {
        let current = defaults();
        let mut historical = current.clone();
        historical.remove("ocr");
        historical.remove("search");
        assert!(same_recovered_state(&historical, &current));
        assert!(same_recovered_state(&current, &historical));
        for (name, value) in [
            ("ocr", json!({"on": true})),
            ("search", json!({"on": false, "mode": "other"})),
            ("unknown", json!({"on": false})),
        ] {
            let mut changed = historical.clone();
            changed.insert(name.into(), value);
            assert!(!same_recovered_state(&historical, &changed));
        }
    }

    #[test]
    fn only_modules_with_switches_have_default_state() {
        let modules = defaults();
        assert_eq!(
            modules.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "actions",
                "auth",
                "calls",
                "documents",
                "file-intake",
                "files",
                "functions",
                "http",
                "mcp",
                "ocr",
                "search",
                "seo"
            ]
        );
        assert!(modules.values().all(|state| state["on"] == false));
        let mut partial = BTreeMap::from([("seo".to_owned(), json!({"on":true,"canonical":"path","image":null}))]);
        complete(&mut partial);
        assert_eq!(partial.len(), modules.len());
        assert_eq!(partial["seo"]["on"], true);
        assert!(!is_on(&partial, "actions"));
        assert!(is_on(&partial, "seo"));
        assert!(!is_on(&modules, "seo"));
    }

    #[test]
    fn action_keys_require_actions_in_the_module_contract() {
        let modules = registry()["modules"].as_object().unwrap().clone();
        for module in ["http", "calls", "page"] {
            let requires = modules[module]["requires"].as_array().unwrap();
            assert!(requires.iter().any(|required| required == "actions"), "{module}");
        }
    }

    #[tokio::test]
    async fn action_use_follows_the_installed_release_after_a_source_save() {
        let root = std::env::temp_dir().join(format!("konae-published-actions-{}", uuid::Uuid::new_v4()));
        let app = crate::layout::folder(&root, "app");
        std::fs::create_dir_all(crate::layout::sources(&root, "app")).unwrap();
        std::fs::create_dir_all(crate::layout::private(&root, "app")).unwrap();
        std::fs::write(crate::layout::sources(&root, "app").join("actions.json"), r#"{"version":1,"actions":{}}"#)
            .unwrap();
        std::fs::write(crate::layout::record(&root, "app"), serde_json::to_vec(&json!({"actions":"{\"version\":1,\"actions\":{\"notes.list\":{\"kind\":\"query\"}}}","released":{"schemaSql":"CREATE TABLE notes(id INTEGER PRIMARY KEY);"}})).unwrap()).unwrap();
        assert!(uses_actions(&root, "app"));
        let _ = std::fs::remove_dir_all(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn action_use_keeps_the_module_on_when_the_installed_page_mentions_actions() {
        let root = std::env::temp_dir().join(format!("konae-actions-artifact-use-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(crate::layout::private(&root, "app")).unwrap();
        std::fs::create_dir_all(crate::layout::dist(&root, "app")).unwrap();
        std::fs::write(
            crate::layout::record(&root, "app"),
            serde_json::to_vec(&json!({"actions":"{\"version\":1,\"actions\":{}}","released":{"schemaSql":""}}))
                .unwrap(),
        )
        .unwrap();
        std::fs::write(crate::layout::dist(&root, "app").join("index.html"), "<p>miniapp.actions is the SDK name</p>")
            .unwrap();
        assert!(uses_actions(&root, "app"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn action_use_reads_released_schema_from_settings_for_older_records() {
        let root = std::env::temp_dir().join(format!("konae-legacy-released-schema-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(crate::layout::private(&root, "app")).unwrap();
        std::fs::write(
            crate::layout::record(&root, "app"),
            serde_json::to_vec(&json!({"actions":"{\"version\":1,\"actions\":{}}"})).unwrap(),
        )
        .unwrap();
        std::fs::write(
            crate::layout::settings(&root, "app"),
            serde_json::to_vec(&json!({"released":{"schemaSql":"CREATE TABLE notes(id INTEGER PRIMARY KEY);"}}))
                .unwrap(),
        )
        .unwrap();
        assert!(uses_actions(&root, "app"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn action_use_is_conservative_for_unreadable_installed_sources_and_database_tables() {
        let root = std::env::temp_dir().join(format!("konae-actions-uncertain-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(crate::layout::private(&root, "malformed")).unwrap();
        std::fs::write(crate::layout::record(&root, "malformed"), serde_json::to_vec(&json!({"actions":"{"})).unwrap())
            .unwrap();
        assert!(uses_actions(&root, "malformed"));
        std::fs::create_dir_all(crate::layout::private(&root, "tables")).unwrap();
        std::fs::create_dir_all(crate::layout::data(&root, "tables")).unwrap();
        std::fs::write(
            crate::layout::record(&root, "tables"),
            serde_json::to_vec(&json!({"actions":"{\"version\":1,\"actions\":{}}"})).unwrap(),
        )
        .unwrap();
        let db = rusqlite::Connection::open(crate::layout::database(&root, "tables")).unwrap();
        db.execute_batch("CREATE TABLE notes(id INTEGER PRIMARY KEY);").unwrap();
        drop(db);
        assert!(uses_actions(&root, "tables"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn persisted_module_state_rejects_non_object_values_and_invalid_options() {
        let invalid = BTreeMap::from([("seo".to_owned(), json!(true))]);
        assert!(validate_state(&invalid).is_err());
        let invalid_option = BTreeMap::from([("seo".to_owned(), json!({"on":true,"canonical":"../secret"}))]);
        assert!(validate_state(&invalid_option).is_err());
    }

    #[test]
    fn a_first_release_turns_on_undecided_modules_the_capsule_uses() {
        let inferred = initial_for_release(None, true, false, false, false);
        assert_eq!(inferred["files"]["on"], true);
        assert_eq!(inferred["auth"]["on"], true);
        let seo_only = BTreeMap::from([("seo".to_owned(), json!({"on":false}))]);
        assert_eq!(initial_for_release(Some(&seo_only), true, false, false, false)["files"]["on"], true);
        assert_eq!(initial_for_release(Some(&seo_only), false, true, false, false)["auth"]["on"], true);
        let explicit = BTreeMap::from([("files".to_owned(), json!({"on":false,"fileAccess":null}))]);
        assert_eq!(initial_for_release(Some(&explicit), true, false, false, false)["files"]["on"], false);
        let explicit_auth =
            BTreeMap::from([("auth".to_owned(), json!({"on":false,"signupPolicy":null,"signInMethods":["password"]}))]);
        assert_eq!(initial_for_release(Some(&explicit_auth), false, true, false, false)["auth"]["on"], false);
        assert_eq!(initial_for_release(None, false, false, false, false)["files"]["on"], false);
        assert!(initial_for_release(None, false, false, true, false)["http"]["on"] == true);
        assert!(initial_for_release(None, false, false, false, true)["calls"]["on"] == true);
        assert!(artifact_uses_files([b"miniapp.files.upload".as_slice()]));
        assert!(!artifact_uses_files([b"/_konae/files/id".as_slice()]));
        assert!(sources_use_files([b"/_konae/files/id".as_slice()]));
        assert!(!artifact_uses_files([b"no file API".as_slice()]));
    }

    #[tokio::test]
    async fn module_state_survives_release_rewrite_and_export_import() {
        let source = std::env::temp_dir().join(format!("konae-modules-export-{}", uuid::Uuid::new_v4()));
        let target = std::env::temp_dir().join(format!("konae-modules-import-{}", uuid::Uuid::new_v4()));
        let mut before = Settings::new("app", "App", "app", &json!({"visibility":"public"}));
        before.modules.get_mut("seo").unwrap()["on"] = json!(true);
        before.modules.get_mut("seo").unwrap()["canonical"] = json!("path");
        before.modules.get_mut("files").unwrap()["on"] = json!(true);
        before.updated_at = 42;
        before.write(&source).await.unwrap();

        let deployment = before.clone().deployment(
            crate::Installed {
                hostname: "app.example.test".into(),
                created_at: 0,
                released_at: None,
                source_digest: None,
                actions: "{}".into(),
                artifact_version: "v1".into(),
                released: None,
            },
            "https://example.test",
        );
        let mut next = Settings::of(&deployment);
        preserve_release_state(&mut next, Some(Settings::read(&source, "app").unwrap()), None);
        assert_eq!(next.updated_at, 42);
        assert_eq!(next.modules["seo"]["on"], true);
        assert_eq!(next.modules["seo"]["canonical"], "path");
        assert_eq!(next.modules["files"]["on"], true);
        next.write(&source).await.unwrap();

        let exported = crate::sources::settings_for_export(&source, "app").await.unwrap();
        exported.write(&target).await.unwrap();
        let imported = Settings::read(&target, "app").unwrap();
        assert_eq!(imported.modules["seo"]["on"], true);
        assert_eq!(imported.modules["seo"]["canonical"], "path");
        let _ = std::fs::remove_dir_all(source);
        let _ = std::fs::remove_dir_all(target);
    }

    #[tokio::test]
    async fn set_then_read_returns_the_change_and_rejects_a_stale_expected_state() {
        let root = std::env::temp_dir().join(format!("konae-modules-set-{}", uuid::Uuid::new_v4()));
        let settings = Settings::new("app", "App", "app", &json!({"visibility":"public"}));
        settings.write(&root).await.unwrap();
        let expected = settings.modules["seo"].clone();
        set(&root, "app", "seo", Some(true), Some(&json!({"canonical":"path"})), Some(&expected)).await.unwrap();
        let changed = Settings::read(&root, "app").unwrap();
        let observed = changed.deployment(
            crate::Installed {
                hostname: "app.example.test".into(),
                created_at: 0,
                released_at: None,
                source_digest: None,
                actions: "{}".into(),
                artifact_version: "v1".into(),
                released: None,
            },
            "https://example.test",
        );
        let app_state = crate::AppState::for_test(&root);
        let observed = read(&app_state, &observed);
        assert_eq!(observed["modules"]["seo"]["state"]["on"], true);
        assert_eq!(observed["modules"]["seo"]["state"]["canonical"], "path");
        let error = set(&root, "app", "seo", Some(false), None, Some(&expected)).await.unwrap_err();
        let refusal = error.downcast_ref::<crate::refusal::Refusal>().unwrap();
        assert_eq!(refusal.code, "module.changed");
        assert_eq!(refusal.message, "Module seo changed since it was read. Read modules_read and try again.");
        assert_eq!(Settings::read(&root, "app").unwrap().modules["seo"], observed["modules"]["seo"]["state"]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn module_set_refuses_invalid_changes_without_saving_them() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-modules-refusals-{}", uuid::Uuid::new_v4()));
        Settings::new("app", "App", "app", &json!({"visibility":"public"})).write(&root).await?;
        set(&root, "app", "actions", Some(true), None, None).await?;
        let saved = Settings::read(&root, "app")?.modules;
        assert_eq!(saved["actions"]["on"], true);
        let sources = crate::layout::sources(&root, "app");
        std::fs::create_dir_all(&sources)?;
        std::fs::write(sources.join("schema.sql"), "CREATE TABLE notes (id INTEGER PRIMARY KEY);")?;
        let cases: Vec<Value> = serde_json::from_str(include_str!("../module-set-cases.json"))?;
        for case in cases {
            let module = case["module"].as_str().unwrap();
            let expected = case.get("expected").or_else(|| saved.get(module));
            let error = set(&root, "app", module, case["on"].as_bool(), case.get("options"), expected)
                .await
                .expect_err("the invalid change must be refused");
            let refusal = crate::refusal::of(&error).unwrap();
            assert_eq!(refusal.code, case["code"], "{}", case["case"]);
            assert_eq!(refusal.message, case["error"], "{}", case["case"]);
            assert_eq!(Settings::read(&root, "app")?.modules, saved);
        }
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn module_set_keeps_actions_on_for_enabled_dependents() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-module-dependencies-{}", uuid::Uuid::new_v4()));
        Settings::new("app", "App", "app", &json!({"visibility":"public"})).write(&root).await?;
        set(&root, "app", "actions", Some(true), None, None).await?;
        for dependent in ["http", "calls"] {
            set(&root, "app", dependent, Some(true), None, None).await?;
            let saved = Settings::read(&root, "app")?.modules;
            assert_eq!(saved[dependent]["on"], true);
            let error = set(&root, "app", "actions", Some(false), None, saved.get("actions")).await.unwrap_err();
            let refusal = crate::refusal::of(&error).unwrap();
            assert_eq!(refusal.code, "module.requires");
            assert_eq!(
                refusal.message,
                format!("Module actions is required by {dependent}, which is on. Turn {dependent} off first.")
            );
            assert_eq!(Settings::read(&root, "app")?.modules, saved);
            set(&root, "app", dependent, Some(false), None, saved.get(dependent)).await?;
        }
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn module_set_keeps_modules_used_by_published_actions() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-module-actions-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(crate::layout::private(&root, "app"))?;
        for (module, name, action, message) in [
            (
                "http",
                "hooks.receive",
                json!({"kind":"mutation","http":{"method":"POST","path":"/hooks"}}),
                "Module http is in use by action hooks.receive, which declares an HTTP route. Remove its route before turning it off.",
            ),
            (
                "calls",
                "notify.send",
                json!({"kind":"call","method":"POST","url":"https://example.test/hook","bindings":[]}),
                "Module calls is in use by action notify.send, which sends an outgoing call. Remove its call before turning it off.",
            ),
            (
                "search",
                "notes.find",
                json!({"kind":"query","access":"anonymous","statement":"SELECT rowid FROM __konae_fts_notes LIMIT 10","bindings":[]}),
                "Module search is in use by action notes.find. Remove its search query before turning it off.",
            ),
            (
                "mcp",
                "notes.mine",
                json!({"kind":"query","access":"authenticated","statement":"SELECT 1","bindings":[],"mcp":{"description":"Read notes"}}),
                "Module mcp is in use by the published app. Remove its use before turning it off.",
            ),
            (
                "actions",
                "notes.count",
                json!({"kind":"query","access":"anonymous","statement":"SELECT count(*) FROM notes","bindings":[]}),
                "Module actions is in use by actions.json, which declares Server Actions, HTTP routes, calls, schedules, notices, Signals or page paths, or by schema.sql or miniapp.actions. Remove those uses before turning it off.",
            ),
        ] {
            let mut settings = Settings::new("app", "App", "app", &json!({"visibility":"public"}));
            settings.modules = auth_enabled_defaults();
            for key in ["actions", module] {
                settings.modules.get_mut(key).unwrap()["on"] = json!(true);
            }
            settings.write(&root).await?;
            let installed = crate::Installed {
                hostname: "app.example.test".into(),
                created_at: 0,
                released_at: Some(1),
                source_digest: None,
                actions: json!({"version":1,"actions":{(name):action}}).to_string(),
                artifact_version: "v1".into(),
                released: None,
            };
            std::fs::write(crate::layout::record(&root, "app"), serde_json::to_vec(&installed)?)?;
            let published = settings.deployment(installed, "https://example.test");
            let saved = Settings::read(&root, "app")?;
            if module == "search" {
                std::fs::remove_file(crate::layout::record(&root, "app"))?;
            }
            let Err(error) = prepare_change(
                &root,
                saved,
                Some(&published),
                module,
                Some(false),
                None,
                published.modules.get(module),
            ) else {
                panic!("a published action needs {module}")
            };
            let refusal = crate::refusal::of(&error).unwrap();
            assert_eq!(refusal.code, "module.in-use", "{module}");
            assert_eq!(refusal.message, message, "{module}");
        }
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn module_set_refuses_turning_files_off_while_the_index_has_a_file() {
        let root = std::env::temp_dir().join(format!("konae-files-in-use-{}", uuid::Uuid::new_v4()));
        let mut settings = Settings::new("app", "App", "app", &json!({"visibility":"public"}));
        settings.modules.get_mut("files").unwrap()["on"] = json!(true);
        settings.write(&root).await.unwrap();
        let index = crate::layout::files(&root, "app");
        std::fs::create_dir_all(&index).unwrap();
        std::fs::write(index.join("index.json"), r#"[{"id":"file-1"}]"#).unwrap();
        let error = set(&root, "app", "files", Some(false), None, None).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Module files is in use by the published app. Remove its use before turning it off.")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_draft_ftps_change_does_not_remove_the_published_files_dependency() {
        let root = std::env::temp_dir().join(format!("konae-ftps-files-in-use-{}", uuid::Uuid::new_v4()));
        let mut settings = Settings::new("app", "App", "app", &json!({"visibility":"public"}));
        settings.modules.get_mut("files").unwrap()["on"] = json!(true);
        settings.released = Some(crate::ReleasedSettings {
            name: settings.name.clone(),
            slug: settings.slug.clone(),
            visibility: "public".into(),
            signup_policy: settings.signup_policy.clone(),
            sign_in_methods: settings.sign_in_methods.clone(),
            contact_email: None,
            manifest: json!({"ftps":{"version":1,"destinations":{"photos":{"kind":"member"}}}}),
            actions: String::new(),
            schema_sql: String::new(),
            schema_transforms: None,
            server: None,
            source_digest: None,
            artifact_digest: None,
            released_at: Some(1),
        });
        settings.write(&root).await.unwrap();
        let sources = crate::layout::sources(&root, "app");
        std::fs::create_dir_all(&sources).unwrap();
        std::fs::write(sources.join("ftp.json"), r#"{"version":1,"destinations":{"meters":{"kind":"device"}}}"#)
            .unwrap();
        std::fs::create_dir_all(crate::layout::dist(&root, "app")).unwrap();
        let error = set(&root, "app", "files", Some(false), None, None).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Module files is in use by the published app. Remove its use before turning it off.")
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
