use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::Result;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use uuid::Uuid;

use super::failure::{FailureKind, ReleaseFailure, failed, refused};
use super::publication::{ProjectRelease, Publication};
use super::records::Recorded;
use super::release_files::{remove_database_files, restore_database, stage_database, swap_database, write_artifact};
use super::validation::{ReleaseValidation, validate_candidate};
use crate::{
    AppState, DeployInput, copies, deployment_url, error, file_store, find_project_deployment, folder, functions, http,
    initialize_database, layout, modules, open_auth, package, path, refusal, refusal_error, schema_change, size,
};

pub async fn deploy(state: &AppState, body: &[u8]) -> Response {
    if let Err(message) = size::check_release_json_bytes(body.len() as u64) {
        return error(StatusCode::BAD_REQUEST, &message);
    }
    let input: DeployInput =
        match serde_json::from_slice(body).map_err(anyhow::Error::from).and_then(functions::parse_deploy_input) {
            Ok(value) => value,
            Err(error_value) => {
                if let Some(refused) = refusal::of(&error_value) {
                    return refusal_error(refused);
                }
                return error(StatusCode::BAD_REQUEST, &format!("Invalid deployment: {error_value}"));
            }
        };
    deploy_input(state, input).await
}

pub async fn deploy_input(state: &AppState, input: DeployInput) -> Response {
    release_response(deploy_input_in(state, input, ReleaseEntry::Publish(None)).await)
}

pub async fn deploy_project(state: &AppState, input: DeployInput, project: ProjectRelease) -> Result<Value> {
    deploy_input_in(state, input, ReleaseEntry::Publish(Some(project))).await.map_err(ReleaseFailure::into_error)
}

pub async fn deploy_import_held(state: &AppState, input: DeployInput) -> Response {
    release_response(deploy_input_in(state, input, ReleaseEntry::HeldImport).await)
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
        }
        Err(ReleaseFailure::Refused(refused)) => refusal_error(&refused),
    }
}

pub(crate) async fn deploy_import_in_switch(
    state: &AppState,
    release: crate::import::ImportRelease,
    switch: &crate::app_data::ReleaseSwitch,
    journal: &crate::import::LocalImport,
) -> Result<Value> {
    let crate::import::ImportRelease { input, owner, revision, metadata } = release;
    deploy_input_in(state, input, ReleaseEntry::ConfirmImport { switch, journal, owner, revision, metadata })
        .await
        .map_err(ReleaseFailure::into_error)
}

enum ReleaseEntry<'a> {
    Publish(Option<ProjectRelease>),
    HeldImport,
    ConfirmImport {
        switch: &'a crate::app_data::ReleaseSwitch,
        journal: &'a crate::import::LocalImport,
        owner: String,
        revision: u64,
        metadata: Value,
    },
}

/// A release or an import can close an app and never opens one. Its owner may have made it private after the folder was last read.
pub async fn keep_private(state: &AppState, input: &mut DeployInput) {
    let live = find_project_deployment(&*state.deployments.read().await, &input.project.id);
    if !live.is_some_and(|app| crate::is_private(&app)) {
        return;
    }
    if input.visibility == "public" {
        input.visibility = "private".to_owned();
        input.project.manifest["visibility"] = Value::String("private".to_owned());
    }
    if let Some(released) = &mut input.initial_released {
        released.visibility = "private".to_owned();
    }
}

#[derive(Default)]
struct ReleaseJournal {
    pending: Option<copies::Pending>,
    unrestored: bool,
}

impl ReleaseJournal {
    fn begin(&mut self, root: &std::path::Path, subject: &str) -> Result<()> {
        if self.pending.is_none() {
            self.pending = Some(copies::Pending::begin(root, subject, copies::operation::PUBLISHING_APP)?);
        }
        Ok(())
    }

    fn finish(&mut self, id: &str) {
        if let Some(pending) = self.pending.take()
            && let Err(error) = pending.finish()
        {
            eprintln!("Could not retire publication record for {id}. {error:#}");
        }
    }
}

