use std::collections::HashMap;

use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::conversations::NothingWritten;
use crate::database::store;
use crate::deployments::validate_release;
use crate::mcp::{self, Owner};
use crate::projects::sources;
use crate::state::Konae;
use crate::transfers;
use crate::*;

fn confirmed_package_plan(state: &Konae, owner: &Owner, project: &str, package_id: &str) -> Result<Option<Value>> {
    let replay: Option<(String, String)> = store(state)?
        .query_row(
            "SELECT p.id, p.receipt FROM package_imports i JOIN plans p ON p.id=i.plan AND p.project=i.project
             WHERE i.package_id=?1 AND i.project=?2 AND p.owner=?3 AND p.receipt IS NOT NULL",
            params![package_id, project, owner.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    replay
        .map(|(plan, receipt)| {
            Ok(json!({
                "planId": plan,
                "projectId": project,
                "applied": true,
                "packageId": package_id,
                "receipt": serde_json::from_str::<Value>(&receipt)?,
            }))
        })
        .transpose()
}

pub(crate) fn source_revision_refusal(observed: u64) -> anyhow::Error {
    crate::refusal::refuse(
        "sources.revision-conflict",
        format!("Sources changed since revision {observed}. Run konae pull --dir <folder>, then publish again."),
    )
    .into()
}

async fn release_bytes(state: &Konae, upload: &Value, transfer_id: &str) -> Result<Vec<u8>> {
    sources::ensure_no_component(upload)?;
    let size = upload["size"].as_u64().unwrap_or(0);
    crate::size::check_release_json_bytes(size).map_err(anyhow::Error::msg)?;
    Ok(tokio::fs::read(transfers::transfer_path(state, transfer_id)?).await?)
}

async fn release_upload_ids(
    state: &Konae,
    principal: &str,
    release_id: &str,
    sources_id: Option<&str>,
) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    if let Ok(upload) = transfers::transfer(state, principal, &json!({"transferId": release_id})) {
        let payload: Value = serde_json::from_slice(&release_bytes(state, &upload, release_id).await?)?;
        if let Some(components) = payload["initialPackage"]["components"].as_object() {
            ids.extend(components.values().filter_map(Value::as_str).map(str::to_owned));
        }
    }
    if let Some(sources) = sources_id {
        ids.push(sources.to_owned());
    }
    ids.push(release_id.to_owned());
    Ok(ids)
}

async fn cleanup_release_uploads(state: &Konae, owner: &Owner, principal: &str, plan_id: &str) -> Result<()> {
    let (release_id, sources_id, recorded_ids): (String, Option<String>, String) = {
        let db = store(state)?;
        db.query_row(
            "SELECT transfer,sources,cleanup_uploads FROM plans WHERE id=?1 AND owner=?2",
            params![plan_id, owner.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
    };

    if release_id.is_empty() {
        return Ok(());
    }
    let mut ids: Vec<String> = serde_json::from_str(&recorded_ids)?;
    if ids.is_empty() {
        ids = release_upload_ids(state, principal, &release_id, sources_id.as_deref()).await?;
    }
    for transfer_id in ids {
        let still_available = transfers::completed_upload(&state.kernel, principal, &transfer_id)?;
        if still_available {
            transfers::transfer_call(state, principal, "transfer_cancel", &json!({"transferId":transfer_id}), false)
                .await?;
        }
    }
    Ok(())
}

pub(crate) fn retained_release_upload_project(
    state: &Konae,
    owner: &Owner,
    transfer_id: &str,
) -> Result<Option<String>> {
    let db = store(state)?;
    let direct = db
        .query_row(
            "SELECT project FROM plans WHERE owner=?1 AND (transfer=?2 OR sources=?2)",
            params![owner.id, transfer_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if direct.is_some() {
        return Ok(direct);
    }

    let mut query = db.prepare("SELECT project,cleanup_uploads FROM plans WHERE owner=?1")?;
    let plans = query.query_map([&owner.id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    for plan in plans {
        let (project, cleanup_json) = plan?;
        let cleanup_ids: Vec<String> = serde_json::from_str(&cleanup_json)?;
        if cleanup_ids.iter().any(|id| id == transfer_id) {
            return Ok(Some(project));
        }
    }
    Ok(None)
}

#[derive(serde::Deserialize)]
struct ReleaseSources {
    files: HashMap<String, String>,
    #[serde(default)]
    encodings: HashMap<String, String>,
    #[serde(default)]
    directories: Vec<String>,
}

async fn release_input(
    state: &Konae,
    principal: &str,
    transfer_id: &str,
    sources_id: Option<&str>,
    artifact_id: Option<&str>,
) -> Result<DeployInput> {
    let upload = transfers::transfer(state, principal, &json!({"transferId": transfer_id}))?;
    anyhow::ensure!(upload["complete"] == true && upload["direction"] == "upload", "Upload is not complete.");
    let mut payload: Value = serde_json::from_slice(&release_bytes(state, &upload, transfer_id).await?)?;
    if let Some(artifact_id) = artifact_id {
        anyhow::ensure!(
            payload.get("artifact").is_none(),
            "Send artifact in the release JSON or artifactTransferId, not both."
        );
        let project_id =
            payload["project"]["id"].as_str().ok_or_else(|| anyhow::anyhow!("Release has no project ID."))?;
        let bytes = sources::read_project_upload(
            state,
            principal,
            artifact_id,
            project_id,
            "Completed artifact upload for this project required.",
        )
        .await?;
        payload["artifact"] = serde_json::from_slice(&bytes)?;
    }
    let mut input: DeployInput = kernel::functions::parse_deploy_input(payload)?;
    anyhow::ensure!(upload["projectId"] == input.project.id, "Artifact belongs to another project.");
    if let Some(sources_id) = sources_id {
        anyhow::ensure!(
            input.project.files.is_empty() && input.project.encodings.is_empty(),
            "Send the files of app/ in sourcesTransferId or in project.files, not in both."
        );
        let bytes = sources::read_project_upload(
            state,
            principal,
            sources_id,
            &input.project.id,
            "Completed upload of the sources for this project required.",
        )
        .await?;
        let sources: ReleaseSources = serde_json::from_slice(&bytes).map_err(|error_value| {
            anyhow::anyhow!("The sources upload must be the JSON {{ files, encodings }}: {error_value}")
        })?;
        input.project.files = sources.files;
        input.project.encodings = sources.encodings;
        input.project.directories = sources.directories;
    }
    Ok(input)
}

pub(crate) async fn export(state: &Konae, owner: &Owner, principal: &str, a: &Value) -> Result<Value> {
    let deployment = mcp::owned_deployment(state, owner, a["projectId"].as_str().unwrap(), "export_data").await?;
    crate::package::export(state, deployment, principal, |deployment| {
        let (_, published) = mcp::owned_project(state, owner, &deployment.project_id, "export_data")?;
        let sources = super::catalog::sources_revision(&store(state)?, &deployment.project_id)
            .optional()?
            .filter(|saves: &u64| *saves > 0);
        Ok(crate::package::Revisions { published, sources })
    })
    .await
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Review {
    build_ref: String,
    candidate_digest: String,
    artifact_digest: String,
    input_digest: String,
    activation_context: String,
}

struct ReviewedRelease {
    input: DeployInput,
    review: Review,
    expires_at: u64,
}

fn publish_from_folder(input: &DeployInput) -> bool {
    input.initial_package.as_ref().is_some_and(|package| {
        input.initial_released.is_some()
            || package.manifest.artifact_version.is_some()
            || package.manifest.published_revision > 0
    })
}

const NEEDS_REVIEW: &str = "This installation requires a reviewed buildRef to publish new sources.";

async fn checked_build(
    state: &Konae,
    owner: &Owner,
    project: &str,
    build_ref: &str,
    candidate_digest: &str,
    artifact_digest: &str,
) -> Result<ReviewedRelease> {
    anyhow::ensure!(crate::builds::managed(), "Managed publication is disabled.");
    let build = crate::builds::artifacts::resolve(state, &owner.id, project, build_ref).await?;
    anyhow::ensure!(build.expires_at > now_ms(), "Build reference expired.");
    anyhow::ensure!(build.project["id"] == project, "Build belongs to another project.");
    anyhow::ensure!(build.candidate_digest == candidate_digest, "The reviewed candidate differs from the build.");
    anyhow::ensure!(build.artifact_digest == artifact_digest, "The reviewed artifact digest differs from the build.");
    let modules = crate::builds::modules(state, project).await?;
    anyhow::ensure!(build.modules == modules, "App module settings changed. Build and review the candidate again.");
    let current_digest = super::build_identity::candidate_digest(&owner.id, &build.project, &modules)?;
    anyhow::ensure!(current_digest == candidate_digest, "The candidate no longer matches the frozen build.");
    crate::builds::check_current_profile(state, candidate_digest, &build.project, &build.input_digest)?;
    let (revision, saved) = super::sources::saved_candidate(state, owner, project)?;
    if revision != build.base_revision
        && !(build.base_revision.checked_add(1) == Some(revision) && saved.as_deref() == Some(candidate_digest))
    {
        return Err(NothingWritten::mark(source_revision_refusal(build.base_revision)));
    }
    let deployment = find_project_deployment(&*state.deployments.read().await, project);
    let activation_context = digest(&serde_json::to_vec(&deployment.as_ref().map(|d| {
        json!({"artifactVersion":d.artifact_version,"hostname":d.hostname,"contactEmail":d.contact_email,"manifest":d.manifest})
    }))?);
    let initial = &build.project["initialSettings"];
    anyhow::ensure!(initial.is_null() || deployment.is_none(), "Initial settings belong to a first release.");
    let mut input = kernel::functions::parse_deploy_input(json!({
        "project": build.project,
        "visibility": build.project["manifest"]["visibility"],
        "artifact": build.artifact,
        "serverArtifact": build.server_artifact,
        "initialModules": initial["modules"],
        "initialSignupPolicy": initial["signupPolicy"],
        "initialSignInMethods": initial["signInMethods"],
        "contactEmail": initial["contactEmail"],
    }))?;
    input.assets = crate::builds::assets::resolve(state, project, &build.project).await?;
    Ok(ReviewedRelease {
        input,
        expires_at: build.expires_at,
        review: Review {
            build_ref: build_ref.to_owned(),
            candidate_digest: build.candidate_digest,
            artifact_digest: build.artifact_digest,
            input_digest: build.input_digest,
            activation_context,
        },
    })
}

pub(crate) async fn reviewed_input(
    state: &Konae,
    owner: &Owner,
    project: &str,
    build_ref: &str,
    candidate_digest: &str,
    artifact_digest: &str,
) -> Result<(DeployInput, u64)> {
    let scope = ["read", "write", "publish"]
        .into_iter()
        .find(|scope| owner.scopes.iter().any(|grant| grant == scope))
        .context("Permission denied for build review.")?;
    mcp::owned_project(state, owner, project, scope)?;
    let reviewed = checked_build(state, owner, project, build_ref, candidate_digest, artifact_digest).await?;
    Ok((reviewed.input, reviewed.expires_at))
}

pub(crate) async fn plan(state: &Konae, owner: &Owner, principal: &str, a: &Value) -> Result<Value> {
    let transfer = a["transferId"].as_str();
    let sources_id = a["sourcesTransferId"].as_str();
    let managed = a.get("buildRef").is_some();
    let project = if managed {
        anyhow::ensure!(a.get("assetsTransferId").is_none(), "Attach assets to project_build before review.");
        anyhow::ensure!(
            transfer.is_none() && sources_id.is_none(),
            "A reviewed release takes only its build reference."
        );
        a["projectId"].as_str().context("A reviewed release needs projectId.")?.to_owned()
    } else {
        anyhow::ensure!(
            ["projectId", "candidateDigest", "reviewedArtifactDigest"].iter().all(|key| a.get(key).is_none()),
            "A reviewed release needs buildRef."
        );
        let id = transfer.context("A release needs a buildRef or completed transferId.")?;
        transfers::transfer(state, principal, &json!({"transferId":id}))?["projectId"]
            .as_str()
            .context("Release upload needs a project.")?
            .to_owned()
    };
    mcp::owned_project(state, owner, &project, "publish")?;
    let _guard = kernel::AppLock::Project.acquire(state, &project, true).await;
    let (_, revision) = mcp::owned_project(state, owner, &project, "publish")?;
    let (mut input, review, expires, artifact_sha256) = if let Some(id) = transfer {
        let input = release_input(state, principal, id, sources_id, None).await?;
        anyhow::ensure!(!crate::builds::managed() || publish_from_folder(&input), NEEDS_REVIEW);
        let sha = transfers::transfer(state, principal, &json!({"transferId":id}))?["sha256"].clone();
        (input, None, now_ms() + 900_000, sha)
    } else {
        let build = checked_build(
            state,
            owner,
            &project,
            a["buildRef"].as_str().context("A reviewed release needs buildRef.")?,
            a["candidateDigest"].as_str().context("A reviewed release needs candidateDigest.")?,
            a["reviewedArtifactDigest"].as_str().context("A reviewed release needs reviewedArtifactDigest.")?,
        )
        .await?;
        let sha = json!(build.review.artifact_digest);
        (build.input, Some(build.review), build.expires_at.min(now_ms() + 900_000), sha)
    };
    kernel::runtime::keep_private(state, &mut input).await;
    let package_id = input.initial_package.as_ref().map(|package| package.manifest.package_id.as_str());
    if let Some(package_id) = package_id
        && let Some(replay) = confirmed_package_plan(state, owner, &input.project.id, package_id)?
    {
        return Ok(replay);
    }
    let source_revision = super::catalog::sources_revision(&store(state)?, &input.project.id)?;
    let has_deployment = find_project_deployment(&*state.deployments.read().await, &input.project.id).is_some();
    let observed = a["observedSourcesRevision"].as_u64();
    if (managed || has_deployment || source_revision > 0) && observed != Some(source_revision) {
        return Err(NothingWritten::mark(source_revision_refusal(observed.unwrap_or(0))));
    }
    if let Some(package) = input.initial_package.as_ref() {
        crate::package::verify(state, principal, &input.project.id, package).await?;
    }
    let existing = find_project_deployment(&*state.deployments.read().await, &input.project.id);
    let assets_id = a["assetsTransferId"].as_str();
    if let Some(id) = assets_id {
        input.assets = Some(kernel::app_folders::assets::Upload::from_transfer(state, principal, &project, id)?);
    }
    let assets = if let Some(upload) = &input.assets {
        let app = existing.as_ref().map_or(project.as_str(), |d| d.id.as_str());
        Some(
            upload
                .check(kernel::layout::assets(&state.data_root, app), input.artifact.files.keys().cloned().collect())
                .await?,
        )
    } else {
        None
    };
    let schema = validate_release(state, &input, None).await?;
    let _prepared_pin = kernel::functions::prepare_artifact(&state.kernel, input.server_artifact.as_ref()).await?;
    let (hostname, first_release) = match existing {
        Some(deployment) => (Some(deployment.hostname), false),
        None => (crate::hostname::planned(state, &input.project.slug, &input.project.id).await, true),
    };
    let url = hostname.as_deref().map(|hostname| deployment_url(&state.public_origin, hostname));
    let id = Uuid::new_v4().to_string();
    anyhow::ensure!(expires > now_ms(), "Build reference expired.");
    let mut cleanup_uploads = match transfer {
        Some(id) => release_upload_ids(state, principal, id, sources_id).await?,
        None => Vec::new(),
    };
    if let Some(id) = assets_id {
        cleanup_uploads.push(id.to_owned());
    }
    let review_json = review.as_ref().map(serde_json::to_string).transpose()?;
    store(state)?.execute(
        "INSERT INTO plans(id,owner,project,revision,transfer,expires,sources,source_revision,cleanup_uploads,package_id,reviewed_build,managed_policy,assets_transfer)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        params![id, owner.id, input.project.id, revision, transfer.unwrap_or(""), expires, sources_id, source_revision, serde_json::to_string(&cleanup_uploads)?, package_id, review_json, crate::builds::managed(), assets_id],
    )?;
    let mut plan = json!({"planId":id,"projectId":input.project.id,"expectedRevision":revision,"expectedSourcesRevision":source_revision,"artifactSha256":artifact_sha256,"visibility":input.visibility,"expiresAt":expires,"schema":schema.to_json(),"hostname":hostname,"url":url,"firstRelease":first_release});
    if let Some(assets) = assets {
        plan["assets"] = json!({"files":assets["files"], "bytes":assets["bytes"], "sha256":assets["sha256"]});
    }
    if let Some(review) = review {
        review.identify(&mut plan);
    }
    Ok(plan)
}

impl Review {
    fn identify(&self, value: &mut Value) {
        value["buildRef"] = json!(self.build_ref);
        value["candidateDigest"] = json!(self.candidate_digest);
        value["inputDigest"] = json!(self.input_digest);
        value["artifactDigest"] = json!(self.artifact_digest);
    }
}

pub(crate) async fn read_receipt(state: &Konae, owner: &Owner, project: &str, plan: &str) -> Result<Value> {
    owner.require("read", Some(project))?;
    let _publication = kernel::AppLock::Project.acquire(state, project, false).await;
    let db = store(state)?;
    let (source_revision, receipt, review): (u64, Option<String>, Option<String>) = db
        .query_row(
            "SELECT plans.source_revision, plans.receipt, plans.reviewed_build
         FROM plans JOIN projects ON projects.id=plans.project AND projects.owner=plans.owner
         WHERE plans.id=?1 AND plans.project=?2 AND plans.owner=?3",
            params![plan, project, owner.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .context("Release plan not found or access denied.")?;
    db.verify_read()?;
    let mut receipt: Option<Value> = receipt.as_deref().map(serde_json::from_str).transpose()?;
    if let (Some(receipt), Some(review)) = (&mut receipt, review) {
        serde_json::from_str::<Review>(&review)?.identify(receipt);
    }
    Ok(json!({
        "planId": plan,
        "projectId": project,
        "sourcesRevision": receipt.as_ref().map(|_| source_revision + 1),
        "receipt": receipt,
    }))
}

pub(crate) async fn apply(state: &Konae, owner: &Owner, principal: &str, a: &Value) -> Result<Value> {
    let id = a["planId"].as_str().unwrap();
    let receipt = Box::pin(apply_plan(state, owner, principal, id, a["confirmSchema"].as_str())).await?;
    if let Err(error) = cleanup_release_uploads(state, owner, principal, id).await {
        eprintln!("Could not clean up uploads for release plan {id}. {error:#}");
    }
    Ok(receipt)
}

async fn apply_plan(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    id: &str,
    confirmation: Option<&str>,
) -> Result<Value> {
    let prepared =
        Box::pin(prepare_plan(state, owner, principal, id, confirmation)).await.map_err(NothingWritten::mark)?;
    let PreparedPlan { input, release, review, _project } = match prepared {
        PlanStep::Applied(receipt) => return Ok(receipt),
        PlanStep::Ready(prepared) => *prepared,
    };
    let mut receipt =
        kernel::deployments::deploy_project(state, input, release).await.map_err(|error| match kernel::refusal::of(
            &error,
        ) {
            Some(refusal) if refusal.code == "schema.confirmation-required" => NothingWritten::mark(error),
            _ => error,
        })?;
    if let Some(review) = review {
        review.identify(&mut receipt);
    }
    Ok(receipt)
}

enum PlanStep {
    Applied(Value),
    Ready(Box<PreparedPlan>),
}

struct PreparedPlan {
    input: DeployInput,
    release: kernel::deployments::ProjectRelease,
    review: Option<Review>,
    _project: kernel::NamedLockGuard,
}

async fn prepare_plan(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    id: &str,
    confirmation: Option<&str>,
) -> Result<PlanStep> {
    let plan = store(state)?.query_row(
        "SELECT project, revision, transfer, expires, sources, source_revision, reviewed_build, managed_policy, assets_transfer
         FROM plans WHERE id=?1 AND owner=?2",
        params![id, owner.id],
        |r| Ok(ReleasePlan {
            project: r.get(0)?,
            revision: r.get(1)?,
            transfer: r.get(2)?,
            expires: r.get(3)?,
            sources: r.get(4)?,
            source_revision: r.get(5)?,
            review_json: r.get(6)?,
            managed_policy: r.get(7)?,
            assets_transfer: r.get(8)?,
        }),
    )?;
    mcp::owned_project(state, owner, &plan.project, "publish")?;
    let project = kernel::AppLock::Project.acquire(state, &plan.project, true).await;
    let (mut metadata, revision) = mcp::owned_project(state, owner, &plan.project, "publish")?;
    let receipt: Option<String> =
        store(state)?.query_row("SELECT receipt FROM plans WHERE id=?1", [id], |r| r.get(0))?;
    let review: Option<Review> = plan.review_json.as_deref().map(serde_json::from_str).transpose()?;
    if let Some(receipt) = receipt {
        let mut receipt = serde_json::from_str(&receipt)?;
        if let Some(review) = review {
            review.identify(&mut receipt);
        }
        return Ok(PlanStep::Applied(receipt));
    }
    if let Some(deployment) = find_project_deployment(&*state.deployments.read().await, &plan.project) {
        state.kernel.app_recovery.ensure_available(&deployment.id)?;
    }
    anyhow::ensure!(
        plan.managed_policy == crate::builds::managed(),
        "Publication policy changed. Create a new release plan."
    );
    anyhow::ensure!(plan.expires > now_ms(), "Release plan expired.");
    anyhow::ensure!(revision == plan.revision, "Project revision changed. Create a new release plan.");
    let source_revision = super::catalog::sources_revision(&store(state)?, &plan.project)?;
    if source_revision != plan.source_revision {
        return Err(source_revision_refusal(plan.source_revision));
    }
    let mut input = if let Some(review) = &review {
        let build = checked_build(
            state,
            owner,
            &plan.project,
            &review.build_ref,
            &review.candidate_digest,
            &review.artifact_digest,
        )
        .await?;
        anyhow::ensure!(
            build.review.input_digest == review.input_digest,
            "Build inputs changed. Review the build again."
        );
        anyhow::ensure!(
            build.review.activation_context == review.activation_context,
            "Deployment settings changed. Create a new release plan."
        );
        build.input
    } else {
        let input = release_input(state, principal, &plan.transfer, plan.sources.as_deref(), None).await?;
        anyhow::ensure!(!crate::builds::managed() || publish_from_folder(&input), NEEDS_REVIEW);
        input
    };
    anyhow::ensure!(input.project.id == plan.project, "Artifact belongs to another project.");

    if let Some(id) = &plan.assets_transfer {
        anyhow::ensure!(review.is_none(), "Attach assets to project_build before review.");
        input.assets = Some(kernel::app_folders::assets::Upload::from_transfer(state, principal, &plan.project, id)?);
    }
    prepare_publish(state, owner, confirmation, &mut input, &mut metadata).await?;
    let release = kernel::deployments::ProjectRelease {
        plan: id.to_owned(),
        owner: owner.id.clone(),
        revision,
        sources_revision: source_revision,
        metadata,
    };
    Ok(PlanStep::Ready(Box::new(PreparedPlan { input, release, review, _project: project })))
}

struct ReleasePlan {
    project: String,
    revision: u64,
    transfer: String,
    expires: u64,
    sources: Option<String>,
    source_revision: u64,
    review_json: Option<String>,
    managed_policy: bool,
    assets_transfer: Option<String>,
}

const IMPORT_REPLACE: &str = "replace must be sources, data or both.";

pub(crate) enum ImportCatalogueOutcome {
    Answer(Value),
    RestoredAfterRefusal(anyhow::Error),
}

impl ImportCatalogueOutcome {
    pub(crate) fn into_answer(self) -> Result<Value> {
        match self {
            Self::Answer(answer) => Ok(answer),
            Self::RestoredAfterRefusal(refusal) => Err(refusal),
        }
    }
}

pub(crate) async fn import(state: &Konae, owner: &Owner, principal: &str, a: &Value) -> Result<Value> {
    let publication = Box::pin(import_into_catalogue(state, owner, principal, a));
    crate::copies::Pending::through_catalogue(publication).await?.into_answer()
}

fn import_receipt(state: &AppState, target: &Deployment, replace: &str, backup: Value, schema: Value) -> Value {
    let mut receipt = json!({"imported": true, "replace": replace, "backup": backup, "schema": schema});
    if replace != "data" {
        receipt["deployment"] = json!(target);
    }
    if replace != "sources" && target.sign_in_methods.contains(&SignInMethod::Passkey) {
        let origin = kernel::domain::passkey_url(state, target);
        receipt["passkeyNotice"] = json!(format!(
            "Passkeys work at {origin}. If the hostname changed, users can sign in another way and add a new passkey. For users who rely on passkeys alone, reset access for their existing account ID."
        ));
    }
    receipt
}

async fn import_into_catalogue(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    a: &Value,
) -> Result<ImportCatalogueOutcome> {
    use crate::import::{ImportPublication, Outcome};
    let deployment =
        mcp::owned_deployment(state, owner, a["projectId"].as_str().unwrap_or_default(), "publish").await?;
    let replace = a["replace"].as_str().unwrap_or_default();
    let (data, sources) = match replace {
        "sources" => (false, true),
        "data" => (true, false),
        "both" => (true, true),
        _ => anyhow::bail!(IMPORT_REPLACE),
    };
    anyhow::ensure!(data == a.get("package").is_some(), "Pass package exactly when replace is data or both.");
    anyhow::ensure!(
        sources == a.get("transferId").is_some(),
        "Pass transferId exactly when replace is sources or both."
    );
    anyhow::ensure!(
        !a.get("sourcesTransferId").is_some() || sources,
        "Pass sourcesTransferId only when replace is sources or both."
    );
    anyhow::ensure!(
        !a.get("artifactTransferId").is_some() || sources,
        "Pass artifactTransferId only when replace is sources or both."
    );
    anyhow::ensure!(
        a.get("assetsTransferId").is_none() || sources,
        "Pass assetsTransferId only when replace is sources or both."
    );
    let package: Option<crate::package::InitialPackage> =
        a.get("package").map(|value| serde_json::from_value(value.clone())).transpose()?;
    let confirmation = a["confirmSchema"].as_str();
    let project = deployment.project_id.clone();
    let locks = kernel::import::ProjectImport::lock(state, &deployment).await?;
    let (mut metadata, revision) = mcp::owned_project(state, owner, &project, "publish")?;
    let package = match &package {
        Some(package) => Some(crate::package::verify(state, principal, &project, package).await?),
        None => None,
    };
    let release = match a["transferId"].as_str() {
        Some(transfer_id) => {
            let upload = transfers::transfer(state, principal, &json!({"transferId": transfer_id}))?;
            anyhow::ensure!(
                upload["complete"] == true
                    && upload["direction"] == "upload"
                    && upload["projectId"] == project.as_str(),
                "Completed upload for this project required."
            );
            let mut input = release_input(
                state,
                principal,
                transfer_id,
                a["sourcesTransferId"].as_str(),
                a["artifactTransferId"].as_str(),
            )
            .await?;
            anyhow::ensure!(input.project.id == project, "The release belongs to another project.");
            kernel::runtime::keep_private(state, &mut input).await;
            if let Some(id) = a["assetsTransferId"].as_str() {
                let upload = kernel::app_folders::assets::Upload::from_transfer(state, principal, &project, id)?;
                upload
                    .check(
                        kernel::layout::assets(&state.data_root, &deployment.id),
                        input.artifact.files.keys().cloned().collect(),
                    )
                    .await?;
                input.assets = Some(upload);
            }
            let against = match &package {
                Some(package) => package.database_path()?,
                None => None,
            };
            let change = kernel::deployments::validate_import_release(state, &input, against.as_deref()).await?;
            anyhow::ensure!(
                input.initial_package.is_none()
                    && input.initial_signup_policy.is_none()
                    && input.initial_sign_in_methods.is_none()
                    && input.initial_modules.is_none(),
                "An import into an existing app keeps its Signup Policy and sign-in methods, and takes its data as package."
            );
            if change.confirmation().is_some_and(|expected| confirmation != Some(expected.as_str())) {
                return Ok(ImportCatalogueOutcome::Answer(
                    json!({"imported": false, "replace": replace, "schema": change.to_json()}),
                ));
            }
            Some((input, change))
        }
        None => None,
    };

    if let Some((mut input, change)) = release {
        prepare_publish(state, owner, confirmation, &mut input, &mut metadata).await?;
        let result = Box::pin(kernel::import::import_publication(
            &locks,
            package.as_ref(),
            kernel::import::ImportRelease { input, owner: owner.id.clone(), revision, metadata },
        ))
        .await?;
        return Ok(match result {
            ImportPublication::Imported { backup, deployment } => {
                ImportCatalogueOutcome::Answer(import_receipt(state, &deployment, replace, backup, change.to_json()))
            }
            ImportPublication::RestoredAfterRefusal(failure) => ImportCatalogueOutcome::RestoredAfterRefusal(failure),
        });
    }

    let package = package.as_ref().context("A data import requires a package.")?;
    let answer = match kernel::import::import_data(&locks, package, None, confirmation).await? {
        Outcome::NeedsConfirmation(change) => json!({"imported":false,"replace":replace,"schema":change.to_json()}),
        Outcome::Imported { backup, change } => import_receipt(state, &deployment, replace, backup, change.to_json()),
    };
    Ok(ImportCatalogueOutcome::Answer(answer))
}

#[cfg(test)]
pub(crate) async fn restore_import_after_release_failure(
    locks: &kernel::import::ProjectImport<'_>,
    has_package: bool,
    backup: &Value,
    error: anyhow::Error,
) -> Result<ImportCatalogueOutcome> {
    if !has_package {
        return Err(error);
    }
    let id = backup["id"].as_str().ok_or_else(|| anyhow::anyhow!("The import backup has no id."))?;
    locks
        .restore_before_import(id)
        .await
        .map_err(|restore| anyhow::anyhow!("Import failed: {error:#}. Restoring its backup failed: {restore:#}"))?;
    Ok(ImportCatalogueOutcome::RestoredAfterRefusal(error))
}

async fn prepare_publish(
    state: &Konae,
    owner: &Owner,
    confirmation: Option<&str>,
    input: &mut DeployInput,
    metadata: &mut Value,
) -> Result<()> {
    input.contact_email = contact_email(state, owner, &input.project.id, input.contact_email.as_deref()).await?;
    input.schema_confirmation = confirmation.map(str::to_owned);
    metadata["name"] = json!(input.project.name);
    metadata["slug"] = json!(input.project.slug);
    metadata["manifest"] = input.project.manifest.clone();
    Ok(())
}

async fn contact_email(state: &Konae, owner: &Owner, project: &str, given: Option<&str>) -> Result<Option<String>> {
    let given = given
        .map(|given| {
            crate::auth::normalize_email(given).map_err(|_| anyhow::anyhow!(crate::notify::CONTACT_EMAIL_INVALID))
        })
        .transpose()?;
    let deployment = find_project_deployment(&*state.deployments.read().await, project);
    if deployment.is_none() && given.is_some() {
        return Ok(given);
    }
    let kept = deployment.and_then(|deployment| deployment.contact_email);
    Ok(kept.or(given).or_else(|| owner_email(state, &owner.id)))
}

fn owner_email(state: &Konae, owner: &str) -> Option<String> {
    let db = kernel::installation::database::open_with_flags(
        state.data_root.join("konae.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    db.query_row("SELECT email FROM app_users WHERE id = ?1 AND state = 'active'", [owner], |row| row.get(0))
        .optional()
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn data_imports_name_the_destination_for_passkeys() {
        let root = std::env::temp_dir().join(format!("konae-import-notice-{}", Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let installed = Installed {
            hostname: "destination.localhost".into(),
            created_at: 1,
            released_at: None,
            source_digest: None,
            actions: "{}".into(),
            artifact_version: "v1".into(),
            released: None,
        };
        let mut target = Settings::new("app", "App", "app", &json!({})).deployment(installed, &state.public_origin);
        let receipt = |app: &Deployment, mode: &str| import_receipt(&state, app, mode, json!({}), json!({}));
        assert!(receipt(&target, "data").get("passkeyNotice").is_none());
        target.sign_in_methods.push(SignInMethod::Passkey);
        let data = receipt(&target, "data");
        assert!(data.get("deployment").is_none());
        assert!(data["passkeyNotice"].as_str().unwrap().contains("http://destination.localhost"));
        target.sign_in_methods = vec![SignInMethod::Passkey];
        let both = receipt(&target, "both");
        assert_eq!(both["deployment"]["id"], "app");
        assert_eq!(both["passkeyNotice"], data["passkeyNotice"]);
        assert!(receipt(&target, "sources").get("passkeyNotice").is_none());
    }

    #[test]
    fn legacy_package_replay_survives_confirmation_before_or_after_migration() {
        let owner = Owner {
            id: "owner".into(),
            display: None,
            scopes: vec!["publish".into()],
            projects: vec![],
            session: false,
        };
        let receipt = json!({"id":"app"});
        for migrate_first in [false, true] {
            let root = std::env::temp_dir().join(format!("konae-package-replay-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            let path = root.join("konae.sqlite");
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "CREATE TABLE projects(id TEXT PRIMARY KEY, owner TEXT, body TEXT, revision INTEGER, sources INTEGER);
                 CREATE TABLE plans(id TEXT PRIMARY KEY, owner TEXT, project TEXT, revision INTEGER, transfer TEXT, expires INTEGER, receipt TEXT);
                 CREATE TABLE package_imports(package_id TEXT, project TEXT, plan TEXT, PRIMARY KEY(package_id, project));
                 INSERT INTO projects VALUES('app','owner','{}',0,0);
                 INSERT INTO plans VALUES('plan','owner','app',0,'upload',1,NULL);
                 INSERT INTO package_imports VALUES('archive','app','plan');"
            ).unwrap();
            drop(db);
            if migrate_first {
                mcp::initialize_store(&root).unwrap();
            }
            let mut db = Connection::open(&path).unwrap();
            let tx = db.transaction().unwrap();
            (mcp::installation().confirm_release)(
                &tx,
                "app",
                &kernel::deployments::ProjectRelease {
                    plan: "plan".into(),
                    owner: "owner".into(),
                    revision: 0,
                    sources_revision: 0,
                    metadata: json!({}),
                },
                &receipt,
            )
            .unwrap();
            tx.commit().unwrap();
            drop(db);

            let state = Konae::for_test(AppState::for_test(&root));
            assert_eq!(
                confirmed_package_plan(&state, &owner, "app", "archive").unwrap(),
                Some(json!({
                    "planId":"plan","projectId":"app","applied":true,"packageId":"archive","receipt":receipt,
                }))
            );
            let _ = std::fs::remove_dir_all(root);
        }
    }
}
