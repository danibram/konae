use crate::{
    ActionDefinition, ActionProgram, AppState, Deployment,
    refusal::{Refusal, refuse},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};

pub(crate) const DECLARATION_FILE: &str = "files.json";
pub(crate) const MANIFEST_KEY: &str = "fileDestinations";
pub(crate) const FILE_DESTINATION: &str = "fileDestination";
const CODE: &str = "files.destination-invalid";
const DECLARATION_ERROR: &str = "files.json must declare version 1 and between 1 and 32 named destinations with an upload and a read query.";
const MAX_INPUT_BYTES: usize = 1024;
const QUERY_TIME: Duration = Duration::from_secs(1);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Destination {
    upload: String,
    read: String,
}

type Destinations = BTreeMap<String, Destination>;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DestinationRef {
    id: String,
    input: BTreeMap<String, Value>,
}

impl DestinationRef {
    pub(super) fn new(id: String, input: BTreeMap<String, Value>) -> Option<Self> {
        let binding = Self { id, input };
        binding.valid().then_some(binding)
    }

    fn valid(&self) -> bool {
        valid_id(&self.id)
            && self
                .input
                .values()
                .all(|value| !value.is_object() && !value.is_array())
            && serde_json::to_vec(&self.input).is_ok_and(|bytes| bytes.len() <= MAX_INPUT_BYTES)
    }
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(crate) fn valid_destination_reference(value: &Value) -> bool {
    serde_json::from_value::<DestinationRef>(value.clone()).is_ok_and(|reference| reference.valid())
}

pub(crate) fn manifest_uses_destinations(manifest: &Value) -> bool {
    manifest.get(MANIFEST_KEY).is_some()
}

fn parse_declaration(value: &Value) -> Option<Destinations> {
    let object = value.as_object()?;
    if object.len() != 2 || value["version"].as_f64() != Some(1.0) {
        return None;
    }
    let destinations =
        serde_json::from_value::<Destinations>(value["destinations"].clone()).ok()?;
    ((1..=32).contains(&destinations.len()) && destinations.keys().all(|id| valid_id(id)))
        .then_some(destinations)
}

fn policy_action<'a>(program: &'a ActionProgram, name: &str) -> Option<&'a ActionDefinition> {
    let action = program.actions.get(name)?;
    (action.kind == "query"
        && action.access == "authenticated"
        && action.page.is_none()
        && action
            .bindings
            .iter()
            .any(|binding| binding.source == "actor" && binding.field.as_deref() == Some("id"))
        && crate::functions::check_function_action("", name, action, program).is_ok())
    .then_some(action)
}

pub(crate) fn pin_destinations(
    manifest: &mut Value,
    source: Option<&str>,
    program: &ActionProgram,
) -> Result<(), Refusal> {
    let Some(source) = source else {
        if let Some(object) = manifest.as_object_mut() {
            object.remove(MANIFEST_KEY);
        }
        return Ok(());
    };
    let invalid = || refuse(CODE, DECLARATION_ERROR);
    if source.len() > 64 * 1024 {
        return Err(invalid());
    }
    let value = serde_json::from_str(source).map_err(|_| invalid())?;
    let destinations = parse_declaration(&value).ok_or_else(invalid)?;
    for (id, destination) in &destinations {
        for action in [&destination.upload, &destination.read] {
            if policy_action(program, action).is_none() {
                return Err(refuse(
                    CODE,
                    format!(
                        "Files destination {id} requires {action} to be an authenticated query with an actor ID binding and no external effects."
                    ),
                ));
            }
        }
    }
    manifest[MANIFEST_KEY] = json!({"version": 1, "destinations": destinations});
    Ok(())
}

pub(crate) fn require_destination_modules(
    modules: &BTreeMap<String, Value>,
) -> Result<(), Refusal> {
    crate::modules::require_on(modules, "files")?;
    crate::modules::check_requires(
        "files",
        "actions",
        crate::modules::is_on(modules, "actions"),
    )?;
    crate::modules::check_requires("files", "auth", crate::modules::is_on(modules, "auth"))
}

struct PolicyQueries {
    declarations: Destinations,
    program: ActionProgram,
    database: crate::app_recovery::ProtectedConnection,
}