async fn deploy_input_in(state: &AppState, input: DeployInput, entry: ReleaseEntry<'_>) -> ReleaseResult {
    let id = input.project.id.clone();
    let mut journal = ReleaseJournal::default();
    let outcome = Box::pin(release_in(state, input, entry, &mut journal)).await;
    if outcome.is_err() && !journal.unrestored {
        journal.finish(&id);
    }
    outcome
}

async fn release_in(
    state: &AppState,
    mut input: DeployInput,
    entry: ReleaseEntry<'_>,
    release_journal: &mut ReleaseJournal,
) -> ReleaseResult {
    let (validation, project, import) = match entry {
        ReleaseEntry::Publish(project) => (ReleaseValidation::Publish, project, None),
        ReleaseEntry::HeldImport => (ReleaseValidation::HeldImport, None, None),
        ReleaseEntry::ConfirmImport { switch, journal, owner, revision, metadata } => {
            (ReleaseValidation::HeldImport, None, Some((switch, journal, owner, revision, metadata)))
        }
    };
    if let Err(failure) = state.app_recovery.ensure_available(&input.project.id) {
        return failed(FailureKind::Unavailable, &failure.to_string());
    }
    if layout::private(&state.data_root, &input.project.id)
        .join(crate::installation::source_objects::REBUILD_PENDING)
        .exists()
    {
        return failed(FailureKind::Conflict, "Rebuild the recovered published app before publishing another version.");
    }
    let storage = match crate::app_recovery::StorageConfig::from_env() {
        Ok(config) => config.is_some(),
        Err(failure) => return failed(FailureKind::Unavailable, &failure.to_string()),
    };
    if storage && !crate::app_recovery::storage::valid_app_identity(&input.project.id) {
        return failed(FailureKind::Invalid, "This app ID is reserved by installation storage.");
    }
    validate_candidate(state, &input, None, validation).await.map_err(ReleaseFailure::invalid_candidate)?;
    crate::artifact::check_entry(&input.artifact).map_err(ReleaseFailure::invalid_candidate)?;
    if input.visibility != "public" && input.visibility != "private" {
        return failed(FailureKind::Invalid, "Visibility must be public or private.");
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
    let _release_guard = match validation {
        ReleaseValidation::Publish => Some(crate::AppLock::Publication.acquire(state, &input.project.id, true).await),
        ReleaseValidation::HeldImport => None,
    };
    keep_private(state, &mut input).await;
    let validated =
        validate_candidate(state, &input, None, validation).await.map_err(ReleaseFailure::invalid_candidate)?;
    let existing = find_project_deployment(&*state.deployments.read().await, &input.project.id);
    let (hostname, _taking) = match existing.as_ref() {
        Some(item) => (item.hostname.clone(), None),
        None => {
            let (hostname, taking) = folder::free_hostname(state, &input.project.slug, &input.project.id).await;
            (hostname, Some(taking))
        }
    };
    let url = existing
        .as_ref()
        .map(|item| item.url.clone())
        .unwrap_or_else(|| deployment_url(&state.public_origin, &hostname));
    let candidate = super::candidate::prepare_candidate(input, validated, existing.as_ref(), hostname, url, storage)?;
    let deployment = &candidate.deployment;
    if let Some(live) = &existing
        && let Err(refusal) = crate::path::check_shared_sessions(state, live, deployment)
    {
        return refused(&refusal);
    }
    let input = &candidate.input;
    let id = deployment.id.clone();
    let artifact_version = &deployment.artifact_version;
    let data = layout::data(&state.data_root, &id);
    if let Err(error_value) = tokio::fs::create_dir_all(&data).await {
        return failed(FailureKind::Internal, &error_value.to_string());
    }

    let staged_artifacts = async {
        stage_local_artifact(state, &id, artifact_version, &candidate.artifact_files).await?;
        release_step(&id, "stage_local_artifact")?;
        functions::stage(&staged_server(state, &id, artifact_version), input.server_artifact.as_ref()).await?;
        if let Some(upload) = &input.assets {
            upload.stage(layout::assets(&state.data_root, &id), staged_assets(state, &id, artifact_version)).await?;
        }
        release_step(&id, "stage_server")
    }
    .await;
    if let Err(error_value) = staged_artifacts {
        remove_staged_dist(state, &id, artifact_version).await;
        return failed(FailureKind::Internal, &error_value.to_string());
    }
    let subject = format!("{id} revision {artifact_version}");
    let initializes_stores = input.initial_package.is_some()
        || (modules::is_on(&deployment.modules, "actions") && !layout::database(&state.data_root, &id).exists())
        || (modules::is_on(&deployment.modules, "auth") && !layout::identity(&state.data_root, &id).exists());
    if initializes_stores && let Err(error) = release_journal.begin(&state.data_root, &subject) {
        return failed(FailureKind::Internal, &error.to_string());
    }
    let mut notices = Vec::new();
    if let Some(package) = input.initial_package.as_ref() {
        if let Err(error_value) = package::install(state, package, &id).await {
            remove_staged_dist(state, &id, artifact_version).await;
            let _ = tokio::fs::remove_dir_all(&data).await;
            file_store::forget_deployment(state.files.store.as_ref(), &id).await;
            return failed(FailureKind::Invalid, &format!("Package import failed: {error_value:#}"));
        }

        match path::arrive(state, deployment, package.manifest.path.as_ref()).await {
            Ok(lines) => notices = lines,
            Err(error_value) => {
                remove_staged_dist(state, &id, artifact_version).await;
                let _ = tokio::fs::remove_dir_all(&data).await;
                return failed(FailureKind::Invalid, &format!("Package import failed: {error_value:#}"));
            }
        }
    }
    let db_path = layout::database(&state.data_root, &id);
    let schema = &deployment.released_schema;
    let actions_enabled = modules::is_on(&deployment.modules, "actions");
    if (actions_enabled || storage)
        && !db_path.exists()
        && let Err(error_value) = initialize_database(&db_path)
    {
        remove_staged_dist(state, &id, artifact_version).await;
        return failed(FailureKind::Invalid, &format!("Database initialization failed: {error_value}"));
    }
    let identity_path = layout::identity(&state.data_root, &id);
    let identity = if !modules::is_on(&deployment.modules, "auth") || identity_path.exists() {
        Ok(())
    } else {
        open_auth(state, deployment).map(drop).map_err(|error_value| anyhow::anyhow!(error_value.to_string()))
    };
    if let Err(error_value) = identity.and_then(|()| {
        if modules::is_on(&deployment.modules, "auth") { release_step(&id, "open_auth") } else { Ok(()) }
    }) {
        remove_staged_dist(state, &id, artifact_version).await;
        return failed(FailureKind::Internal, &error_value.to_string());
    }

    let release_switch =
        if import.is_none() { Some(crate::app_data::lock_release_switch(state, &id).await) } else { None };
    let protected = state.app_recovery.protects(&id);
    if let Err(failure) = state.app_recovery.ensure_available(&id) {
        remove_staged_dist(state, &id, artifact_version).await;
        return failed(FailureKind::Unavailable, &failure.to_string());
    }
    let staged_database = layout::private(&state.data_root, &id).join(format!("release-{artifact_version}.sqlite"));
    let discard_staged_release = async || {
        remove_database_files(&staged_database);
        remove_staged_dist(state, &id, artifact_version).await;
    };
    if matches!(validation, ReleaseValidation::Publish)
        && let Some(live) = existing.as_ref()
        && let Err(failure) = functions::background::check_release(state, live, deployment).await
    {
        discard_staged_release().await;
        return failed(FailureKind::Conflict, &failure.to_string());
    }
    let candidate_transforms = candidate.transforms();
    let saved_transforms =
        std::fs::read_to_string(layout::sources(&state.data_root, &id).join("schema-transforms.json")).ok();
    let search_changed = existing.as_ref().and_then(|current| current.manifest.get(crate::app_data::search::MANIFEST))
        != deployment.manifest.get(crate::app_data::search::MANIFEST);
    let import_rebuilds_search = import.is_some() && candidate.search.active();
    let search_matches = db_path.exists() && candidate.search.matches_database(&db_path).unwrap_or(false);
    let schema_unchanged = actions_enabled
        && existing.is_some()
        && search_matches
        && existing.as_ref().is_some_and(|current| current.released_schema == *schema)
        && candidate_transforms == saved_transforms.as_deref()
        && !search_changed
        && !import_rebuilds_search;
    let staged = if schema_unchanged {
        Ok(schema_change::Change::default())
    } else if actions_enabled {
        stage_database(&db_path, &staged_database, candidate.target_schema(), input.schema_confirmation.as_deref())
    } else {
        Ok(schema_change::Change::default())
    }
    .and_then(|change| release_step(&id, "schema_change").map(|()| change));
    let change = match staged {
        Ok(change) => change,
        Err(error_value) => {
            discard_staged_release().await;
            return match refusal::of(&error_value) {
                Some(refusal) => refused(refusal),
                None => failed(FailureKind::Invalid, &format!("Schema update failed: {error_value}")),
            };
        }
    };

    let staged_sources = match candidate.stage_sources(&state.data_root).await {
        Ok(staged) => staged,
        Err(error_value) => {
            discard_staged_release().await;
            return failed(
                FailureKind::Internal,
                &format!("The sources of this release could not be written beside app/: {error_value:#}"),
            );
        }
    };
    if let Err(error_value) = release_step(&id, "stage_sources") {
        staged_sources.discard().await;
        discard_staged_release().await;
        return failed(FailureKind::Internal, &error_value.to_string());
    }

    let recorded = match Recorded::read(&state.data_root, &id).await {
        Ok(recorded) => recorded,
        Err(error) => {
            staged_sources.discard().await;
            discard_staged_release().await;
            return failed(
                FailureKind::Internal,
                &format!("The live settings of this app could not be read: {error:#}"),
            );
        }
    };
    let replaced = layout::private(&state.data_root, &id).join(format!("release-{artifact_version}-replaced.sqlite"));
    if let Err(error) = release_journal.begin(&state.data_root, &subject) {
        return failed(FailureKind::Internal, &error.to_string());
    }
    let changes_database = actions_enabled && change.changes_database();
    let swapped = if !changes_database {
        remove_database_files(&staged_database);
        false
    } else if protected {
        false
    } else if let Err(error_value) = swap_database(&db_path, &staged_database, &replaced) {
        staged_sources.discard().await;
        discard_staged_release().await;
        return failed(
            FailureKind::Internal,
            &format!("The changed database could not take the place of the live one: {error_value}"),
        );
    } else {
        true
    };
    let undo_database = || {
        if swapped && let Err(error_value) = restore_database(&db_path, &replaced) {
            eprintln!("Could not put back the database of {id} after a failed release: {error_value}");
            return false;
        }
        true
    };
    let live_trees_present = || {
        existing.is_none()
            || (layout::sources(&state.data_root, &id).exists() && layout::dist(&state.data_root, &id).exists())
    };
    if let Err(error_value) = async {
        candidate.record(&state.data_root).await?;
        release_step(&id, "persist_deployment")
    }
    .await
    {
        release_journal.unrestored |= !recorded.put_back().await;
        release_journal.unrestored |= !undo_database();
        staged_sources.discard().await;
        discard_staged_release().await;
        return failed(FailureKind::Internal, &error_value.to_string());
    }

    let swapped_sources = async {
        let installed = staged_sources.swap().await?;
        if let Err(failure) = release_step(&id, "swap_sources") {
            installed.put_back().await;
            return Err(failure);
        }
        Ok(installed)
    }
    .await;
    let installed_sources = match swapped_sources {
        Ok(installed) => installed,
        Err(error_value) => {
            release_journal.unrestored |= !recorded.put_back().await;
            release_journal.unrestored |= !undo_database();
            release_journal.unrestored |= !live_trees_present();
            discard_staged_release().await;
            return failed(
                FailureKind::Internal,
                &format!("The new sources could not take the place of app/: {error_value:#}"),
            );
        }
    };
    let artifacts = match switch_release_artifacts(state, &id, artifact_version).await {
        Ok(artifacts) => artifacts,
        Err(error_value) => {
            release_journal.unrestored |= !installed_sources.put_back().await;
            release_journal.unrestored |= !recorded.put_back().await;
            release_journal.unrestored |= !undo_database();
            release_journal.unrestored |= !live_trees_present();
            discard_staged_release().await;
            return failed(
                FailureKind::Internal,
                &format!("The new files could not take the place of dist/: {error_value}"),
            );
        }
    };
    let mut confirming_app_state = false;
    let mut wrote_pending_publication = false;
    let confirmation = Box::pin(async {
        let mut receipt = serde_json::to_value(deployment)?;
        if !notices.is_empty() {
            receipt["notices"] = json!(notices);
        }
        release_step(&id, "prepare_publication")?;
        let publication = if storage || project.is_some() {
            let reference = crate::installation::source_objects::capture(&state.data_root, &id)
                .await?
                .map(crate::installation::source_objects::CapturedSource::into_reference);
            let publication =
                Publication::prepare(&state.data_root, &id, reference.clone(), reference, project, receipt.clone())?;
            wrote_pending_publication = true;
            Some(publication)
        } else {
            None
        };
        if copies::disk::selected() {
            let folder = crate::layout::folder(&state.data_root, &id);
            tokio::task::spawn_blocking(move || {
                for name in ["app", "dist", "server", crate::layout::SETTINGS_FILE, ".konae/deployment.json"] {
                    let path = folder.join(name);
                    if path.try_exists()? {
                        copies::sync_tree(&path)?;
                    }
                }
                std::fs::File::open(folder.join(".konae"))?.sync_all()?;
                std::fs::File::open(&folder)?.sync_all()?;
                std::fs::File::open(folder.parent().unwrap())?.sync_all()?;
                Ok::<_, anyhow::Error>(())
            })
            .await??;
        }
        let mut wakes = Vec::new();
        if storage && input.initial_package.is_some() {
            for resource in crate::installation::app_wakes::QUEUES {
                wakes.extend(crate::installation::app_wakes::reserve(state, resource, &id).await?);
            }
        }
        confirming_app_state = true;
        release_step(&id, "confirm_app_cut")?;
        if protected {
            if changes_database {
                state.app_recovery.replace_app_cut(state, &id, &staged_database).await?;
            } else {
                state.app_recovery.publish_app_cut(state, &id).await?;
            }
        } else if storage {
            crate::enroll_storage_app(state, &id, konae_backup::database_log::HeadClaim::WhenFree).await?;
        }
        if let Some(publication) = publication {
            release_step(&id, "confirm_publication_catalogue")?;
            publication.confirm(state)?;
        }
        if let Some((_, journal, owner, revision, metadata)) = import {
            release_step(&id, "confirm_import_catalogue")?;
            journal.sync_installed(&state.data_root)?;
            let mut db = crate::installation::database::open(&state.data_root)?;
            db.pragma_update(None, "synchronous", "FULL")?;
            let tx = db.transaction()?;
            (state.installation.confirm_import)(&tx, &id, &owner, revision, &metadata)?;
            journal.confirm(&tx)?;
            tx.commit()?;
        }
        Ok::<_, anyhow::Error>(receipt)
    })
    .await;
    let receipt = match confirmation {
        Ok(receipt) => receipt,
        Err(failure) => {
            let enrollment_cancelled = storage
                && !protected
                && matches!(crate::app_recovery::storage::app_enrollment(&state.data_root, &id), Ok(None));
            if confirming_app_state && protected {
                state.app_recovery.reopen_from_history(&id);
                if let Err(error) = super::rebuild::keep_unconfirmed_build(&state.data_root, &id).await {
                    eprintln!("Could not keep the unconfirmed build of {id}: {error:#}");
                }
            } else if confirming_app_state && storage && !enrollment_cancelled {
                state.app_recovery.mark_unavailable(&id);
            } else if wrote_pending_publication
                && !confirming_app_state
                && let Err(error) = super::publication::retire_without_cut(&state.data_root, &id)
            {
                eprintln!("Could not retire the pending publication of {id}: {error:#}");
            }
            let rollback = artifacts.rollback().await;
            release_journal.unrestored |= rollback.is_err();
            release_journal.unrestored |= !installed_sources.put_back().await;
            release_journal.unrestored |= !recorded.put_back().await;
            if !confirming_app_state || !state.app_recovery.protects(&id) {
                release_journal.unrestored |= !undo_database();
            }
            remove_database_files(&staged_database);
            let message = if confirming_app_state && protected {
                format!(
                    "S3 did not confirm this release. The app reopens from its last confirmed version. Check which version it serves before you publish again: {failure:#}"
                )
            } else if confirming_app_state && !enrollment_cancelled {
                format!("The release could not confirm its app state. Recover the app before serving it: {failure:#}")
            } else {
                format!("The release sources could not be confirmed: {failure:#}")
            };
            if let Err(rollback) = rollback {
                return failed(
                    FailureKind::Unavailable,
                    &format!("{message}. The previous artifacts could not be restored: {rollback}"),
                );
            }
            return failed(FailureKind::Unavailable, &message);
        }
    };
    remove_database_files(&staged_database);
    crate::deployments::register_deployment(state, deployment).await;
    state.functions.retain_prepared(&id, prepared);
    let serve_guard = release_switch.map(crate::app_data::ReleaseSwitch::release_database);
    if swapped {
        remove_database_files(&replaced);
    }
    installed_sources.finish().await;
    release_journal.finish(&id);
    http::routes_published(deployment);
    drop(serve_guard);
    state.functions.release_changed(&id, &deployment.artifact_version).await;
    if input.initial_package.is_some() {
        modules::wake_durable_work(state, &id);
    }
    remove_stale_dist(state, &id).await;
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

pub fn staged_dist(state: &AppState, id: &str, version: &str) -> PathBuf {
    layout::private(&state.data_root, id).join(format!("dist-{version}"))
}

pub(crate) fn staged_assets(state: &AppState, id: &str, version: &str) -> PathBuf {
    layout::private(&state.data_root, id).join(format!("assets-{version}"))
}

pub fn staged_server(state: &AppState, id: &str, version: &str) -> PathBuf {
    layout::private(&state.data_root, id).join(format!("server-{version}"))
}

pub async fn switch_dist(state: &AppState, id: &str, version: &str) -> std::io::Result<()> {
    let server = staged_server(state, id, version);
    switch_artifacts(state, id, version, server.exists().then_some(server)).await.map(|_| ())
}

pub(super) async fn switch_release_artifacts(
    state: &AppState,
    id: &str,
    version: &str,
) -> std::io::Result<ArtifactSwap> {
    switch_artifacts(state, id, version, Some(staged_server(state, id, version))).await
}

struct TreeSwap {
    live: PathBuf,
    retired: Option<PathBuf>,
}

impl TreeSwap {
    async fn restore(&self) -> std::io::Result<()> {
        crate::optional_file(tokio::fs::remove_dir_all(&self.live).await)?;
        if let Some(retired) = &self.retired {
            tokio::fs::rename(retired, &self.live).await?;
        }
        Ok(())
    }
}

pub(super) struct ArtifactSwap {
    changed: Vec<TreeSwap>,
}

impl ArtifactSwap {
    async fn rollback(self) -> std::io::Result<()> {
        let mut failures = Vec::new();
        for tree in self.changed.into_iter().rev() {
            if let Err(error) = tree.restore().await {
                failures.push(format!("{}: {error}", tree.live.display()));
            }
        }
        if failures.is_empty() { Ok(()) } else { Err(std::io::Error::other(failures.join("; "))) }
    }
}

async fn switch_artifacts(
    state: &AppState,
    id: &str,
    version: &str,
    server: Option<PathBuf>,
) -> std::io::Result<ArtifactSwap> {
    let root = &state.data_root;
    let dist = (layout::dist(root, id), staged_dist(state, id, version), "dist", "switch_dist");
    let server = server.map(|staged| (layout::server(root, id), staged, "server", "switch_server"));
    let assets = staged_assets(state, id, version);
    let assets = assets.try_exists()?.then(|| (layout::assets(root, id), assets, "assets", "switch_assets"));
    let mut changed = Vec::new();
    for (live, staged, label, step) in std::iter::once(dist).chain(server).chain(assets) {
        let moved = async {
            let retired = layout::private(root, id).join(format!("{label}-retired-{}", Uuid::new_v4().simple()));
            let retired = crate::rename_existing(&live, &retired).await?.then_some(retired);
            changed.push(TreeSwap { live: live.clone(), retired });
            release_step(id, step).map_err(|e| std::io::Error::other(e.to_string()))?;
            tokio::fs::rename(&staged, &live).await
        }
        .await;
        if let Err(error) = moved {
            if let Err(rollback) = (ArtifactSwap { changed }).rollback().await {
                return Err(std::io::Error::new(
                    error.kind(),
                    format!("{error}. The previous artifacts could not be restored: {rollback}"),
                ));
            }
            return Err(error);
        }
    }
    Ok(ArtifactSwap { changed })
}

#[cfg(test)]
pub(crate) static FAILING_RELEASE_STEPS: std::sync::Mutex<Vec<(String, &'static str)>> =
    std::sync::Mutex::new(Vec::new());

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

pub async fn remove_staged_dist(state: &AppState, id: &str, version: &str) {
    let _ = tokio::fs::remove_dir_all(staged_dist(state, id, version)).await;
    let _ = tokio::fs::remove_dir_all(staged_server(state, id, version)).await;
    let _ = tokio::fs::remove_dir_all(staged_assets(state, id, version)).await;
}

pub async fn remove_stale_dist(state: &AppState, id: &str) {
    if let Ok(mut entries) = tokio::fs::read_dir(layout::private(&state.data_root, id)).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            if !entry.file_name().to_str().is_some_and(|name| {
                name.starts_with("dist-") || name.starts_with("server-") || name.starts_with("assets-")
            }) {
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
    async fn rollback_restores_dist_when_server_cannot_be_restored() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-rollback-artifacts-{}", Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let id = "app_rollback_build";
        let dist = layout::dist(&root, id);
        let server = layout::server(&root, id);
        tokio::fs::create_dir_all(&dist).await?;
        tokio::fs::create_dir_all(&server).await?;
        tokio::fs::write(dist.join("index.html"), b"previous").await?;
        tokio::fs::write(server.join("previous.mjs"), b"previous").await?;

        let files = HashMap::from([("index.html".into(), b"candidate".to_vec())]);
        stage_local_artifact(&state, id, "next", &files).await?;
        functions::stage(&staged_server(&state, id, "next"), None).await?;
        let assets = layout::assets(&root, id);
        let staged = staged_assets(&state, id, "next");
        tokio::fs::create_dir_all(&assets).await?;
        tokio::fs::create_dir_all(&staged).await?;
        tokio::fs::write(assets.join("sound.ogg"), b"previous").await?;
        tokio::fs::write(staged.join("sound.ogg"), b"candidate").await?;
        let artifacts = switch_release_artifacts(&state, id, "next").await?;
        assert_eq!(tokio::fs::read(assets.join("sound.ogg")).await?, b"candidate");
        let retired_server =
            artifacts.changed.iter().find(|tree| tree.live == server).and_then(|tree| tree.retired.as_ref()).unwrap();
        tokio::fs::rename(retired_server, root.join("displaced-server")).await?;

        let failure = artifacts.rollback().await.unwrap_err();
        assert!(failure.to_string().contains(&server.display().to_string()));
        assert_eq!(tokio::fs::read(dist.join("index.html")).await?, b"previous");
        assert_eq!(tokio::fs::read(assets.join("sound.ogg")).await?, b"previous");
        assert_eq!(tokio::fs::read(root.join("displaced-server/previous.mjs")).await?, b"previous");
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn switching_dist_alone_keeps_server_and_a_full_switch_requires_it() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-switch-artifacts-{}", Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let id = "app_switch_build";
        let server = layout::server(&root, id);
        let shell = layout::dist(&root, id).join("index.html");
        tokio::fs::create_dir_all(&server).await?;
        tokio::fs::write(server.join("previous.mjs"), b"previous").await?;
        let files = |body: &str| HashMap::from([("index.html".into(), body.as_bytes().to_vec())]);

        stage_local_artifact(&state, id, "static", &files("static")).await?;
        switch_dist(&state, id, "static").await?;
        assert_eq!(tokio::fs::read_to_string(&shell).await?, "static");
        assert_eq!(tokio::fs::read_to_string(server.join("previous.mjs")).await?, "previous");

        stage_local_artifact(&state, id, "next", &files("next")).await?;
        assert_eq!(
            switch_release_artifacts(&state, id, "next").await.err().unwrap().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(tokio::fs::read_to_string(&shell).await?, "static");
        assert_eq!(tokio::fs::read_to_string(server.join("previous.mjs")).await?, "previous");

        stage_local_artifact(&state, id, "next", &files("next")).await?;
        functions::stage(&staged_server(&state, id, "next"), None).await?;
        switch_release_artifacts(&state, id, "next").await?;
        assert_eq!(tokio::fs::read_to_string(&shell).await?, "next");
        assert!(tokio::fs::read_dir(&server).await?.next_entry().await?.is_none());
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn failed_app_confirmation_restores_sources_build_rules_and_local_rows() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-release-confirm-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let state = AppState::for_test(&root);
        let id = "app_confirm_failure";
        let actions = json!({"version":1,"actions":{"notes.list":{"kind":"query","access":"anonymous","statement":"SELECT body FROM notes LIMIT 10","bindings":[]}}}).to_string();
        let published = "<p>published</p>";
        let mut input: DeployInput = serde_json::from_value(json!({
            "project":{"id":id,"name":"Published","slug":"confirmed","manifest":{"version":1,"routing":"pages"},
                "files":{"index.html":published,"schema.sql":"CREATE TABLE IF NOT EXISTS notes(body TEXT);","actions.json":actions}},
            "visibility":"public","initialModules":{"actions":{"on":true}},
            "artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":published}}
        }))?;
        let response = deploy_input(&state, input.clone()).await;
        crate::runtime::response_value(response).await?;
        let db_path = layout::database(&root, id);
        Connection::open(&db_path)?.execute("INSERT INTO notes VALUES('kept')", [])?;
        let settings_before = std::fs::read(layout::settings(&root, id))?;
        let record_before = std::fs::read(layout::record(&root, id))?;
        let source_before = sources::read(&root, id).await?;
        input.initial_modules = None;
        input.project.files.insert(
            "schema.sql".into(),
            "CREATE TABLE IF NOT EXISTS notes(body TEXT, changed INTEGER DEFAULT 0);".into(),
        );
        input.project.files.insert("index.html".into(), "<p>unconfirmed source</p>".into());
        input.artifact.files.insert("index.html".into(), "<p>unconfirmed build</p>".into());
        for (step, message) in [
            ("prepare_publication", "The release sources could not be confirmed"),
            ("confirm_app_cut", "The release could not confirm its app state"),
        ] {
            FAILING_RELEASE_STEPS.lock().unwrap().push((id.into(), step));
            let response = deploy_input(&state, input.clone()).await;
            FAILING_RELEASE_STEPS.lock().unwrap().retain(|(app, _)| app != id);
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            let body = axum::body::to_bytes(response.into_body(), 4096).await?;
            assert!(std::str::from_utf8(&body)?.contains(message));
            assert_eq!(std::fs::read(layout::settings(&root, id))?, settings_before);
            assert_eq!(std::fs::read(layout::record(&root, id))?, record_before);
            assert_eq!(sources::read(&root, id).await?, source_before);
            assert_eq!(std::fs::read_to_string(layout::dist(&root, id).join("index.html"))?, "<p>published</p>");
            let db = Connection::open(&db_path)?;
            assert_eq!(db.query_row("SELECT body FROM notes", [], |row| row.get::<_, String>(0))?, "kept");
            assert_eq!(
                db.query_row("SELECT COUNT(*) FROM pragma_table_info('notes')", [], |row| row.get::<_, u64>(0))?,
                1
            );
            drop(db);
        }
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }
}
