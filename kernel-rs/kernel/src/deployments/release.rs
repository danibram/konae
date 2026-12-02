use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::Result;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    AppState, DeployInput,
    copies, database_lock, deployment_url,
    error, file_store, find_project_deployment, folder, functions, http, initialize_database,
    layout, modules, open_auth, package, path,
    refusal, refusal_error, runtime, schema_change, size,
};
use super::failure::{FailureKind, ReleaseFailure, failed, refused};
use super::release_files::{remove_database_files, restore_database, stage_database, swap_database, write_artifact};
use super::records::Recorded;
use super::publication::{ProjectRelease, Publication};

/// Installs a release from its JSON payload: the project, the build and
/// what a first release imports.
pub async fn deploy(state: &AppState, body: &[u8]) -> Response {
    if body.len() > size::RELEASE_BYTES {
        return error(StatusCode::BAD_REQUEST, &size::release_refused(body.len()));
    }
    let input: DeployInput = match serde_json::from_slice(body).map_err(anyhow::Error::from).and_then(functions::parse_deploy_input) {
        Ok(value) => value,
        Err(error_value) => {
            if let Some(refused) = refusal::of(&error_value) { return refusal_error(refused); }
            return error(
                StatusCode::BAD_REQUEST,
                &format!("Invalid deployment: {error_value}"),
            );
        }
    };
    deploy_input(state, input).await
}

/// Installs a release and confirms its app cut before serving the new version.
pub async fn deploy_input(state: &AppState, input: DeployInput) -> Response {
    release_response(deploy_input_in(state, input, false, None).await)
}

pub async fn deploy_project(state: &AppState, input: DeployInput, project: ProjectRelease) -> Result<Value> {
    deploy_input_in(state, input, false, Some(project)).await.map_err(ReleaseFailure::into_error)
}

/// The owner import door calls this after checking its project permission and package.
pub async fn deploy_import_held(state: &AppState, input: DeployInput) -> Response {
    release_response(deploy_input_in(state, input, true, None).await)
}

type ReleaseResult = std::result::Result<Value, ReleaseFailure>;

fn release_response(result: ReleaseResult) -> Response {
    match result {
        Ok(receipt) => Json(json!({"result": receipt})).into_response(),
        Err(ReleaseFailure::Message(kind, message)) => {
            let status = match kind {
                FailureKind::Invalid => StatusCode::BAD_REQUEST,
                FailureKind::Conflict => StatusCode::CONFLICT,
                FailureKind::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
                FailureKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
            };
            error(status, &message)
        },
        Err(ReleaseFailure::Refused(refused)) => refusal_error(&refused),
    }
}

