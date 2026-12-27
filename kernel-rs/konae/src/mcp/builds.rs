use std::time::Duration;

use anyhow::{Context, Result, ensure};
use kernel::runtime::tool;
use serde_json::{Value, json};

use super::{Owner, OwnerToolAccess, OwnerToolGroup, first_granted_scope, owned_project};
use crate::builds::{self, artifacts, jobs};
use crate::database::store;
use crate::projects::{
    build_identity,
    sources::{ensure_no_component, materialize, validate_sources},
};
use crate::{Konae, digest, sources, transfers};

pub(super) const READ: &[&str] = &["read", "write", "publish"];
const START: &[&str] = &["write", "publish"];

pub(super) fn definitions() -> Vec<OwnerToolGroup> {
    let id = json!({"type":"string","minLength":1,"maxLength":128});
    let revision = json!({"type":"integer","minimum":0,"maximum":9007199254740991u64});
    let checksum = json!({"type":"string","minLength":64,"maxLength":64});
    vec![
        (
            OwnerToolAccess::Any(START),
            vec![
                tool(
                    "project_build",
                    "Queue a production build of saved sources or a complete project document uploaded for this project. Attach a completed assetsTransferId before review to replace assets/. Include assetsDigest in the candidate identity. Reusing the requestId with the same inputs recovers the job.",
                    json!({
                        "projectId":id,"baseRevision":revision,"sourcesTransferId":id,"assetsTransferId":id,"candidateDigest":checksum,
                        "mode":{"type":"string","enum":["production"]},"requestId":id
                    }),
                    &[
                        "projectId",
                        "baseRevision",
                        "candidateDigest",
                        "mode",
                        "requestId",
                    ],
                    false,
                ),
                tool(
                    "project_build_cancel",
                    "Cancel a queued build or stop its worker. Read the terminal event with project_build_read.",
                    json!({"projectId":id,"buildId":id}),
                    &["projectId", "buildId"],
                    false,
                ),
            ],
        ),
        (
            OwnerToolAccess::Any(READ),
            vec![
                tool(
                    "project_build_review",
                    "Open the verified production build at the returned URL. Call a Function at its declared mount on the review origin. When auth is on, sign in as review@example.invalid with the temporary password in the URL fragment reviewPassword.",
                    json!({
                        "projectId":id,"buildRef":id,"candidateDigest":checksum,"reviewedArtifactDigest":checksum
                    }),
                    &[
                        "projectId",
                        "buildRef",
                        "candidateDigest",
                        "reviewedArtifactDigest",
                    ],
                    false,
                ),
                tool(
                    "project_build_read",
                    "Read by buildId or requestId. Pass nextCursor as after until result.lastSeq. Use sources to download the frozen source document or artifacts to download the verified inventory and bytes.",
                    json!({
                        "projectId":id,"buildId":id,"requestId":id,"after":revision,
                        "waitMs":{"type":"integer","minimum":0,"maximum":15000},
                        "sources":{"type":"boolean"},"artifacts":{"type":"boolean"},"dependencyDiff":{"type":"boolean"}
                    }),
                    &["projectId"],
                    true,
                ),
            ],
        ),
        (
            OwnerToolAccess::Scope("write"),
            vec![tool(
                "project_dependencies_edit",
                "Queue an exact public npm dependency edit for saved sources. Read the proposed manifest and lock with project_build_read. Save approved changes with project_sources_save at the same revision.",
                json!({
                    "projectId":id,"baseRevision":revision,"root":{"type":"string","enum":["app","app/build"]},
                    "package":{"type":"string","minLength":1,"maxLength":214},"version":{"type":"string","minLength":1,"maxLength":128},"requestId":id
                }),
                &[
                    "projectId",
                    "baseRevision",
                    "root",
                    "package",
                    "version",
                    "requestId",
                ],
                false,
            )],
        ),
    ]
}

fn field<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .with_context(|| format!("{key} is required."))
}

pub(super) async fn call(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    name: &str,
    args: &Value,
) -> Result<Value> {
    let project = field(args, "projectId")?;
    let scopes = match name {
        "project_build_read" | "project_build_review" => READ,
        "project_dependencies_edit" => &["write"],
        _ => START,
    };
    owned_project(state, owner, project, first_granted_scope(owner, scopes))?;
    let mut response = match name {
        "project_build_review" => crate::projects::build_review::open(state, owner, args).await,
        "project_build_read" => read(state, owner, principal, project, args).await,
        "project_build_cancel" => jobs::cancel(
            &builds::open(&state.data_root)?,
            &owner.id,
            project,
            field(args, "buildId")?,
        ),
        _ => admit(state, owner, principal, project, name, args).await,
    }?;
    if let Some(operation) = response.get_mut("operation").and_then(Value::as_object_mut) {
        operation.remove("sourcesTransferId");
        operation.remove("assetsTransferId");
        operation.remove("profile");
    }
    Ok(response)
}

