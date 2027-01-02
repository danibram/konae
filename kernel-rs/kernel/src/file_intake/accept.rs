use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{AppState, Deployment, app_data::database_lock, temporary::TemporaryFile};

pub const DECLARATION_FILE: &str = "file-intake.json";
pub const MAX_DECLARATION_BYTES: usize = 64 * 1024;
pub const MAX_SOURCES: usize = 32;
pub const MAX_CONSUMERS: usize = 32;
pub const MAX_PENDING_JOBS_PER_APP: usize = 1000;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub version: u64,
    pub sources: Vec<Source>,
    pub consumers: Vec<Consumer>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub id: String,
    pub version: u64,
    #[serde(default)]
    pub replay: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Consumer {
    pub id: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub publish: Vec<String>,
    #[serde(default = "empty_input")]
    pub input: Value,
}

fn empty_input() -> Value {
    serde_json::json!({})
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcceptOutcome {
    pub version_id: String,
    pub created: bool,
}

pub fn validate_declaration(raw: &str) -> Result<Declaration> {
    ensure!(raw.len() <= MAX_DECLARATION_BYTES, "file-intake.json exceeds 65536 bytes.");
    let declaration: Declaration = serde_json::from_str(raw).context("file-intake.json is not valid JSON.")?;
    ensure!(declaration.version == 1, "file-intake.json version must be 1.");
    ensure!(
        declaration.sources.len() <= MAX_SOURCES
            && (!declaration.sources.is_empty()
                || declaration.consumers.iter().any(|consumer| {
                    consumer.source.starts_with("files:")
                        || (consumer.function.is_some() && consumer.source.starts_with("ftps:"))
                })),
        "file-intake.json must declare between 1 and 32 sources."
    );
    ensure!(declaration.consumers.len() <= MAX_CONSUMERS, "file-intake.json may declare at most 32 consumers.");
    let mut sources = std::collections::HashSet::new();
    let mut email_addresses = std::collections::HashSet::new();
    for source in &declaration.sources {
        valid_id(&source.id, "source")?;
        ensure!(source.version == 1, "File intake source {} version must be 1.", source.id);
        ensure!(
            source.replay.is_empty() || source.replay == "delivery-key-or-current-path-sha256",
            "File intake source {} has an unsupported replay rule.",
            source.id
        );
        if let Some(address) = &source.email {
            ensure!(
                (1..=24).contains(&address.len())
                    && address.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
                "File intake source {} email must use 1 to 24 lowercase ASCII letters, digits or hyphens.",
                source.id
            );
            ensure!(email_addresses.insert(address), "File intake email address {address} is declared twice.");
            let mut consumers = declaration.consumers.iter().filter(|consumer| consumer.source == source.id);
            ensure!(
                consumers.next().is_some_and(|consumer| consumer.function.is_some() && consumer.action.is_none())
                    && consumers.next().is_none(),
                "File intake email source {} must have exactly one Function consumer.",
                source.id
            );
        }
        ensure!(sources.insert(source.id.as_str()), "file-intake.json declares source {} twice.", source.id);
    }
    let mut consumers = std::collections::HashSet::new();
    let raw: Value = serde_json::from_str(raw)?;
    for (position, consumer) in declaration.consumers.iter().enumerate() {
        valid_id(&consumer.id, "consumer")?;
        if raw["consumers"][position].get("publish").is_some() {
            ensure!(
                consumer.source.starts_with("files:")
                    && consumer.function.is_some()
                    && consumer.action.is_none()
                    && (1..=4).contains(&consumer.publish.len())
                    && consumer.publish.iter().collect::<std::collections::HashSet<_>>().len()
                        == consumer.publish.len()
                    && consumer.publish.iter().all(|name| name.len() <= 128
                        && name.split('.').count() == 2
                        && name.split('.').all(valid_component)),
                "File intake consumer {} must publish through 1 to 4 distinct mutations from a Files Function.",
                consumer.id
            );
        }
        if let Some(destination) = consumer.source.strip_prefix("files:") {
            valid_id(destination, "source")?;
            ensure!(
                !consumer.publish.is_empty() || (consumer.action.is_some() && consumer.function.is_none()),
                "File intake consumer {} must name an action for a Files destination.",
                consumer.id
            );
        } else if let Some(destination) = consumer.source.strip_prefix("ftps:") {
            valid_id(destination, "source")?;
            ensure!(
                consumer.function.is_some(),
                "File intake consumer {} must name a Function for an FTPS destination.",
                consumer.id
            );
        } else {
            valid_id(&consumer.source, "source")?;
            ensure!(
                sources.contains(consumer.source.as_str()),
                "File intake consumer {} names undeclared source {}.",
                consumer.id,
                consumer.source
            );
        }
        match (&consumer.action, &consumer.function) {
            (Some(action), None) => ensure!(
                action.len() <= 128 && action.split('.').count() == 2 && action.split('.').all(valid_component),
                "File intake consumer {} must name a declared mutation action.",
                consumer.id
            ),
            (None, Some(function)) => {
                ensure!(
                    valid_component(function) && function.as_bytes()[0].is_ascii_alphabetic(),
                    "File intake consumer {} must name a Function with access scheduled in functions.json. Check {function}.",
                    consumer.id
                );
                ensure!(
                    consumer.input.as_object().is_some_and(|input| input.is_empty()),
                    "File intake consumer {} cannot set input for a Function.",
                    consumer.id
                );
            }
            _ => anyhow::bail!("File intake consumer {} must declare exactly one of action or function.", consumer.id),
        }
        ensure!(consumers.insert(consumer.id.as_str()), "file-intake.json declares consumer {} twice.", consumer.id);
    }
    Ok(declaration)
}

pub(super) fn validate_consumer_action(
    consumer: &str,
    name: &str,
    action: &crate::actions::ActionDefinition,
) -> Result<()> {
    ensure!(action.kind == "mutation", "File intake consumer {consumer} action {name} must be a mutation.");
    ensure!(
        action.guard.is_none() && action.issue.is_none() && action.notify.is_none() && action.signal.is_none(),
        "File intake consumer {consumer} action cannot declare guard, issue, notify or signal."
    );
    ensure!(
        !action.bindings.iter().any(|binding| binding.source == "actor"),
        "File intake consumer {consumer} action cannot bind a human actor."
    );
    Ok(())
}

pub fn validate_consumers(declaration: &Declaration, program: &crate::actions::ActionProgram) -> Result<()> {
    for consumer in &declaration.consumers {
        for name in &consumer.publish {
            ensure!(
                program.actions.get(name).is_some_and(|action| action.access == "scheduled"
                    && validate_consumer_action(&consumer.id, name, action).is_ok()),
                "File intake consumer {} requires a scheduled SQL mutation for {name}.",
                consumer.id
            );
        }
        let Some(name) = &consumer.action else { continue };
        let action = program
            .actions
            .get(name)
            .with_context(|| format!("File intake consumer {} names missing action {}.", consumer.id, name))?;
        ensure!(
            !consumer.source.starts_with("files:") || action.access == "scheduled",
            "File intake consumer {} requires a scheduled Files action.",
            consumer.id
        );
        validate_consumer_action(&consumer.id, name, action)?;
        let allowed = action.input_keys().collect::<std::collections::HashSet<_>>();
        let input = consumer.input.as_object().context("File intake consumer input must be an object.")?;
        ensure!(
            !input.keys().any(|key| matches!(key.as_str(), "versionId" | "sourceId" | "path" | "sha256" | "size")),
            "File intake consumer {} input uses a reserved version field.",
            consumer.id
        );
        ensure!(
            input.keys().all(|key| allowed.contains(key.as_str())),
            "File intake consumer {} input has an undeclared action field.",
            consumer.id
        );
        for binding in action.inputs() {
            if let Some(key) = binding.key.as_deref() {
                let supplied_by_version = matches!(key, "versionId" | "sourceId" | "path" | "sha256" | "size");
                ensure!(
                    binding.nullable || input.contains_key(key) || supplied_by_version,
                    "File intake consumer {} does not supply action input {key}.",
                    consumer.id
                );
            }
        }
    }
    Ok(())
}

pub fn validate_function_consumers(
    declaration: &Declaration,
    functions: Option<&crate::functions::Manifest>,
    ftps: Option<&crate::ftps_declaration::Declaration>,
) -> Result<()> {
    for consumer in &declaration.consumers {
        let Some(name) = &consumer.function else { continue };
        validate_function_target(&consumer.id, name, functions)?;
        if !consumer.publish.is_empty() {
            ensure!(
                functions
                    .and_then(|m| m.functions.get(name))
                    .is_some_and(|f| f.actions.is_empty() && f.operations.iter().all(|op| op == "ocr.scan")),
                "File intake consumer {} may only compute a result with optional ocr.scan.",
                consumer.id
            );
        }
        if let Some(id) = consumer.source.strip_prefix("ftps:") {
            ensure!(
                ftps.and_then(|declaration| declaration.destinations.get(id))
                    .is_some_and(|destination| destination.kind == crate::ftps_declaration::DestinationKind::Device),
                "File intake consumer {} must name an FTPS device destination. Check {id}.",
                consumer.id
            );
        }
    }
    Ok(())
}

fn validate_function_target(consumer: &str, name: &str, manifest: Option<&crate::functions::Manifest>) -> Result<()> {
    ensure!(
        manifest
            .and_then(|manifest| manifest.functions.get(name))
            .is_some_and(|function| function.access == "scheduled"),
        "File intake consumer {consumer} must name a Function with access scheduled in functions.json. Check {name}."
    );
    Ok(())
}

pub(super) use crate::valid_component_id as valid_component;

fn valid_id(value: &str, kind: &str) -> Result<()> {
    ensure!(valid_component(value), "File intake {kind} ID must use 1 to 64 ASCII letters, digits, '_' or '-'.");
    Ok(())
}

pub async fn accept_staged(
    state: &AppState,
    deployment: &Deployment,
    source_id: &str,
    staged_bytes: &Path,
    relative_path: &str,
    delivery_key: Option<&str>,
) -> Result<AcceptOutcome> {
    ensure!(state.execution_mode.is_test(), "Kernel test controls require KONAE_EXECUTION_MODE=test.");
    ensure!(
        crate::modules::is_on(&deployment.modules, "file-intake"),
        "Turn on the file-intake module before accepting files."
    );
    accept_declared_staged(state, deployment, source_id, staged_bytes, relative_path, delivery_key, async { Ok(()) })
        .await
}

pub(crate) async fn accept_declared_staged(
    state: &AppState,
    deployment: &Deployment,
    source_id: &str,
    staged_bytes: &Path,
    relative_path: &str,
    delivery_key: Option<&str>,
    authorize: impl Future<Output = Result<()>> + Send,
) -> Result<AcceptOutcome> {
    let _app_handle = state.open_app(&deployment.id).await?;
    accept_declared_staged_held(state, deployment, source_id, staged_bytes, relative_path, delivery_key, authorize)
        .await
}

pub(crate) async fn accept_declared_staged_held(
    state: &AppState,
    deployment: &Deployment,
    source_id: &str,
    staged_bytes: &Path,
    relative_path: &str,
    delivery_key: Option<&str>,
    authorize: impl Future<Output = Result<()>> + Send,
) -> Result<AcceptOutcome> {
    accept(state, deployment, IntakeSource::Declared(source_id), staged_bytes, relative_path, delivery_key, authorize)
        .await
}

pub(crate) async fn accept_legacy_ftps_staged_held(
    state: &AppState,
    binding: crate::ftps::LegacyIntakeBinding<'_>,
    staged_bytes: &Path,
    relative_path: &str,
) -> Result<AcceptOutcome> {
    let (deployment, source_id) = binding.target();
    accept_declared_staged_held(state, deployment, source_id, staged_bytes, relative_path, None, async { Ok(()) }).await
}

pub async fn accept_ftps_staged(
    state: &AppState,
    deployment: &Deployment,
    destination: &str,
    staged_bytes: &Path,
    relative_path: &str,
    upload_id: &str,
    authorize: impl Future<Output = Result<()>> + Send,
) -> Result<AcceptOutcome> {
    accept(state, deployment, IntakeSource::Ftps(destination), staged_bytes, relative_path, Some(upload_id), authorize)
        .await
}

#[derive(Clone, Copy)]
pub(super) enum IntakeSource<'a> {
    Declared(&'a str),
    DeclaredDuringRequest(&'a str, &'a crate::server::Operation),
    Email(&'a str, Option<&'a crate::server::Operation>),
    Ftps(&'a str),
}

enum SavedConsumer {
    Action { name: String, input: String, definition: String },
    Function { name: String },
}

pub(super) const FUNCTION_JOBS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS __konae_intake_function_jobs (
  job_id TEXT PRIMARY KEY REFERENCES __konae_intake_jobs(id),
  function_name TEXT NOT NULL,
  release_id TEXT NOT NULL,
  started_at INTEGER,
  finished_at INTEGER,
  status INTEGER,
  outcome TEXT,
  reason TEXT
) WITHOUT ROWID";

impl IntakeSource<'_> {
    fn resolve(&self, admitted: &Deployment, active: &Deployment) -> Result<(Source, Vec<Consumer>)> {
        match self {
            Self::Declared(id) | Self::DeclaredDuringRequest(id, _) | Self::Email(id, _) => {
                let (source, consumers) = declared_source(active, id)?;
                ensure!(
                    source.email.is_some() == matches!(self, Self::Email(_, _)),
                    "File intake source {id} requires its declared event type."
                );
                Ok((source, consumers))
            }
            Self::Ftps(id) => {
                use crate::ftps_declaration::{DestinationKind, published_destination};
                let destination = published_destination(active, id);
                ensure!(
                    destination.as_ref().is_some_and(|destination| destination.kind == DestinationKind::Device)
                        && destination == published_destination(admitted, id),
                    "The published FTPS destination changed."
                );
                Ok((
                    Source { id: format!("ftps:{id}"), version: 1, replay: String::new(), email: None },
                    if crate::modules::is_on(&active.modules, "file-intake")
                        && active.manifest.get("fileIntake").is_some()
                    {
                        declaration(active)?.consumers
                    } else {
                        Vec::new()
                    },
                ))
            }
        }
    }
}

pub(super) fn declared_source(active: &Deployment, id: &str) -> Result<(Source, Vec<Consumer>)> {
    ensure!(
        crate::modules::is_on(&active.modules, "file-intake"),
        "Turn on the file-intake module before accepting files."
    );
    let declaration = declaration(active)?;
    let source = declaration
        .sources
        .into_iter()
        .find(|source| source.id == id)
        .with_context(|| format!("App {} has no declared file intake source {id}.", active.id))?;
    Ok((source, declaration.consumers))
}

pub(super) async fn current_deployment(state: &AppState, deployment: &Deployment) -> Result<Deployment> {
    crate::deployments::deployment_at_release(state, deployment)
        .await
        .context("File intake caller did not resolve the current app Deployment.")
}

pub(super) async fn accept(
    state: &AppState,
    deployment: &Deployment,
    intake_source: IntakeSource<'_>,
    staged_bytes: &Path,
    relative_path: &str,
    delivery_key: Option<&str>,
    authorize: impl Future<Output = Result<()>> + Send,
) -> Result<AcceptOutcome> {
    state.app_recovery.ensure_available(&deployment.id)?;
    let path = normalize_relative_path(relative_path)?;
    let file_limit = match intake_source {
        IntakeSource::Email(_, _) => super::email::event_byte_limit(&state.files.limits),
        _ => state.files.limits.max_file_bytes,
    };
    let metadata = tokio::fs::metadata(staged_bytes).await.context("The staged intake file cannot be read.")?;
    ensure!(
        metadata.is_file() && metadata.len() > 0 && metadata.len() <= file_limit,
        "File intake bytes must be between 1 byte and {file_limit} bytes."
    );
    let staging = state.data_root.join("transfers");
    tokio::fs::create_dir_all(&staging).await?;
    let frozen_path = staging.join(format!(".intake-{}", uuid::Uuid::new_v4()));
    let (_frozen, mut target) = TemporaryFile::create_async(frozen_path.clone()).await?;
    let mut source_file = tokio::fs::File::open(staged_bytes).await?.take(metadata.len().saturating_add(1));
    let copied = tokio::io::copy(&mut source_file, &mut target).await?;
    target.flush().await?;
    drop(target);
    ensure!(copied == metadata.len(), "The staged intake file changed while it was being read.");
    let checksum_path = frozen_path.clone();
    let (size, digest) = tokio::task::spawn_blocking(move || crate::copies::checksum_file(&checksum_path)).await??;
    let operation = match &intake_source {
        IntakeSource::DeclaredDuringRequest(_, operation) | IntakeSource::Email(_, Some(operation)) => {
            operation.0.clone()
        }
        _ => std::sync::Arc::new(state.copies.operations.clone().read_owned().await),
    };
    let write = database_lock(state, &deployment.id).await;
    ensure!(
        crate::maintenance::pause(&state.data_root, &deployment.id).is_none(),
        "File intake is paused while the app is in maintenance."
    );
    let active = current_deployment(state, deployment).await?;
    let (source, consumers) = intake_source.resolve(deployment, &active)?;
    let source_id = source.id.as_str();
    let delivery_scope = match intake_source {
        IntakeSource::Email(_, _) => "email:inbound",
        _ => source_id,
    };
    if let Some(key) = delivery_key {
        ensure!(
            !key.is_empty() && key.len() <= 512 && !key.bytes().any(|byte| byte.is_ascii_control()),
            "File intake delivery key must contain 1 to 512 non-control bytes."
        );
    }
    let database = crate::layout::database(&state.data_root, &deployment.id);
    let durable = state.app_recovery.database(&deployment.id);
    let connection = match durable.as_ref() {
        Some(durable) => {
            let connection = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let has_schema: bool = crate::exact_table_exists(&connection, "__konae_intake_versions")?;
            if !has_schema {
                durable.write(|tx| ensure_schema(tx)).await?;
            }
            connection
        }
        None => {
            let connection = Connection::open(&database)
                .with_context(|| format!("Cannot open app database for {}.", deployment.id))?;
            ensure_schema(&connection)?;
            connection
        }
    };

    let replay = if let Some(key) = delivery_key {
        let previous: Option<(String, String, String)> = connection
            .query_row(
                "SELECT version_id, sha256, path FROM __konae_intake_deliveries WHERE source_id=?1 AND delivery_key=?2",
                params![delivery_scope, key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        previous.map(|(version_id, old_digest, old_path)| (version_id, old_digest == digest && old_path == path))
    } else {
        let previous: Option<(String, String)> = connection
            .query_row(
                "SELECT version_id, sha256 FROM __konae_intake_current WHERE source_id=?1 AND path=?2",
                params![source_id, path],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        previous.filter(|(_, old_digest)| *old_digest == digest).map(|(version_id, _)| (version_id, true))
    };
    if let Some((version_id, matches)) = replay {
        authorize.await?;
        ensure!(matches, "File intake delivery key was reused for different bytes or a different path.");
        drop(connection);
        state.app_recovery.verify_available(&deployment.id).await?;
        return Ok(AcceptOutcome { version_id, created: false });
    }

    let used = crate::modules::blob_bytes(&state.data_root, &deployment.id)?;
    ensure!(
        used.saturating_add(size) <= state.files.limits.quota_bytes,
        "File intake exceeds the app's {} byte file quota.",
        state.files.limits.quota_bytes
    );
    let consumers = consumers.into_iter().filter(|consumer| consumer.source == source_id).collect::<Vec<_>>();
    let mut jobs = Vec::with_capacity(consumers.len());
    if !consumers.is_empty() {
        let pending: usize = connection.query_row(
            "SELECT count(*) FROM __konae_intake_jobs WHERE state IN ('pending','leased')",
            [],
            |row| row.get(0),
        )?;
        ensure!(
            pending.saturating_add(consumers.len()) <= MAX_PENDING_JOBS_PER_APP,
            "File intake already has 1000 pending consumer jobs for this app."
        );
        for consumer in consumers {
            let target = if let Some(name) = consumer.function {
                crate::modules::require_on(&active.modules, "functions")?;
                validate_function_target(&consumer.id, &name, active.server.as_ref().map(|server| &server.manifest))?;
                ensure!(
                    size <= crate::functions::http::MAX_FUNCTION_BODY_BYTES as u64,
                    "File intake exceeds the maximum Function request body size."
                );
                SavedConsumer::Function { name }
            } else {
                let name = consumer.action.context("File intake consumer has no target.")?;
                let program = serde_json::from_str::<Value>(&active.actions)?;
                let action = program
                    .get("actions")
                    .and_then(Value::as_object)
                    .and_then(|actions| actions.get(&name))
                    .with_context(|| {
                    format!("File intake consumer {} names missing action {name}.", consumer.id)
                })?;
                let definition = serde_json::to_string(action)?;
                let parsed = serde_json::from_str(&definition)?;
                validate_consumer_action(&consumer.id, &name, &parsed)?;
                SavedConsumer::Action { name, input: serde_json::to_string(&consumer.input)?, definition }
            };
            jobs.push((consumer.id, target));
        }
    }
    authorize.await?;
    let version_id = uuid::Uuid::new_v4().to_string();
    let store = &state.files.store;
    store.put(&deployment.id, &version_id, &frozen_path).await.context("The intake blob could not be staged.")?;
    let has_jobs = !jobs.is_empty();
    let committed_id = version_id.clone();
    let delivery_scope = delivery_scope.to_owned();
    let source_id = source.id;
    let function_input = if source.email.is_some() { r#"{"event":"email"}"# } else { "{}" };
    let release_id = active.artifact_version;
    let delivery_key = delivery_key.map(str::to_owned);
    let commit = move |transaction: &rusqlite::Transaction<'_>| -> Result<()> {
        let now = crate::now_ms() as i64;
        transaction.execute(
            "INSERT INTO __konae_intake_versions(id,source_id,source_version,path,sha256,size,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![committed_id, source_id, source.version as i64, path, digest, size as i64, now],
        )?;
        if let Some(key) = delivery_key {
            transaction.execute(
                "INSERT INTO __konae_intake_deliveries(source_id,delivery_key,version_id,sha256,path) VALUES(?1,?2,?3,?4,?5)",
                params![delivery_scope, key, committed_id, digest, path],
            )?;
        }
        transaction.execute(
            "INSERT INTO __konae_intake_current(source_id,path,version_id,sha256) VALUES(?1,?2,?3,?4) ON CONFLICT(source_id,path) DO UPDATE SET version_id=excluded.version_id,sha256=excluded.sha256",
            params![source_id, path, committed_id, digest],
        )?;
        for (consumer, target) in jobs {
            let id = uuid::Uuid::new_v4().to_string();
            let (action, input, definition) = match &target {
                SavedConsumer::Action { name, input, definition } => {
                    (name.as_str(), input.as_str(), definition.as_str())
                }
                SavedConsumer::Function { .. } => ("", function_input, "{}"),
            };
            transaction.execute(
                "INSERT INTO __konae_intake_jobs(id,version_id,consumer_id,action,input,action_json,state,next_attempt_at,created_at) VALUES(?1,?2,?3,?4,?5,?6,'pending',?7,?7)",
                params![id, committed_id, consumer, action, input, definition, now],
            )?;
            if let SavedConsumer::Function { name } = target {
                transaction.execute_batch(FUNCTION_JOBS_SCHEMA)?;
                transaction.execute(
                    "INSERT INTO __konae_intake_function_jobs(job_id,function_name,release_id) VALUES(?1,?2,?3)",
                    params![id, name, release_id],
                )?;
            }
        }
        Ok(())
    };
    let committed: Result<()> = async {
        if durable.is_some() {
            drop(connection);
            let wake = if has_jobs {
                crate::installation::app_wakes::reserve(
                    state,
                    crate::execution::WorkResource::FileIntake,
                    &deployment.id,
                )
                .await?
            } else {
                None
            };
            let state = state.clone();
            let app = deployment.id.clone();
            let blob = crate::modules::BlobReference { id: version_id.clone(), size, module: "file-intake".to_owned() };
            tokio::spawn(async move {
                let (_operation, _write, _wake) = (operation, write, wake);
                let staged_id = blob.id.clone();
                state
                    .app_recovery
                    .commit_blob_change(
                        &state.data_root,
                        &app,
                        state.files.store.as_ref(),
                        crate::app_recovery::repository::BlobChange {
                            new_blob: Some(blob),
                            files_index: None,
                            staged: crate::app_recovery::repository::Staged::File(&staged_id, _frozen.path()),
                        },
                        commit,
                    )
                    .await?;
                if has_jobs {
                    state.dispatcher.wake(crate::execution::WorkResource::FileIntake, app);
                }
                Ok(())
            })
            .await?
        } else {
            let (_operation, _write) = (operation, write);
            let transaction = connection.unchecked_transaction()?;
            commit(&transaction)?;
            transaction.commit()?;
            Ok(())
        }
    }
    .await;
    if let Err(error) = committed {
        if durable.is_none()
            && let Err(failure) = store.delete(&deployment.id, &version_id).await
        {
            eprintln!("Uncommitted file intake blob {version_id} could not be deleted: {failure:#}");
        }
        return Err(error).context("The intake version could not be committed.");
    }
    if has_jobs && durable.is_none() {
        state.dispatcher.wake(crate::execution::WorkResource::FileIntake, deployment.id.clone());
    }
    Ok(AcceptOutcome { version_id, created: true })
}

pub(super) fn declaration(deployment: &Deployment) -> Result<Declaration> {
    let value = deployment
        .manifest
        .get("fileIntake")
        .context("The active Deployment has no pinned file-intake.json declaration.")?;
    validate_declaration(&serde_json::to_string(value)?)
}

pub fn normalize_relative_path(path: &str) -> Result<String> {
    crate::check_intake_path(Some(path), "File intake path")?;
    Ok(path.to_owned())
}

pub(super) fn ensure_schema(connection: &Connection) -> Result<()> {
    connection.execute_batch(include_str!("schema.sql"))?;
    Ok(())
}