impl PolicyQueries {
    fn new(root: &std::path::Path, deployment: &Deployment) -> Option<Self> {
        require_destination_modules(&deployment.modules).ok()?;
        let declarations = parse_declaration(&deployment.manifest[MANIFEST_KEY])?;
        let program = crate::action_shape::read(&deployment.actions).ok()?;
        let database =
            crate::app_recovery::open_read_only(&crate::layout::database(root, &deployment.id))
                .ok()?;
        let deadline = Instant::now() + QUERY_TIME;
        database.busy_timeout(Duration::from_millis(100)).ok()?;
        database
            .progress_handler(100, Some(move || Instant::now() >= deadline))
            .ok()?;
        Some(Self {
            declarations,
            program,
            database,
        })
    }

    fn query(&self, actor: &str, reference: &DestinationRef, upload: bool) -> Option<Value> {
        let destination = self.declarations.get(&reference.id)?;
        let name = if upload {
            &destination.upload
        } else {
            &destination.read
        };
        let action = policy_action(&self.program, name)?;
        let input = if upload {
            json!(reference.input)
        } else {
            let stored = action
                .bindings
                .iter()
                .filter_map(|binding| {
                    if binding.source != "input" {
                        return None;
                    }
                    let key = binding.key.as_ref()?;
                    Some((key.clone(), reference.input.get(key)?.clone()))
                })
                .collect::<serde_json::Map<String, Value>>();
            Value::Object(stored)
        };
        let params = crate::resolve_bindings(action, &input, Some(actor)).ok()?;
        let mut rows = crate::run_query_on_connection(&self.database, action, params).ok()?;
        (rows.len() == 1).then(|| rows.remove(0))
    }
}

pub(super) async fn upload_folder(
    state: &AppState,
    deployment: &Deployment,
    actor: &str,
    reference: &DestinationRef,
) -> Option<String> {
    let root = state.data_root.clone();
    let deployment = deployment.clone();
    let actor = actor.to_owned();
    let reference = reference.clone();
    tokio::task::spawn_blocking(move || {
        let queries = PolicyQueries::new(&root, &deployment)?;
        let row = queries.query(&actor, &reference, true)?;
        let folder = row["folder"]
            .as_str()
            .filter(|folder| super::valid_folder(folder))?;
        Some(folder.to_owned())
    })
    .await
    .ok()
    .flatten()
}

pub(super) async fn readable(
    state: &AppState,
    deployment: &Deployment,
    actor: &str,
    value: &Value,
) -> bool {
    let root = state.data_root.clone();
    let deployment = deployment.clone();
    let actor = actor.to_owned();
    let value = value.clone();
    tokio::task::spawn_blocking(move || {
        read_allowed(
            PolicyQueries::new(&root, &deployment).as_ref(),
            &actor,
            &value,
        )
    })
    .await
    .unwrap_or(false)
}

pub(super) async fn filter_readable(
    state: &AppState,
    deployment: &Deployment,
    actor: Option<&str>,
    mut files: Vec<Value>,
) -> Vec<Value> {
    if files
        .iter()
        .all(|file| file.get(FILE_DESTINATION).is_none())
    {
        return files;
    }
    let Some(actor) = actor else {
        files.retain(|file| file.get(FILE_DESTINATION).is_none());
        return files;
    };
    let root = state.data_root.clone();
    let deployment = deployment.clone();
    let actor = actor.to_owned();
    tokio::task::spawn_blocking(move || {
        let queries = PolicyQueries::new(&root, &deployment);
        let mut policies = HashMap::new();
        files.retain(|file| {
            file.get(FILE_DESTINATION).is_none_or(|value| {
                *policies
                    .entry(value.to_string())
                    .or_insert_with(|| read_allowed(queries.as_ref(), &actor, value))
            })
        });
        files
    })
    .await
    .unwrap_or_default()
}

fn read_allowed(queries: Option<&PolicyQueries>, actor: &str, value: &Value) -> bool {
    serde_json::from_value::<DestinationRef>(value.clone()).is_ok_and(|reference| {
        reference.valid()
            && queries.is_some_and(|queries| queries.query(actor, &reference, false).is_some())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_destination_declarations_match_shared_cases() {
        let fixtures: Value =
            serde_json::from_str(include_str!("../file-destinations-cases.json")).unwrap();
        let program = crate::action_shape::read(&fixtures["program"].to_string()).unwrap();
        for case in fixtures["cases"].as_array().unwrap() {
            let mut manifest = json!({});
            let result =
                pin_destinations(&mut manifest, Some(&case["value"].to_string()), &program);
            crate::refusal::assert_case(case, result);
        }
    }
}
