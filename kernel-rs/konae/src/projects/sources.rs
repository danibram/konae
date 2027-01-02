use anyhow::Result;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::conversations::NothingWritten;
use crate::database::store;
use crate::mcp::{self, Owner};
use crate::state::Konae;
use crate::transfers;
use crate::*;
use kernel::installation::source_objects;

pub(crate) fn saved_candidate(state: &Konae, owner: &Owner, project: &str) -> Result<(u64, Option<String>)> {
    Ok(store(state)?.query_row(
        "SELECT sources, CASE WHEN candidate_revision=sources THEN saved_candidate END FROM projects WHERE id=?1 AND owner=?2",
        params![project, owner.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

pub(crate) async fn inspect_draft_candidate(
    state: &Konae,
    owner: &Owner,
    project: &str,
) -> Result<(u64, Option<String>)> {
    let _publication = kernel::AppLock::lock_project_publication(state, project, project, true).await;
    let (revision, saved) = saved_candidate(state, owner, project)?;
    if saved.is_some() || revision == 0 {
        return Ok((revision, saved));
    }
    materialize(state, project).await?;
    let modules = crate::builds::modules(state, project).await?;
    let digest = crate::sources::read(&state.data_root, project)
        .await?
        .map(|source| super::build_identity::candidate_digest(&owner.id, &source, &modules))
        .transpose()?;
    Ok((revision, digest))
}

pub(crate) async fn materialize(state: &Konae, id: &str) -> Result<()> {
    source_objects::materialize(&state.data_root, id).await?;
    let marker = crate::layout::private(&state.data_root, id).join(source_objects::REBUILD_PENDING);
    match tokio::fs::read(marker).await {
        Ok(bytes) => {
            let pending: Value = serde_json::from_slice(&bytes)?;
            if pending["sourceVersionMismatch"] == true {
                state.app_recovery.mark_unavailable(id);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

pub(crate) fn validate_sources(source: &Value, id: &str) -> Result<crate::sources::Files> {
    let string = |value: &Value, max: usize| value.as_str().is_some_and(|s| s.len() <= max);
    anyhow::ensure!(
        source["id"] == id
            && string(&source["name"], 80)
            && source["name"].as_str().is_some_and(|s| !s.trim().is_empty())
            && string(&source["slug"], 100)
            && source["updatedAt"].as_u64().is_some(),
        "Invalid project metadata. Send {{ id, name, slug, files, directories, manifest, updatedAt }} with the project's own id, a name of 1 to 80 characters, a slug of up to 100 and updatedAt in milliseconds."
    );
    anyhow::ensure!(
        source["files"].is_object(),
        "Invalid project files. Send files as an object of each path inside app/ and its contents."
    );
    let files = crate::sources::decode_document(source)?;
    crate::sources::check_files(&files)?;
    let directories =
        source["directories"].as_array().ok_or_else(|| anyhow::anyhow!("Invalid project directories."))?;
    anyhow::ensure!(
        directories.len() <= crate::sources::MAX_FILES
            && directories.iter().all(|entry| entry.as_str().is_some_and(crate::sources::holds)),
        "Invalid project directories."
    );
    let manifest = &source["manifest"];
    anyhow::ensure!(
        manifest["version"] == 1 && ["public", "private"].contains(&manifest["visibility"].as_str().unwrap_or("")),
        "Invalid project manifest. Send version 1 and visibility \"public\" or \"private\"."
    );
    Ok(files)
}

pub(crate) fn merge_source_delta(current: &Value, delta: &Value, id: &str) -> Result<Value> {
    anyhow::ensure!(delta["format"] == "delta", "Invalid source update format.");
    let mut merged = current.clone();
    let mut encodings = match merged.get_mut("encodings").map(Value::take) {
        Some(Value::Object(encodings)) => encodings,
        _ => serde_json::Map::new(),
    };
    let files = merged
        .get_mut("files")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow::anyhow!("Saved project files are unavailable."))?;
    let changed = delta["files"].as_object().ok_or_else(|| anyhow::anyhow!("Invalid changed project files."))?;
    let changed_encodings = delta["encodings"].as_object();
    if let Some(encodings) = changed_encodings {
        anyhow::ensure!(
            encodings.iter().all(|(path, encoding)| changed.contains_key(path) && encoding == "base64"),
            "Invalid changed project file encoding."
        );
    }
    for (path, contents) in changed {
        anyhow::ensure!(contents.is_string(), "Invalid changed project file.");
        files.insert(path.clone(), contents.clone());
        if changed_encodings.is_some_and(|items| items.get(path).is_some()) {
            encodings.insert(path.clone(), json!("base64"));
        } else {
            encodings.remove(path);
        }
    }
    let removals = delta["removedPaths"].as_array().ok_or_else(|| anyhow::anyhow!("Invalid removed project paths."))?;
    for path in removals {
        let path = path.as_str().ok_or_else(|| anyhow::anyhow!("Invalid removed project path."))?;
        files.remove(path);
        encodings.remove(path);
    }
    if encodings.is_empty() {
        merged.as_object_mut().unwrap().remove("encodings");
    } else {
        merged["encodings"] = Value::Object(encodings);
    }
    let metadata = delta["metadata"].as_object().ok_or_else(|| anyhow::anyhow!("Invalid project metadata update."))?;
    for key in ["name", "slug", "directories", "manifest", "updatedAt"] {
        let value = metadata.get(key).ok_or_else(|| anyhow::anyhow!("Source metadata is missing {key}."))?;
        merged[key] = value.clone();
    }
    if let Some(initial) = metadata.get("initialSettings") {
        merged["initialSettings"] = initial.clone();
    }
    merged["id"] = json!(id);
    Ok(merged)
}

pub(crate) async fn read_project_upload(
    state: &Konae,
    principal: &str,
    transfer_id: &str,
    project: &str,
    refusal: &str,
) -> Result<Vec<u8>> {
    let upload = transfers::transfer(state, principal, &json!({"transferId": transfer_id}))?;
    anyhow::ensure!(
        upload["complete"] == true && upload["direction"] == "upload" && upload["projectId"] == project,
        "{refusal}"
    );
    ensure_no_component(&upload)?;
    Ok(tokio::fs::read(transfers::transfer_path(state, transfer_id)?).await?)
}

pub(crate) fn ensure_no_component(upload: &Value) -> Result<()> {
    match upload["component"].as_str() {
        Some(component) => anyhow::bail!(
            "This upload names the {component} component of an export. Upload sources and releases without a component."
        ),
        None => Ok(()),
    }
}

const SOURCE_READ_TTL_MS: u64 = 300_000;

fn prune_source_reads(state: &Konae) -> Result<kernel::installation::database::ProtectedConnection> {
    let db = store(state)?;
    db.execute("DELETE FROM source_read_requests WHERE expires<=?1", [now_ms()])?;
    Ok(db)
}

pub(crate) async fn read(state: &Konae, owner: &Owner, principal: &str, a: &Value) -> Result<Value> {
    let id = a["projectId"].as_str().unwrap();
    mcp::owned_project(state, owner, id, "read")?;
    let request_id = a["requestId"].as_str();
    let cancel_request_id = a["cancelRequestId"].as_str();
    anyhow::ensure!(request_id.is_none() || cancel_request_id.is_none(), "Choose requestId or cancelRequestId.");
    for request_id in request_id.into_iter().chain(cancel_request_id) {
        anyhow::ensure!(
            !request_id.is_empty()
                && request_id.len() <= 64
                && request_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
            "Invalid source read request ID."
        );
    }
    let owner_principal = format!("owner:{}", owner.id);
    if let Some(request_id) = cancel_request_id {
        let _guard = kernel::AppLock::Project.acquire(state, id, true).await;
        let existing: Option<(String, Option<String>)> = {
            let db = prune_source_reads(state)?;
            db.query_row(
                "SELECT project,transfer FROM source_read_requests WHERE owner=?1 AND request_id=?2",
                params![owner.id, request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
        };
        if let Some((project, transfer_id)) = existing {
            anyhow::ensure!(project == id, "Source read request ID belongs to another project.");
            if let Some(transfer_id) = transfer_id {
                let _ = transfers::transfer_call(
                    state,
                    &owner_principal,
                    "transfer_cancel",
                    &json!({"transferId":transfer_id}),
                    false,
                )
                .await;
            }
        }
        store(state)?.execute(
                    "INSERT INTO source_read_requests(owner,request_id,project,transfer,cancelled,expires) VALUES(?1,?2,?3,NULL,1,?4) ON CONFLICT(owner,request_id) DO UPDATE SET cancelled=1,expires=excluded.expires",
                    params![owner.id, request_id, id, now_ms().saturating_add(SOURCE_READ_TTL_MS)],
                )?;
        return Ok(json!({"cancelled":true}));
    }

    let _publication = kernel::AppLock::lock_project_publication(state, id, id, true).await;
    materialize(state, id).await?;
    let revision = super::catalog::sources_revision(&prune_source_reads(state)?, id)?;
    if a["metadataOnly"] == true {
        return match crate::sources::read_metadata(&state.data_root, id).await? {
            Some(project) => Ok(json!({"revision":revision,"project":project,"transfer":null})),
            None => Ok(json!({"revision":0,"transfer":null})),
        };
    }
    if let Some(request_id) = request_id {
        let existing: Option<(String, bool)> = store(state)?
            .query_row(
                "SELECT project,cancelled FROM source_read_requests WHERE owner=?1 AND request_id=?2",
                params![owner.id, request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((project, cancelled)) = existing {
            anyhow::ensure!(project == id, "Source read request ID belongs to another project.");
            if cancelled {
                return Ok(json!({"revision":revision,"transfer":null,"cancelled":true}));
            }
            anyhow::bail!("Source read request ID is already active.");
        }
    }
    match crate::sources::read(&state.data_root, id).await? {
        Some(source) => {
            let transfer = transfers::download(state, principal, &serde_json::to_vec(&source)?, Some(id)).await?;
            if let Some(request_id) = request_id {
                store(state)?.execute(
                            "INSERT INTO source_read_requests(owner,request_id,project,transfer,cancelled,expires) VALUES(?1,?2,?3,?4,0,?5)",
                            params![owner.id, request_id, id, transfer["transferId"].as_str(), now_ms().saturating_add(SOURCE_READ_TTL_MS)],
                        )?;
            }
            Ok(
                json!({"revision":revision,"project":{"id":source["id"],"name":source["name"],"slug":source["slug"],"manifest":source["manifest"]},"transfer":transfer}),
            )
        }
        None => Ok(json!({"revision":0,"transfer":null})),
    }
}

pub(crate) fn retained_read_project(state: &Konae, owner: &Owner, transfer_id: &str) -> Result<Option<String>> {
    Ok(store(state)?
        .query_row(
            "SELECT project FROM source_read_requests WHERE owner=?1 AND transfer=?2 AND expires>?3",
            params![owner.id, transfer_id, now_ms()],
            |row| row.get(0),
        )
        .optional()?)
}

pub(crate) fn forget_cancelled_read(state: &Konae, owner: &Owner, project: &str, transfer_id: &str) {
    if let Ok(db) = store(state) {
        let _ = db.execute(
            "DELETE FROM source_read_requests WHERE owner=?1 AND project=?2 AND transfer=?3",
            params![owner.id, project, transfer_id],
        );
    }
}

pub(crate) async fn save(state: &Konae, owner: &Owner, principal: &str, a: &Value) -> Result<Value> {
    let id = a["projectId"].as_str().unwrap();
    let transfer_id = a["transferId"].as_str().unwrap();
    let bytes =
        read_project_upload(state, principal, transfer_id, id, "Completed upload for this project required.").await?;
    let update: Value = serde_json::from_slice(&bytes)?;
    let _publication = kernel::AppLock::lock_project_publication(state, id, id, true).await;
    mcp::owned_project(state, owner, id, "write")?;
    let published = kernel::find_project_deployment(&*state.deployments.read().await, id).is_some();
    let current = super::catalog::sources_revision(&store(state)?, id)?;
    if current != a["expectedRevision"].as_u64().unwrap() {
        return Err(NothingWritten::mark(anyhow::anyhow!(
            "Source revision conflict. Reload the saved project before writing."
        )));
    }
    materialize(state, id).await?;
    let previous = crate::sources::read(&state.data_root, id).await?;
    let source = if update["format"] == "delta" {
        let saved = previous.as_ref().ok_or_else(|| anyhow::anyhow!("Saved project sources are unavailable."))?;
        merge_source_delta(saved, &update, id)?
    } else {
        update
    };
    anyhow::ensure!(current == 0 || previous.is_some(), "Saved project sources are unavailable.");
    validate_sources(&source, id)?;
    let revision = current.checked_add(1).ok_or_else(|| anyhow::anyhow!("Source revision exhausted."))?;
    source_objects::preserve_before_edit(&state.data_root, id).await?;
    crate::sources::write_with_confirmation(
        &state.data_root,
        id,
        &source,
        Box::pin(async {
            let reference = source_objects::capture(&state.data_root, id).await?;
            let candidate = if crate::builds::managed() {
                let mut saved = crate::sources::read(&state.data_root, id)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("Saved project sources are unavailable."))?;
                if let Some(initial) = source.get("initialSettings") {
                    saved["initialSettings"] = initial.clone();
                }
                let modules = crate::builds::modules(state, id).await?;
                Some(super::build_identity::candidate_digest(&owner.id, &saved, &modules)?)
            } else {
                None
            };
            super::catalog::confirm_captured_draft(state, reference.as_ref(), |tx| {
                let changed = tx.execute(
                "UPDATE projects SET sources=?2, candidate_revision=?2, saved_candidate=?4 WHERE id=?1 AND sources=?3",
                params![id, revision, current, candidate],
            )?;
                anyhow::ensure!(changed == 1, "Source revision conflict. Reload the saved project before writing.");
                if !published {
                    tx.execute(
                        "UPDATE projects SET body=json_set(body,'$.name',?2,'$.slug',?3) WHERE id=?1",
                        params![id, source["name"].as_str(), source["slug"].as_str()],
                    )?;
                }
                Ok(())
            })
        }),
    )
    .await?;
    Ok(json!({"revision":revision}))
}
