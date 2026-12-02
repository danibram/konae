use std::collections::HashMap;

use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::database::store;
use crate::mcp::{self, Owner};
use crate::projects::sources;
use crate::deployments::validate_release;
use crate::state::Konae;
use crate::transfers;
use crate::*;

fn confirmed_package_plan(
    state: &Konae,
    owner: &Owner,
    project: &str,
    package_id: &str,
) -> Result<Option<Value>> {
    let replay: Option<(String, String)> = store(state)?
        .query_row(
            "SELECT p.id, p.receipt FROM package_imports i JOIN plans p ON p.id=i.plan AND p.project=i.project
             WHERE i.package_id=?1 AND i.project=?2 AND p.owner=?3 AND p.receipt IS NOT NULL",
            params![package_id, project, owner.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    replay.map(|(plan, receipt)| Ok(json!({
        "planId": plan,
        "projectId": project,
        "applied": true,
        "packageId": package_id,
        "receipt": serde_json::from_str::<Value>(&receipt)?,
    }))).transpose()
}

pub(crate) fn source_revision_refusal(observed: u64) -> anyhow::Error {
    crate::refusal::refuse("sources.revision-conflict", format!("Sources changed since revision {observed}. Run konae pull --dir <folder>, then publish again.")).into()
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
        let payload: Value =
            serde_json::from_slice(&release_bytes(state, &upload, release_id).await?)?;
        if let Some(components) = payload["initialPackage"]["components"].as_object() {
            ids.extend(
                components
                    .values()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            );
        }
    }
    if let Some(sources) = sources_id {
        ids.push(sources.to_owned());
    }
    ids.push(release_id.to_owned());
    Ok(ids)
}

async fn cleanup_release_uploads(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    plan_id: &str,
) -> Result<()> {
    let (release_id, sources_id, recorded_ids): (String, Option<String>, String) = {
        let db = store(state)?;
        db.query_row(
            "SELECT transfer,sources,cleanup_uploads FROM plans WHERE id=?1 AND owner=?2",
            params![plan_id, owner.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
    };

    let mut ids: Vec<String> = serde_json::from_str(&recorded_ids)?;
    if ids.is_empty() {
        ids = release_upload_ids(state, principal, &release_id, sources_id.as_deref()).await?;
    }
    for transfer_id in ids {
        let still_available = transfers::completed_upload(&state.kernel, principal, &transfer_id)?;
        if still_available {
            transfers::transfer_call(
                state,
                principal,
                "transfer_cancel",
                &json!({"transferId":transfer_id}),
                false,
            )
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
    let direct = db.query_row(
        "SELECT project FROM plans WHERE owner=?1 AND (transfer=?2 OR sources=?2)",
        params![owner.id, transfer_id],
        |row| row.get::<_, String>(0),
    ).optional()?;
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
    anyhow::ensure!(
        upload["complete"] == true && upload["direction"] == "upload",
        "Upload is not complete."
    );
    let mut payload: Value =
        serde_json::from_slice(&release_bytes(state, &upload, transfer_id).await?)?;
    if let Some(artifact_id) = artifact_id {
        anyhow::ensure!(
            payload.get("artifact").is_none(),
            "Send artifact in the release JSON or artifactTransferId, not both."
        );
        let project_id = payload["project"]["id"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Release has no project ID."))?;
        let artifact_upload =
            transfers::transfer(state, principal, &json!({"transferId": artifact_id}))?;
        anyhow::ensure!(
            artifact_upload["complete"] == true
                && artifact_upload["direction"] == "upload"
                && artifact_upload["projectId"] == project_id,
            "Completed artifact upload for this project required."
        );
        sources::ensure_no_component(&artifact_upload)?;
        payload["artifact"] = serde_json::from_slice(
            &tokio::fs::read(transfers::transfer_path(state, artifact_id)?).await?,
        )?;
    }
    let mut input: DeployInput = kernel::functions::parse_deploy_input(payload)?;
    anyhow::ensure!(
        upload["projectId"] == input.project.id,
        "Artifact belongs to another project."
    );
    if let Some(sources_id) = sources_id {
        anyhow::ensure!(
            input.project.files.is_empty() && input.project.encodings.is_empty(),
            "Send the files of app/ in sourcesTransferId or in project.files, not in both."
        );
        let upload = transfers::transfer(state, principal, &json!({"transferId": sources_id}))?;
        anyhow::ensure!(
            upload["complete"] == true
                && upload["direction"] == "upload"
                && upload["projectId"] == input.project.id,
            "Completed upload of the sources for this project required."
        );
        sources::ensure_no_component(&upload)?;
        let bytes = tokio::fs::read(transfers::transfer_path(state, sources_id)?).await?;
        let sources: ReleaseSources = serde_json::from_slice(&bytes).map_err(|error_value| {
            anyhow::anyhow!(
                "The sources upload must be the JSON {{ files, encodings }}: {error_value}"
            )
        })?;
        input.project.files = sources.files;
        input.project.encodings = sources.encodings;
        input.project.directories = sources.directories;
    }
    Ok(input)
}

pub(crate) async fn export(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    a: &Value,
) -> Result<Value> {
    let deployment = mcp::owned_deployment(
        state,
        owner,
        a["projectId"].as_str().unwrap(),
        "export_data",
    )
    .await?;
    crate::package::export(state, deployment, principal, |deployment| {
        let (_, published) =
            mcp::owned_project(state, owner, &deployment.project_id, "export_data")?;
        let sources: Option<u64> = store(state)?
            .query_row(
                "SELECT sources FROM projects WHERE id=?1",
                [&deployment.project_id],
                |r| r.get(0),
            )
            .optional()?
            .filter(|saves: &u64| *saves > 0);
        Ok(crate::package::Revisions { published, sources })
    })
    .await
}

pub(crate) async fn plan(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    a: &Value,
) -> Result<Value> {
    let transfer_id = a["transferId"].as_str().unwrap();
    let sources_id = a["sourcesTransferId"].as_str();
    let input = release_input(state, principal, transfer_id, sources_id, None).await?;
    let artifact_sha256 =
        transfers::transfer(state, principal, &json!({"transferId": transfer_id}))?["sha256"]
            .clone();
    let _guard = kernel::AppLock::Project.acquire(state, &input.project.id, true).await;
    let (_, revision) = mcp::owned_project(state, owner, &input.project.id, "publish")?;
    let package_id = input.initial_package.as_ref().map(|package| package.manifest.package_id.as_str());
    if let Some(package_id) = package_id
        && let Some(replay) = confirmed_package_plan(state, owner, &input.project.id, package_id)?
    {
        return Ok(replay);
    }
    let source_revision: u64 = store(state)?.query_row(
        "SELECT sources FROM projects WHERE id=?1",
        [&input.project.id],
        |r| r.get(0),
    )?;
    let has_deployment =
        find_project_deployment(&*state.deployments.read().await, &input.project.id).is_some();
    let observed = a["observedSourcesRevision"].as_u64();
    if (has_deployment || source_revision > 0) && observed != Some(source_revision) {
        return Err(source_revision_refusal(observed.unwrap_or(0)));
    }
    if let Some(package) = input.initial_package.as_ref() {
        crate::package::verify(state, principal, &input.project.id, package).await?;
    }
    let schema = validate_release(state, &input, None).await?;
    let _prepared_pin = kernel::functions::prepare_artifact(&state.kernel, input.server_artifact.as_ref()).await?;

    let existing = find_project_deployment(&*state.deployments.read().await, &input.project.id);
    let (hostname, first_release) = match existing {
        Some(deployment) => (Some(deployment.hostname), false),
        None => (
            crate::hostname::planned(state, &input.project.slug, &input.project.id).await,
            true,
        ),
    };
    let url = hostname
        .as_deref()
        .map(|hostname| deployment_url(&state.public_origin, hostname));
    let id = Uuid::new_v4().to_string();
    let expires = now_ms() + 900_000;

    let cleanup_uploads = release_upload_ids(state, principal, transfer_id, sources_id).await?;
    store(state)?.execute(
        "INSERT INTO plans(id,owner,project,revision,transfer,expires,sources,source_revision,cleanup_uploads,package_id)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![id, owner.id, input.project.id, revision, transfer_id, expires, sources_id, source_revision, serde_json::to_string(&cleanup_uploads)?, package_id],
    )?;
    Ok(
        json!({"planId":id,"projectId":input.project.id,"expectedRevision":revision,"expectedSourcesRevision":source_revision,"artifactSha256":artifact_sha256,"visibility":input.visibility,"expiresAt":expires,"schema":schema.to_json(),"hostname":hostname,"url":url,"firstRelease":first_release}),
    )
}

pub(crate) async fn read_receipt(state: &Konae, owner: &Owner, project: &str, plan: &str) -> Result<Value> {
    owner.require("read", Some(project))?;
    let _publication = kernel::AppLock::Project.acquire(state, project, false).await;
    let db = store(state)?;
    let (source_revision, receipt): (u64, Option<String>) = db.query_row(
        "SELECT plans.source_revision, plans.receipt
         FROM plans JOIN projects ON projects.id=plans.project AND projects.owner=plans.owner
         WHERE plans.id=?1 AND plans.project=?2 AND plans.owner=?3",
        params![plan, project, owner.id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?.context("Release plan not found or access denied.")?;
    db.verify_read()?;
    let receipt: Option<Value> = receipt.as_deref().map(serde_json::from_str).transpose()?;
    Ok(json!({
        "planId": plan,
        "projectId": project,
        "sourcesRevision": receipt.as_ref().map(|_| source_revision + 1),
        "receipt": receipt,
    }))
}

pub(crate) async fn apply(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    a: &Value,
) -> Result<Value> {
    let id = a["planId"].as_str().unwrap();
    let receipt = apply_plan(state, owner, principal, id, a["confirmSchema"].as_str()).await?;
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
    let plan = store(state)?.query_row(
        "SELECT project, revision, transfer, expires, sources, source_revision
         FROM plans WHERE id=?1 AND owner=?2",
        params![id, owner.id],
        |r| Ok(ReleasePlan {
            project: r.get(0)?,
            revision: r.get(1)?,
            transfer: r.get(2)?,
            expires: r.get(3)?,
            sources: r.get(4)?,
            source_revision: r.get(5)?,
        }),
    )?;
    mcp::owned_project(state, owner, &plan.project, "publish")?;
    if let Some(deployment) = find_project_deployment(&*state.deployments.read().await, &plan.project) {
        state.kernel.app_recovery.ensure_available(&deployment.id)?;
    }
    let _guard = kernel::AppLock::Project.acquire(state, &plan.project, true).await;
    let (mut metadata, revision) = mcp::owned_project(state, owner, &plan.project, "publish")?;
    let receipt: Option<String> =
        store(state)?
            .query_row("SELECT receipt FROM plans WHERE id=?1", [id], |r| r.get(0))?;
    if let Some(receipt) = receipt {
        return Ok(serde_json::from_str(&receipt)?);
    }
    anyhow::ensure!(plan.expires > now_ms(), "Release plan expired.");
    anyhow::ensure!(
        revision == plan.revision,
        "Project revision changed. Create a new release plan."
    );
    let source_revision: u64 = store(state)?.query_row("SELECT sources FROM projects WHERE id=?1", [&plan.project], |r| r.get(0))?;
    if source_revision != plan.source_revision {
        return Err(source_revision_refusal(plan.source_revision));
    }
    let mut input = release_input(state, principal, &plan.transfer, plan.sources.as_deref(), None).await?;
    anyhow::ensure!(input.project.id == plan.project, "Artifact belongs to another project.");

    input.contact_email = contact_email(state, owner, &plan.project, input.contact_email.as_deref()).await?;
    input.schema_confirmation = confirmation.map(str::to_owned);
    metadata["name"] = json!(input.project.name);
    metadata["slug"] = json!(input.project.slug);
    metadata["manifest"] = input.project.manifest.clone();
    let release = kernel::deployments::ProjectRelease {
        plan: id.to_owned(),
        owner: owner.id.clone(),
        revision,
        sources_revision: source_revision,
        metadata,
    };
    kernel::deployments::deploy_project(state, input, release).await
}

struct ReleasePlan {
    project: String,
    revision: u64,
    transfer: String,
    expires: u64,
    sources: Option<String>,
    source_revision: u64,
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

pub(crate) async fn import(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    a: &Value,
) -> Result<Value> {
    crate::copies::Pending::through_catalogue(import_into_catalogue(state, owner, principal, a))
        .await?
        .into_answer()
}

async fn import_into_catalogue(
    state: &Konae,
    owner: &Owner,
    principal: &str,
    a: &Value,
) -> Result<ImportCatalogueOutcome> {
    use crate::import::{ImportPublication, Outcome};
    let deployment = mcp::owned_deployment(
        state,
        owner,
        a["projectId"].as_str().unwrap_or_default(),
        "publish",
    )
    .await?;
    let replace = a["replace"].as_str().unwrap_or_default();
    let (data, sources) = match replace {
        "sources" => (false, true),
        "data" => (true, false),
        "both" => (true, true),
        _ => anyhow::bail!(IMPORT_REPLACE),
    };
    anyhow::ensure!(
        data == a.get("package").is_some(),
        "Pass package exactly when replace is data or both."
    );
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
    let package: Option<crate::package::InitialPackage> = a
        .get("package")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()?;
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
            let upload =
                transfers::transfer(state, principal, &json!({"transferId": transfer_id}))?;
            anyhow::ensure!(
                upload["complete"] == true
                    && upload["direction"] == "upload"
                    && upload["projectId"] == project.as_str(),
                "Completed upload for this project required."
            );
            let mut payload: Value =
                serde_json::from_slice(&release_bytes(state, &upload, transfer_id).await?)?;
            let input = release_input(
                state,
                principal,
                transfer_id,
                a["sourcesTransferId"].as_str(),
                a["artifactTransferId"].as_str(),
            )
            .await?;
            payload["project"]["files"] = json!(&input.project.files);
            payload["project"]["encodings"] = json!(&input.project.encodings);
            payload["project"]["directories"] = json!(&input.project.directories);
            payload["artifact"] = json!({
                "version": input.artifact.version,
                "entrypoint": input.artifact.entrypoint,
                "files": input.artifact.files,
                "encodings": input.artifact.encodings,
            });
            anyhow::ensure!(
                input.project.id == project,
                "The release belongs to another project."
            );
            let against = match &package {
                Some(package) => package.database_path()?,
                None => None,
            };
            let change =
                kernel::deployments::validate_import_release(state, &input, against.as_deref()).await?;
            anyhow::ensure!(
                input.initial_package.is_none()
                    && input.initial_signup_policy.is_none()
                    && input.initial_sign_in_methods.is_none()
                    && input.initial_modules.is_none(),
                "An import into an existing app keeps its Signup Policy and sign-in methods, and takes its data as package."
            );
            if change
                .confirmation()
                .is_some_and(|expected| confirmation != Some(expected.as_str()))
            {
                return Ok(ImportCatalogueOutcome::Answer(
                    json!({"imported": false, "replace": replace, "schema": change.to_json()}),
                ));
            }
            Some((payload, change))
        }
        None => None,
    };

    if let Some((mut payload, change)) = release {
        let email = contact_email(state, owner, &project, payload["contactEmail"].as_str()).await?;
        payload["contactEmail"] = json!(email);
        payload["schemaConfirmation"] = json!(confirmation);
        for key in ["name", "slug", "manifest"] {
            if let Some(value) = payload["project"].get(key) { metadata[key] = value.clone(); }
        }
        let input = kernel::functions::parse_deploy_input(payload)?;
        let result = kernel::import::import_publication(
            &locks, package.as_ref(), kernel::import::ImportRelease {
                input, owner: owner.id.clone(), revision, metadata,
            },
        ).await?;
        return Ok(match result {
            ImportPublication::Imported { backup, deployment } => ImportCatalogueOutcome::Answer(
                json!({"imported":true, "replace":replace, "backup":backup, "schema":change.to_json(), "deployment":deployment}),
            ),
            ImportPublication::RestoredAfterRefusal(failure) => ImportCatalogueOutcome::RestoredAfterRefusal(failure),
        });
    }

    let package = package.as_ref().context("A data import requires a package.")?;
    let answer = match kernel::import::import_data(&locks, package, None, confirmation).await? {
        Outcome::NeedsConfirmation(change) => json!({"imported":false,"replace":replace,"schema":change.to_json()}),
        Outcome::Imported { backup, change } => json!({"imported":true,"replace":replace,"backup":backup,"schema":change.to_json()}),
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
    let id = backup["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("The import backup has no id."))?;
    locks.restore_before_import(id)
        .await
        .map_err(|restore| {
            anyhow::anyhow!("Import failed: {error:#}. Restoring its backup failed: {restore:#}")
        })?;
    Ok(ImportCatalogueOutcome::RestoredAfterRefusal(error))
}

async fn contact_email(
    state: &Konae,
    owner: &Owner,
    project: &str,
    given: Option<&str>,
) -> Result<Option<String>> {
    let given = given
        .map(|given| {
            crate::auth::normalize_email(given)
                .map_err(|_| anyhow::anyhow!(crate::notify::CONTACT_EMAIL_INVALID))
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
    db.busy_timeout(std::time::Duration::from_secs(5)).ok()?;
    db.query_row(
        "SELECT email FROM app_users WHERE id = ?1 AND state = 'active'",
        [owner],
        |row| row.get(0),
    )
    .optional()
    .ok()
    .flatten()
}


#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn legacy_package_replay_survives_confirmation_before_or_after_migration() {
        let owner = Owner {
            id: "owner".into(), display: None, scopes: vec!["publish".into()], projects: vec![], session: false,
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
            (mcp::installation().confirm_release)(&tx, "app", &kernel::deployments::ProjectRelease {
                plan: "plan".into(), owner: "owner".into(), revision: 0, sources_revision: 0, metadata: json!({}),
            }, &receipt).unwrap();
            tx.commit().unwrap();
            drop(db);

            let state = Konae::for_test(AppState::for_test(&root));
            assert_eq!(confirmed_package_plan(&state, &owner, "app", "archive").unwrap(), Some(json!({
                "planId":"plan","projectId":"app","applied":true,"packageId":"archive","receipt":receipt,
            })));
            let _ = std::fs::remove_dir_all(root);
        }
    }
}