async fn deploy_input_in(state: &AppState, input: DeployInput, restoring_import: bool, project: Option<ProjectRelease>) -> ReleaseResult {
    if let Err(failure) = state.app_recovery.ensure_available(&input.project.id) {
        return failed(FailureKind::Unavailable, &failure.to_string());
    }
    if layout::private(&state.data_root, &input.project.id).join(crate::installation::source_objects::REBUILD_PENDING).exists() {
        return failed(FailureKind::Conflict, "Rebuild the recovered published app before publishing another version.");
    }
    let storage = match crate::app_recovery::StorageConfig::from_env() {
        Ok(config) => config.is_some(),
        Err(failure) => return failed(FailureKind::Unavailable, &failure.to_string()),
    };
    if storage && !crate::app_recovery::storage::valid_app_identity(&input.project.id) {
        return failed(FailureKind::Invalid, "This app ID is reserved by installation storage.");
    }
    let validation = if restoring_import { runtime::validate_import_release(state, &input, None).await }
        else { runtime::validate_release(state, &input, None).await };
    if let Err(error_value) = validation {
        return match refusal::of(&error_value) {
            Some(refusal) => refused(refusal),
            None => failed(FailureKind::Invalid, &error_value.to_string()),
        };
    }
    if input.artifact.version != 1
        || input.artifact.entrypoint != "index.html"
        || !input.artifact.files.contains_key("index.html")
    {
        return failed(FailureKind::Invalid, "Invalid Build Artifact.");
    }
    if input.visibility != "public" && input.visibility != "private" {
        return failed(
            FailureKind::Invalid,
            "Visibility must be public or private.",
        );
    }
    let prepared = match functions::prepare_artifact(state, input.server_artifact.as_ref()).await {
        Ok(prepared) => prepared,
        Err(error_value) => {
            if let Some(refusal) = crate::refusal::of(&error_value) {
                return refused(refusal);
            }
            return failed(FailureKind::Unavailable, &format!("Function preparation failed: {error_value:#}"));
        }
    };
    let _generation = state.copies.generations.read().await;
    let _release_guard = if restoring_import { None } else { Some(crate::AppLock::Publication.acquire(state, &input.project.id, true).await) };
    let validated = match super::validation::validate_candidate(state, &input, None, restoring_import).await {
        Ok(validated) => validated,
        Err(error_value) => return match refusal::of(&error_value) {
            Some(refusal) => refused(refusal),
            None => failed(FailureKind::Invalid, &error_value.to_string()),
        },
    };
    let existing = find_project_deployment(&*state.deployments.read().await, &input.project.id);
    let (hostname, _taking) = match existing.as_ref() {
        Some(item) => (item.hostname.clone(), None),
        None => {
            let (hostname, taking) = folder::free_hostname(state, &input.project.slug, &input.project.id).await;
            (hostname, Some(taking))
        }
    };
    let url = existing.as_ref().map(|item| item.url.clone())
        .unwrap_or_else(|| deployment_url(&state.public_origin, &hostname));
    let candidate = super::candidate::prepare_candidate(input, validated, existing.as_ref(), hostname, url, storage)?;
    let deployment = &candidate.deployment;
    let input = &candidate.input;
    let id = deployment.id.clone();
    let artifact_version = &deployment.artifact_version;
    let data = layout::data(&state.data_root, &id);
    if let Err(error_value) = tokio::fs::create_dir_all(&data).await {
        return failed(FailureKind::Internal, &error_value.to_string());
    }


    if let Err(error_value) = stage_local_artifact(&state, &id, &artifact_version, &candidate.artifact_files)
        .await
        .and_then(|()| release_step(&id, "stage_local_artifact"))
    {
        remove_staged_dist(&state, &id, &artifact_version).await;
        return failed(FailureKind::Internal, &error_value.to_string());
    }
    if let Err(e) = functions::stage(&staged_server(state, &id, &artifact_version), input.server_artifact.as_ref()).await.and_then(|()| release_step(&id, "stage_server")) {
        remove_staged_dist(state, &id, &artifact_version).await;
        return failed(FailureKind::Internal, &e.to_string());
    }
    let subject = format!("{id} revision {artifact_version}");
    let journal_release = || copies::Pending::begin(&state.data_root, &subject, copies::operation::PUBLISHING_APP);
    let initializes_stores = input.initial_package.is_some()
        || (modules::is_on(&deployment.modules, "actions") && !layout::database(&state.data_root, &id).exists())
        || (modules::is_on(&deployment.modules, "auth") && !layout::identity(&state.data_root, &id).exists());
    let preparing = if initializes_stores {
        match journal_release() {
            Ok(pending) => Some(pending),
            Err(e) => return failed(FailureKind::Internal, &e.to_string()),
        }
    } else { None };
    let mut notices = Vec::new();
    if let Some(package) = input.initial_package.as_ref() {
        if let Err(error_value) = package::install(&state, package, &id)
            .await
        {
            remove_staged_dist(&state, &id, &artifact_version).await;
            let _ = tokio::fs::remove_dir_all(&data).await;
            file_store::forget_deployment(state.files.store.as_ref(), &id).await;
            return failed(FailureKind::Invalid, &format!("Package import failed: {error_value:#}"));
        }

        match path::arrive(state, deployment, package.manifest.path.as_ref()).await {
            Ok(lines) => notices = lines,
            Err(error_value) => {
                remove_staged_dist(&state, &id, &artifact_version).await;
                let _ = tokio::fs::remove_dir_all(&data).await;
                return failed(FailureKind::Invalid, &format!("Package import failed: {error_value:#}"));
            }
        }
    }
    let db_path = layout::database(&state.data_root, &id);
    let schema = &deployment.released_schema;
    let actions_enabled = modules::is_on(&deployment.modules, "actions");
    if (actions_enabled || storage) && !db_path.exists() {
        if let Err(error_value) = initialize_database(&db_path) {
            remove_staged_dist(&state, &id, &artifact_version).await;
            return failed(
                FailureKind::Invalid,
                &format!("Database initialization failed: {error_value}"),
            );
        }
    }
    let identity_path = layout::identity(&state.data_root, &id);
    let identity = if !modules::is_on(&deployment.modules, "auth") || identity_path.exists() {
        Ok(())
    } else {
        open_auth(state, deployment).map(drop).map_err(|error_value| anyhow::anyhow!(error_value.to_string()))
    };
    if let Err(error_value) = identity.and_then(|()| if modules::is_on(&deployment.modules, "auth") { release_step(&id, "open_auth") } else { Ok(()) }) {
        remove_staged_dist(&state, &id, &artifact_version).await;
        return failed(FailureKind::Internal, &error_value.to_string());
    }


    // Static pages read under `serve:{id}` shared. Take it alone before the
    // database lock, because a page holds it while it waits for that lock.
    let serve_guard = crate::AppLock::Serving.acquire(state, &id, true).await;
    let database_guard = database_lock(&state, &id).await;
    let protected = state.app_recovery.protects(&id);
    if let Err(failure) = state.app_recovery.ensure_available(&id) {
        remove_staged_dist(state, &id, &artifact_version).await;
        return failed(FailureKind::Unavailable, &failure.to_string());
    }
    let staged_database = layout::private(&state.data_root, &id).join(format!("release-{artifact_version}.sqlite"));
    let candidate_transforms = candidate.transforms();
    let saved_transforms = std::fs::read_to_string(layout::sources(&state.data_root, &id).join("schema-transforms.json")).ok();
    let schema_unchanged = actions_enabled && existing.is_some() && db_path.exists()
        && existing.as_ref().is_some_and(|current| current.released_schema == *schema)
        && candidate_transforms == saved_transforms.as_deref();
    let staged = if schema_unchanged {
        Ok(schema_change::Change::default())
    } else if actions_enabled { stage_database(&db_path, &staged_database, schema, &candidate.program, candidate_transforms, input.schema_confirmation.as_deref())
    } else { Ok(schema_change::Change::default()) }
        .and_then(|change| release_step(&id, "schema_change").map(|()| change));
    let change = match staged {
        Ok(change) => change,
        Err(error_value) => {
            remove_database_files(&staged_database);
            remove_staged_dist(&state, &id, &artifact_version).await;
            return match refusal::of(&error_value) {
                Some(refusal) => refused(refusal),
                None => failed(FailureKind::Invalid, &format!("Schema update failed: {error_value}")),
            };
        }
    };

    let staged_sources = match candidate.stage_sources(&state.data_root).await {
        Ok(staged) => staged,
        Err(error_value) => {
            remove_database_files(&staged_database);
            remove_staged_dist(&state, &id, &artifact_version).await;
            return failed(FailureKind::Internal, &format!("The sources of this release could not be written beside app/: {error_value:#}"));
        }
    };
    if let Err(error_value) = release_step(&id, "stage_sources") {
        staged_sources.discard().await;
        remove_database_files(&staged_database);
        remove_staged_dist(&state, &id, &artifact_version).await;
        return failed(FailureKind::Internal, &error_value.to_string());
    }


    let recorded = Recorded::read(&state.data_root, &id).await;
    let replaced = layout::private(&state.data_root, &id).join(format!("release-{artifact_version}-replaced.sqlite"));
    let has_transformation_changes = change.transformations.as_ref().is_some_and(|items| !items.is_empty());
    let pending = match preparing {
        Some(pending) => pending,
        None => match journal_release() {
            Ok(pending) => pending,
            Err(e) => return failed(FailureKind::Internal, &e.to_string()),
        }
    };
    let changes_database = actions_enabled && (!change.statements.is_empty() || has_transformation_changes);
    let swapped = if !changes_database {
        remove_database_files(&staged_database);
        false
    } else if protected {
        false
    } else if let Err(error_value) = swap_database(&db_path, &staged_database, &replaced) {
        staged_sources.discard().await;
        remove_database_files(&staged_database);
        remove_staged_dist(&state, &id, &artifact_version).await;
        return failed(FailureKind::Internal, &format!("The changed database could not take the place of the live one: {error_value}"));
    } else {
        true
    };
    let undo_database = || {
        if swapped {
            if let Err(error_value) = restore_database(&db_path, &replaced) {
                eprintln!("Could not put back the database of {id} after a failed release: {error_value}");
            }
        }
    };
    if let Err(error_value) = async {
        candidate.record(&state.data_root).await?;
        release_step(&id, "persist_deployment")
    }.await
    {
        recorded.put_back().await;
        undo_database();
        staged_sources.discard().await;
        remove_database_files(&staged_database);
        remove_staged_dist(&state, &id, &artifact_version).await;
        return failed(FailureKind::Internal, &error_value.to_string());
    }


    let swapped_sources = match staged_sources.swap().await {
        Err(error_value) => Err((error_value, false)),
        Ok(()) => release_step(&id, "swap_sources").map_err(|error_value| (error_value, true)),
    };
    if let Err((error_value, swapped_app)) = swapped_sources {
        if swapped_app { staged_sources.put_back().await; } else { staged_sources.discard().await; }
        recorded.put_back().await;
        undo_database();
        remove_database_files(&staged_database);
        remove_staged_dist(&state, &id, &artifact_version).await;
        return failed(FailureKind::Internal, &format!("The new sources could not take the place of app/: {error_value:#}"));
    }
    let artifacts = match switch_artifacts(&state, &id, &artifact_version).await {
        Ok(artifacts) => artifacts,
        Err(error_value) => {
            staged_sources.put_back().await;
            recorded.put_back().await;
            undo_database();
            remove_database_files(&staged_database);
            remove_staged_dist(&state, &id, &artifact_version).await;
            return failed(FailureKind::Internal, &format!("The new files could not take the place of dist/: {error_value}"));
        }
    };
    let publication = async {
        let mut receipt = serde_json::to_value(deployment)?;
        if !notices.is_empty() {
            receipt["notices"] = json!(notices);
        }
        let pending = if storage || project.is_some() {
            let reference = crate::installation::source_objects::capture(&state.data_root, &id).await?;
            Some(Publication::prepare(&state.data_root, &id, reference.clone(), reference, project, receipt.clone())?)
        } else {
            None
        };
        Ok::<_, anyhow::Error>((receipt, pending))
    }.await;
    let (receipt, publication) = match publication {
        Ok(value) => value,
        Err(failure) => {
            let _ = artifacts.rollback().await;
            staged_sources.put_back().await;
            recorded.put_back().await;
            undo_database();
            remove_database_files(&staged_database);
            let _ = pending.finish();
            return failed(FailureKind::Unavailable, &format!("The release sources could not be confirmed: {failure:#}"));
        }
    };
    let confirmed = async {
        release_step(&id, "confirm_app_cut")?;
        if protected {
            if changes_database {
                state.app_recovery.replace_app_cut(&state.data_root, &id, state.files.store.as_ref(), &staged_database).await?;
            } else {
                state.app_recovery.publish_app_cut(&state.data_root, &id, state.files.store.as_ref()).await?;
            }
        } else if storage {
            crate::enroll_storage_app(state, &id).await?;
        }
        if let Some(publication) = publication {
            release_step(&id, "confirm_publication_catalogue")?;
            publication.confirm(state)?;
        }
        Ok::<(), anyhow::Error>(())
    }.await;
    if let Err(failure) = confirmed {
        if protected || storage { state.app_recovery.mark_unavailable(&id); }
        let _ = artifacts.rollback().await;
        staged_sources.put_back().await;
        recorded.put_back().await;
        if !state.app_recovery.protects(&id) { undo_database(); }
        remove_database_files(&staged_database);
        let _ = pending.finish();
        return failed(FailureKind::Unavailable, &format!("The release could not confirm its app state. Recover the app before serving it: {failure:#}"));
    }
    remove_database_files(&staged_database);
    state
        .deployments
        .write()
        .await
        .insert(deployment.hostname.clone(), deployment.clone());
    state.functions.retain_prepared(&id, prepared);
    drop(database_guard);
    if swapped {
        remove_database_files(&replaced);
    }
    staged_sources.finish().await;
    if let Err(e) = pending.finish() { return failed(FailureKind::Internal, &e.to_string()); }
    http::routes_published(deployment);
    drop(serve_guard);
    state.functions.release_changed(&id, &deployment.artifact_version).await;
    if input.initial_package.is_some() {
        modules::wake_durable_work(state, &id).await;
    }
    remove_stale_dist(&state, &id).await;
    Ok(receipt)
}