fn operation(name: &str, args: &Value) -> Result<Value> {
    if name == "project_build" {
        ensure!(args["mode"] == "production", "Unsupported build mode.");
        return Ok(json!({"kind":"build","mode":"production"}));
    }
    let package = field(args, "package")?;
    let version = field(args, "version")?;
    let part = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['.', '_', '-'])
            && part.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)) };
    let valid = match package.strip_prefix('@') {
        Some(scoped) => scoped
.split_once('/').is_some_and(|(scope, name)| part(scope) && part(name)), None => part(package), };
    ensure!(valid && package.len() <= 214, "Invalid public npm package name.");
    ensure!(
        version.len() <= 128 && semver::Version::parse(version).is_ok(),
        "An exact npm package version is required.");
    ensure!(matches!(args["root"].as_str(), Some("app" | "app/build")), "Unknown dependency root.");
    Ok(json!({"kind":"dependencies","root":args["root"],"package":package,"version":version}))
}

async fn uploaded_project(
    state: &Konae,
    principal: &str,
    project: &str,
    transfer_id: &str,
) -> Result<Value> {
    let receipt = transfers::transfer(state, principal, &json!({"transferId":transfer_id}))?;
    ensure_no_component(&receipt)?;
    ensure!(
        receipt["projectId"] == project
            && receipt["direction"] == "upload"
            && receipt["complete"] == true,
        "Upload the complete source document for this project.");
    ensure!(
        receipt["size"].as_u64().unwrap_or(u64::MAX) <= kernel::size::MAX_OWNER_UPLOAD_BYTES as u64,
        "Source upload exceeds the owner upload limit.");
    let bytes = tokio::fs::read(transfers::transfer_path(state, transfer_id)?).await?;
    ensure!(
        receipt["size"] == bytes.len() && receipt["sha256"] == digest(&bytes),
        "Source transfer size or checksum changed.");
    Ok(serde_json::from_slice(&bytes)?)
}

fn validate_candidate(project: &Value, id: &str, modules: &Value) -> Result<()> {
    validate_sources(project, id)?;
    if let Some(initial) = project.get("initialSettings") {
        ensure!(modules == &json!({}), "Initial settings require an unpublished project.");
        let object = initial.as_object().context("Invalid initial settings.")?;
        ensure!(
            object.keys().all(|k| matches!(
                k.as_str(),
                "modules" | "signupPolicy" | "signInMethods" | "contactEmail")), "Unknown initial setting.");
        if let Some(modules) = initial.get("modules") {
            kernel::modules::validate_state(&serde_json::from_value(modules.clone())?)?;
        }
        if let Some(value) = initial.get("signupPolicy") {
            let policy: kernel::SignupPolicy = serde_json::from_value(value.clone())?;
            policy.normalized().map_err(anyhow::Error::msg)?;
        }
        if let Some(value) = initial.get("signInMethods") {
            let methods: Vec<kernel::SignInMethod> = serde_json::from_value(value.clone())?;
            let policy = initial.get("signupPolicy").cloned().map(serde_json::from_value)
                .transpose()?.unwrap_or_else(kernel::SignupPolicy::initial);
            kernel::app_accounts::check_methods(
                &methods,
                initial["modules"]["auth"]["on"] != false,
                &policy,
            )?;
        }
        if let Some(email) = initial.get("contactEmail") {
            kernel::auth::normalize_email(
                email
                    .as_str()
                    .context("Expected a contact email address.")?,
).map_err(|_| anyhow::anyhow!("Invalid contact email address."))?;
        }
    }
    let files = project["files"].as_object().context("Missing project files.")?;
    let directories = project["directories"].as_array().context("Missing directories.")?;
    for path in files
        .keys()
        .map(String::as_str)
        .chain(directories.iter().filter_map(Value::as_str))
    {
        let mut parents = path.match_indices('/').map(|(n, _)| &path[..n]);
        ensure!(
            !parents.any(|parent| files.contains_key(parent)),
            "A source file is also a directory in app/{path}.");
    }
    ensure!(
        !directories
.iter().filter_map(Value::as_str).any(|p| files.contains_key(p)), "A source file is also a declared directory.");
    Ok(())
}

