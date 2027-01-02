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
const DECLARATION_ERROR: &str =
    "files.json must declare version 1 and between 1 and 32 named destinations with an upload and a read query.";
const MAX_INPUT_BYTES: usize = 1024;
const QUERY_TIME: Duration = Duration::from_secs(1);
const LISTING_TIME: Duration = Duration::from_secs(10);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Destination {
    upload: String,
    read: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    retain: bool,
}

pub(super) fn retained(deployment: &Deployment, file: &Value) -> bool {
    file["retained"] == true
        || file[FILE_DESTINATION]["id"]
            .as_str()
            .is_some_and(|id| deployment.manifest[MANIFEST_KEY]["destinations"][id]["retain"] == true)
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
        crate::valid_component_id(&self.id)
            && self.input.values().all(|value| !value.is_object() && !value.is_array())
            && serde_json::to_vec(&self.input).is_ok_and(|bytes| bytes.len() <= MAX_INPUT_BYTES)
    }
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
    let destinations = serde_json::from_value::<Destinations>(value["destinations"].clone()).ok()?;
    ((1..=32).contains(&destinations.len()) && destinations.keys().all(|id| crate::valid_component_id(id)))
        .then_some(destinations)
}

fn policy_action<'a>(program: &'a ActionProgram, name: &str) -> Option<&'a ActionDefinition> {
    let action = program.actions.get(name)?;
    (action.kind == "query"
        && action.access == "authenticated"
        && action.page.is_none()
        && action.bindings.iter().any(|binding| binding.source == "actor" && binding.field.as_deref() == Some("id"))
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

pub(crate) fn require_destination_modules(modules: &BTreeMap<String, Value>) -> Result<(), Refusal> {
    crate::modules::require_on(modules, "files")?;
    crate::modules::check_requires("files", "actions", crate::modules::is_on(modules, "actions"))?;
    crate::modules::check_requires("files", "auth", crate::modules::is_on(modules, "auth"))
}

struct PolicyQueries {
    declarations: Destinations,
    program: ActionProgram,
    database: crate::app_recovery::ProtectedConnection,
    deadline: Instant,
}

impl PolicyQueries {
    fn new(root: &std::path::Path, deployment: &Deployment) -> anyhow::Result<Option<Self>> {
        if require_destination_modules(&deployment.modules).is_err() {
            return Ok(None);
        }
        let Some(declarations) = parse_declaration(&deployment.manifest[MANIFEST_KEY]) else { return Ok(None) };
        let Ok(program) = crate::action_shape::read(&deployment.actions) else { return Ok(None) };
        let database = crate::app_recovery::open_read_only(&crate::layout::database(root, &deployment.id))?;
        database.busy_timeout(Duration::from_millis(100))?;
        Ok(Some(Self { declarations, program, database, deadline: Instant::now() + LISTING_TIME }))
    }

    fn query(&self, actor: &str, reference: &DestinationRef, upload: bool) -> anyhow::Result<Option<Value>> {
        let Some(destination) = self.declarations.get(&reference.id) else { return Ok(None) };
        let name = if upload { &destination.upload } else { &destination.read };
        let Some(action) = policy_action(&self.program, name) else { return Ok(None) };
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
        let Ok(params) = crate::resolve_bindings(action, &input, Some(actor)) else { return Ok(None) };
        let deadline = self.deadline.min(Instant::now() + QUERY_TIME);
        self.database.progress_handler(100, Some(move || Instant::now() >= deadline))?;
        match crate::run_query_on_connection(&self.database, action, params) {
            Ok(mut rows) => Ok((rows.len() == 1).then(|| rows.remove(0))),
            Err(error) if crate::actions::database_unavailable(&error) || interrupted(&error) => Err(error),
            Err(_) => Ok(None),
        }
    }
}

fn interrupted(error: &anyhow::Error) -> bool {
    error.downcast_ref::<rusqlite::Error>().and_then(rusqlite::Error::sqlite_error_code)
        == Some(rusqlite::ErrorCode::OperationInterrupted)
}

pub(super) async fn upload_folder(
    state: &AppState,
    deployment: &Deployment,
    actor: &str,
    reference: &DestinationRef,
) -> anyhow::Result<Option<String>> {
    let root = state.data_root.clone();
    let deployment = deployment.clone();
    let actor = actor.to_owned();
    let reference = reference.clone();
    tokio::task::spawn_blocking(move || {
        let Some(queries) = PolicyQueries::new(&root, &deployment)? else { return Ok(None) };
        let row = queries.query(&actor, &reference, true)?;
        Ok(row
            .as_ref()
            .and_then(|row| row["folder"].as_str())
            .filter(|folder| super::valid_folder(folder))
            .map(str::to_owned))
    })
    .await?
}

pub(super) async fn readable(
    state: &AppState,
    deployment: &Deployment,
    actor: &str,
    value: &Value,
) -> anyhow::Result<bool> {
    let root = state.data_root.clone();
    let deployment = deployment.clone();
    let actor = actor.to_owned();
    let value = value.clone();
    tokio::task::spawn_blocking(move || read_allowed(PolicyQueries::new(&root, &deployment)?.as_ref(), &actor, &value))
        .await?
}

pub(super) async fn filter_readable(
    state: &AppState,
    deployment: &Deployment,
    actor: Option<&str>,
    mut files: Vec<Value>,
) -> anyhow::Result<Vec<Value>> {
    if files.iter().all(|file| file.get(FILE_DESTINATION).is_none()) {
        return Ok(files);
    }
    let Some(actor) = actor else {
        files.retain(|file| file.get(FILE_DESTINATION).is_none());
        return Ok(files);
    };
    let root = state.data_root.clone();
    let deployment = deployment.clone();
    let actor = actor.to_owned();
    tokio::task::spawn_blocking(move || {
        let queries = PolicyQueries::new(&root, &deployment)?;
        let mut policies = HashMap::<String, bool>::new();
        let mut visible = Vec::with_capacity(files.len());
        for file in files {
            let allowed = match file.get(FILE_DESTINATION) {
                None => true,
                Some(value) => {
                    let key = value.to_string();
                    match policies.get(&key) {
                        Some(allowed) => *allowed,
                        None => {
                            let allowed = read_allowed(queries.as_ref(), &actor, value)?;
                            policies.insert(key, allowed);
                            allowed
                        }
                    }
                }
            };
            if allowed {
                visible.push(file);
            }
        }
        Ok(visible)
    })
    .await?
}

fn read_allowed(queries: Option<&PolicyQueries>, actor: &str, value: &Value) -> anyhow::Result<bool> {
    let Ok(reference) = serde_json::from_value::<DestinationRef>(value.clone()) else { return Ok(false) };
    match queries.filter(|_| reference.valid()) {
        Some(queries) => Ok(queries.query(actor, &reference, false)?.is_some()),
        None => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_destination_declarations_match_shared_cases() {
        let fixtures: Value = serde_json::from_str(include_str!("../file-destinations-cases.json")).unwrap();
        let program = crate::action_shape::read(&fixtures["program"].to_string()).unwrap();
        for case in fixtures["cases"].as_array().unwrap() {
            let mut manifest = json!({});
            let result = pin_destinations(&mut manifest, Some(&case["value"].to_string()), &program);
            crate::refusal::assert_case(case, result);
        }
    }

    #[tokio::test]
    async fn a_permission_query_that_cannot_finish_is_an_error_and_not_a_shorter_list() {
        let root = std::env::temp_dir().join(format!("konae-destination-errors-{}", uuid::Uuid::new_v4()));
        let (state, _) = crate::tests::login_test_state(&root, "public").await;
        let mut deployment = state.deployments.read().await.values().next().unwrap().clone();
        let query = |statement: &str| {
            json!({
                "kind": "query", "access": "authenticated", "statement": statement,
                "bindings": [{"source": "input", "key": "caseId", "type": "string"}, {"source": "actor", "field": "id"}],
            })
        };
        deployment.actions = json!({"version": 1, "actions": {
            "cases.read": query("SELECT 1 AS allowed FROM access WHERE case_id=?1 AND member_id=?2 LIMIT 1"),
            "cases.slow": query("SELECT count(*) AS allowed FROM (WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n) SELECT i FROM n WHERE ?1<>?2) LIMIT 1"),
        }}).to_string();
        let database = crate::layout::database(&root, &deployment.id);
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch(
                "CREATE TABLE access(case_id TEXT, member_id TEXT); INSERT INTO access VALUES('open','ana');",
            )
            .unwrap();
        let file = |case: &str| {
            let reference = DestinationRef::new(
                "cases".into(),
                std::collections::BTreeMap::from([("caseId".to_owned(), json!(case))]).into_iter().collect(),
            )
            .unwrap();
            json!({"id": case, FILE_DESTINATION: serde_json::to_value(reference).unwrap()})
        };
        let mut listed = async |read: &str| {
            deployment.manifest[MANIFEST_KEY] =
                json!({"version": 1, "destinations": {"cases": {"upload": "cases.read", "read": read}}});
            filter_readable(&state, &deployment, Some("ana"), vec![file("open"), file("closed")]).await
        };
        assert_eq!(
            listed("cases.read").await.unwrap().iter().map(|file| file["id"].as_str().unwrap()).collect::<Vec<_>>(),
            ["open"]
        );
        assert!(listed("cases.slow").await.is_err());
        std::fs::write(&database, [b'x'; 8192]).unwrap();
        assert!(listed("cases.read").await.is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