pub async fn stage_local_artifact(
    state: &AppState,
    id: &str,
    version: &str,
    files: &HashMap<String, Vec<u8>>,
) -> Result<()> {
    write_artifact(&staged_dist(state, id, version), files).await
}

/// Where a release's files wait until they become `dist/`.
pub fn staged_dist(state: &AppState, id: &str, version: &str) -> PathBuf {
    layout::private(&state.data_root, id).join(format!("dist-{version}"))
}

/// Moves the staged files into `dist/` and the previous ones aside, for
/// `remove_stale_dist` to delete. When the second move fails, the
/// previous files go back to `dist/`.
pub fn staged_server(state: &AppState, id: &str, version: &str) -> PathBuf {
    layout::private(&state.data_root, id).join(format!("server-{version}"))
}

pub async fn switch_dist(state: &AppState, id: &str, version: &str) -> std::io::Result<()> {
    switch_artifacts(state, id, version).await.map(|_| ())
}

struct ArtifactSwap {
    changed: Vec<(PathBuf, PathBuf, bool)>,
}

impl ArtifactSwap {
    async fn rollback(self) -> std::io::Result<()> {
        for (live, retired, existed) in self.changed.into_iter().rev() {
            let _ = tokio::fs::remove_dir_all(&live).await;
            if existed { tokio::fs::rename(retired, live).await?; }
        }
        Ok(())
    }
}