async fn admit(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    project: &str,
    name: &str,
    args: &Value,
) -> Result<Value> {
    let mut op = operation(name, args)?;
    let request_id = field(args, "requestId")?;
    let base_revision = args["baseRevision"].as_u64().context("Missing base revision.")?;
    let transfer = args["sourcesTransferId"].as_str();
    let assets_id = args["assetsTransferId"].as_str();
    if let Some(id) = assets_id {
        owner.require("publish", Some(project))?;
        op["assetsTransferId"] = json!(id);
    }
    let signature = digest(&serde_json::to_vec(&json!({
        "operation":op,"baseRevision":base_revision,"candidateDigest":args["candidateDigest"],"uploaded":transfer.is_some()
    }))?);

    let _guard = kernel::AppLock::Project.acquire(state, project, true).await;
    if let Some(previous) = jobs::replay(
        &builds::open(&state.data_root)?,
        &owner.id,
        project,
        request_id,
        &signature,
    )? {
        if let Some(id) = transfer {
            let build_id = field(&previous, "buildId")?;
            if previous["operation"]["sourcesTransferId"] != id {
                let replacement = uploaded_project(state, principal, project, id).await?;
                let frozen = jobs::snapshot(&builds::open(&state.data_root)?, &owner.id, project, build_id)?;
                ensure!(
                    build_identity::candidate_digest(&owner.id, &replacement, &json!({}))?
                        == build_identity::candidate_digest(&owner.id, &frozen, &json!({}))?,
                    "Request ID already belongs to different build inputs.");
            }
        }
        return Ok(previous);
    }
    let _publish = kernel::AppLock::Publication.acquire(state, project, true).await;
    let current: u64 = store(state)?.query_row(
        "SELECT sources FROM projects WHERE id=?1 AND owner=?2",
        rusqlite::params![project, owner.id],
        |r| r.get(0),
    )?;
    ensure!(
        base_revision == current,
        "Sources changed since revision {base_revision}. Current revision is {current}.");
    let profile = builds::job_profile(&builds::admission_profile(state)?, &op);
    let mut snapshot = match transfer {
        Some(id) => uploaded_project(state, principal, project, id).await?,
        None => {
            materialize(state, project).await?;
            sources::read(&state.data_root, project)
.await?.context("Save this project's sources or upload a complete candidate.")? } };
    snapshot
        .as_object_mut()
        .context("Expected a complete source document.")?
        .retain(|key, _| {
            matches!(
                key.as_str(),
                "id" | "name"
                    | "slug"
                    | "files"
                    | "encodings" | "directories" | "manifest" | "updatedAt" | "initialSettings") });
    let modules = builds::modules(state, project).await?;
    validate_candidate(&snapshot, project, &modules)?;
    let upload = if name == "project_build" {
        builds::assets::freeze(state, project, principal, assets_id, &mut snapshot).await?
    } else { None };
    let candidate = build_identity::candidate_digest(&owner.id, &snapshot, &modules)?;
    if name == "project_build" {
        ensure!(
            args["candidateDigest"] == candidate,
            "Candidate digest does not match the frozen sources and module settings.");
    } else if args["root"] == "app/build" {
        ensure!(snapshot["files"]["build.json"].is_string(), "This project has no declared build root.");
    }
    let input = build_identity::input_digest(&candidate, &snapshot, &profile)?;
    op["profile"] = profile;
    if let Some(id) = transfer {
        op["sourcesTransferId"] = json!(id);
    }
    jobs::admit(
        &builds::open(&state.data_root)?,
        &jobs::Admission {
            owner: &owner.id,
            project,
            request_id,
            signature: &signature,
            base_revision,
            candidate_digest: &candidate,
            input_digest: &input,
            assets: upload.as_ref().map(|upload| (state.data_root.as_path(), upload)),
            snapshot: &snapshot,
            modules: &modules,
            operation: &op,
        },
    )
}

async fn read(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    project: &str,
    args: &Value,
) -> Result<Value> {
    let id = match (args["buildId"].as_str(), args["requestId"].as_str()) {
        (Some(id), None) => id.to_owned(),
        (None, Some(request)) => jobs::find_by_request(
            &builds::open(&state.data_root)?,
            &owner.id,
            project,
            request,
        )?,
        _ => anyhow::bail!("Choose buildId or requestId."),
    };
    let after = args["after"].as_u64().unwrap_or(0);
    let wait = Duration::from_millis(args["waitMs"].as_u64().unwrap_or(0).min(15_000));
    let deadline = tokio::time::Instant::now() + wait;
    let mut page = loop {
        let page = jobs::read(&builds::open(&state.data_root)?, &owner.id, project, &id, after)?;
        if page["events"].as_array().is_some_and(|v| !v.is_empty())
            || !page["result"].is_null() || tokio::time::Instant::now() >= deadline { break page;
        }
        tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + Duration::from_millis(150))).await;
    };
    if args["artifacts"] == true {
        let reference = page["result"]["buildRef"].as_str().context("This job has no verified build artifacts.")?;
        page["transfer"] = artifacts::download(state, principal, &owner.id, project, reference).await?;
    }
    if args["dependencyDiff"] == true {
        let bytes = jobs::dependency_diff(&builds::open(&state.data_root)?, &owner.id, project, &id)?;
        page["dependencyDiffTransfer"] = transfers::build_download(state, principal, &bytes, project).await?;
    }
    if args["sources"] == true {
        let mut snapshot = jobs::snapshot(&builds::open(&state.data_root)?, &owner.id, project, &id)?;
        if let Some(fields) = snapshot.as_object_mut() {
            fields.remove("assetsBundle");
            fields.remove("inheritedAssets");
        }
        page["sourcesTransfer"] =
            transfers::build_download(state, principal, &serde_json::to_vec(&snapshot)?, project).await?;
    }
    Ok(page)
}