async fn switch_artifacts(state: &AppState, id: &str, version: &str) -> std::io::Result<ArtifactSwap> {
    let mut changed: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
    for (live, staged, label, step) in [
        (layout::dist(&state.data_root, id), staged_dist(state, id, version), "dist", "switch_dist"),
        (layout::server(&state.data_root, id), staged_server(state, id, version), "server", "switch_server"),
    ] {
        // Local static-only callers do not stage a server directory.
        if label == "server" && !staged.exists() { continue; }
        let retired = layout::private(&state.data_root, id).join(format!("{label}-retired-{}", Uuid::new_v4().simple()));
        let moved = async {
            let had_live = tokio::fs::try_exists(&live).await?;
            if had_live { tokio::fs::rename(&live, &retired).await?; }
            changed.push((live.clone(), retired.clone(), had_live));
            release_step(id, step).map_err(|e| std::io::Error::other(e.to_string()))?;
            tokio::fs::rename(&staged, &live).await
        }.await;
        if let Err(error) = moved {
            ArtifactSwap { changed }.rollback().await?;
            return Err(error);
        }
    }
    Ok(ArtifactSwap { changed })
}



#[cfg(test)]
pub(crate) static FAILING_RELEASE_STEPS: std::sync::Mutex<Vec<(String, &'static str)>> = std::sync::Mutex::new(Vec::new());

/// Fails a release at `step` when a test asked for it.
#[cfg(test)]
fn release_step(id: &str, step: &'static str) -> Result<()> {
    if FAILING_RELEASE_STEPS.lock().unwrap().iter().any(|(app, failing)| app == id && *failing == step) {
        anyhow::bail!("The test failed this release at {step}.");
    }
    Ok(())
}

#[cfg(not(test))]
fn release_step(_id: &str, _step: &'static str) -> Result<()> {
    Ok(())
}

/// Best-effort removal of a release that never went live.
pub async fn remove_staged_dist(state: &AppState, id: &str, version: &str) {
    let _ = tokio::fs::remove_dir_all(staged_dist(state, id, version)).await;
    let _ = tokio::fs::remove_dir_all(staged_server(state, id, version)).await;
}

/// Deletes the retired or staged release folders beside `dist/`. Failures
/// are logged because the new release is already live.
pub async fn remove_stale_dist(state: &AppState, id: &str) {
    if let Ok(mut entries) = tokio::fs::read_dir(layout::private(&state.data_root, id)).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            if !entry.file_name().to_str().is_some_and(|name| name.starts_with("dist-") || name.starts_with("server-")) {
                continue;
            }
            let removed = match entry.file_type().await {
                Ok(kind) if kind.is_dir() => tokio::fs::remove_dir_all(entry.path()).await,
                _ => tokio::fs::remove_file(entry.path()).await,
            };
            if let Err(error_value) = removed {
                eprintln!("Could not remove stale artifact {}: {error_value}", entry.path().display());
            }
        }
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;
    use crate::sources;
    use rusqlite::Connection;

    #[tokio::test]
    async fn failed_app_confirmation_restores_sources_build_rules_and_local_rows() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-release-confirm-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let state = AppState::for_test(&root);
        let id = "app_confirm_failure";
        let actions = json!({"version":1,"actions":{"notes.list":{"kind":"query","access":"anonymous","statement":"SELECT body FROM notes LIMIT 10","bindings":[]}}}).to_string();
        let mut input: DeployInput = serde_json::from_value(json!({
            "project":{"id":id,"name":"Published","slug":"confirmed","manifest":{"version":1,"routing":"pages"},
                "files":{"index.html":"<p>published</p>","schema.sql":"CREATE TABLE IF NOT EXISTS notes(body TEXT);","actions.json":actions}},
            "visibility":"public","initialModules":{"actions":{"on":true}},
            "artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<p>published</p>"}}
        }))?;
        let response = deploy_input(&state, input.clone()).await;
        crate::runtime::response_value(response).await?;
        let db_path = layout::database(&root, id);
        Connection::open(&db_path)?.execute("INSERT INTO notes VALUES('kept')", [])?;
        let settings_before = std::fs::read(layout::settings(&root, id))?;
        let record_before = std::fs::read(layout::record(&root, id))?;
        let source_before = sources::read(&root, id).await?;
        input.initial_modules = None;
        input.project.files.insert("schema.sql".into(), "CREATE TABLE IF NOT EXISTS notes(body TEXT, changed INTEGER DEFAULT 0);".into());
        input.project.files.insert("index.html".into(), "<p>unconfirmed source</p>".into());
        input.artifact.files.insert("index.html".into(), "<p>unconfirmed build</p>".into());
        FAILING_RELEASE_STEPS.lock().unwrap().push((id.into(), "confirm_app_cut"));
        let response = deploy_input(&state, input).await;
        FAILING_RELEASE_STEPS.lock().unwrap().retain(|(app, _)| app != id);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(std::fs::read(layout::settings(&root, id))?, settings_before);
        assert_eq!(std::fs::read(layout::record(&root, id))?, record_before);
        assert_eq!(sources::read(&root, id).await?, source_before);
        assert_eq!(std::fs::read_to_string(layout::dist(&root, id).join("index.html"))?, "<p>published</p>");
        let db = Connection::open(&db_path)?;
        assert_eq!(db.query_row("SELECT body FROM notes", [], |row| row.get::<_, String>(0))?, "kept");
        assert_eq!(db.query_row("SELECT COUNT(*) FROM pragma_table_info('notes')", [], |row| row.get::<_, u64>(0))?, 1);
        drop(db);
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }
}
