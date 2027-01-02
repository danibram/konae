use super::{
    AppState, Deployment, NamedLockGuard, Upload, Uuid, Value, database_lock,
    destinations::{DestinationRef, FILE_DESTINATION, upload_folder},
    file_view,
    index::WritableFileIndex,
    json, modules,
    upload::publish_index_entry,
};
use crate::temporary::TemporaryFile;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, future::Future, path::Path};
use tokio::io::AsyncWriteExt;

pub(super) const SAVE_KEY: &str = "functionSaveKey";
pub(super) const SAVE_FINGERPRINT: &str = "functionSaveFingerprint";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FileSaveOptions {
    name: String,
    #[serde(rename = "type")]
    content_type: Option<String>,
    folder: Option<String>,
    visibility: Option<String>,
    to: Option<String>,
    input: Option<BTreeMap<String, Value>>,
    idempotency_key: String,
}

#[derive(Debug)]
pub(crate) enum SaveError {
    Module(crate::refusal::Refusal),
    InvalidInput,
    Conflict,
    DestinationRefused,
    Limit,
    Unavailable,
    Interrupted(&'static str),
}

pub(crate) struct FileSave {
    output: tokio::fs::File,
    staged: TemporaryFile,
    metadata: Value,
    destination: Option<DestinationRef>,
    original: Option<Value>,
    digest: Sha256,
    size: u64,
    maximum: u64,
}

async fn stage_upload(root: &Path) -> Result<(TemporaryFile, tokio::fs::File), SaveError> {
    let directory = root.join("transfers");
    tokio::fs::create_dir_all(&directory).await.map_err(unavailable)?;
    let path = directory.join(format!(".function-upload-{}", Uuid::new_v4()));
    tokio::task::spawn_blocking(move || {
        let file = crate::private_file_options().write(true).create_new(true).open(&path)?;
        Ok::<_, std::io::Error>((TemporaryFile(path), tokio::fs::File::from_std(file)))
    })
    .await
    .map_err(unavailable)?
    .map_err(unavailable)
}

impl FileSave {
    pub(crate) async fn retained_source(
        state: &AppState,
        deployment: &Deployment,
        id: &str,
        destination: &str,
        sha256: &str,
    ) -> anyhow::Result<Value> {
        let source = super::find_file_metadata(state, &deployment.id, id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Missing retained source."))?;
        let owner = source["ownerId"].as_str().unwrap_or_default();
        let binding = &source[FILE_DESTINATION];
        anyhow::ensure!(
            source["retained"] == true
                && source["sha256"] == sha256
                && source[crate::file_intake::retained::MARKER].is_string()
                && binding["id"] == destination
                && crate::accounts::app_store(state, deployment)?.is_active(owner)?
                && super::destinations::readable(state, deployment, owner, binding).await?,
            "The original is no longer available."
        );
        let folder = upload_folder(state, deployment, owner, &serde_json::from_value(binding.clone())?).await?;
        anyhow::ensure!(
            folder.as_deref() == Some(source["folder"].as_str().unwrap_or_default()),
            "The destination changed."
        );
        Ok(source)
    }

    pub(crate) async fn derive(
        state: &AppState,
        deployment: &Deployment,
        source: &Value,
        job: &str,
        markdown: &[u8],
    ) -> Result<Value, SaveError> {
        let actor = source["ownerId"].as_str().ok_or(SaveError::DestinationRefused)?;
        let id = source["id"].as_str().ok_or(SaveError::DestinationRefused)?;
        let binding = &source[FILE_DESTINATION];
        let options: FileSaveOptions = serde_json::from_value(json!({
            "name": format!("{id}.md"), "type": "text/markdown", "to": binding["id"],
            "input": binding["input"], "idempotencyKey": job,
        }))
        .map_err(unavailable)?;
        let mut writer = Self::begin(state, deployment, actor, options).await?;
        writer.metadata[SAVE_KEY] = json!(digest_fields(b"konae-derived-markdown-v1", &[actor, id, job]));
        writer.original = Some(source.clone());
        writer.append(markdown).await?;
        writer.finish(state, deployment, actor, std::future::pending(), || Ok(())).await
    }

    pub(crate) async fn begin(
        state: &AppState,
        deployment: &Deployment,
        actor: &str,
        options: FileSaveOptions,
    ) -> Result<Self, SaveError> {
        modules::require_on(&deployment.modules, "files").map_err(SaveError::Module)?;
        let key = options.idempotency_key.as_str();
        if !crate::accepted_owner_id(actor)
            || !(1..=128).contains(&key.len())
            || !key.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
        {
            return Err(SaveError::InvalidInput);
        }
        let destination = match (options.to, options.input) {
            (None, None) => None,
            (Some(id), Some(input)) if options.folder.is_none() && options.visibility.is_none() => {
                let reference = DestinationRef::new(id, input).ok_or(SaveError::InvalidInput)?;
                upload_folder(state, deployment, actor, &reference)
                    .await
                    .map_err(unavailable)?
                    .ok_or(SaveError::DestinationRefused)?;
                Some(reference)
            }
            _ => return Err(SaveError::InvalidInput),
        };
        let upload = Upload {
            name: Some(&options.name),
            content_type: options.content_type.as_deref(),
            visibility: options.visibility.as_deref(),
            folder: options.folder.as_deref(),
        }
        .prepare(deployment)
        .map_err(|_| SaveError::InvalidInput)?;
        let id = Uuid::new_v4().to_string();
        let mut metadata = upload.metadata(&id, actor, 0, "");
        metadata[SAVE_KEY] = json!(digest_fields(b"konae-file-save-key-v1", &[actor, key]));
        let (staged, output) = stage_upload(&state.data_root).await?;
        Ok(Self {
            output,
            staged,
            metadata,
            destination,
            original: None,
            digest: Sha256::new(),
            size: 0,
            maximum: state.files.limits.max_file_bytes,
        })
    }

    pub(crate) async fn append(&mut self, bytes: &[u8]) -> Result<(), SaveError> {
        let size = self.size.saturating_add(bytes.len() as u64);
        if size > self.maximum {
            return Err(SaveError::Limit);
        }
        self.output.write_all(bytes).await.map_err(unavailable)?;
        self.digest.update(bytes);
        self.size = size;
        Ok(())
    }

    pub(crate) async fn finish(
        self,
        state: &AppState,
        deployment: &Deployment,
        actor: &str,
        interrupted: impl Future<Output = &'static str>,
        check: impl Fn() -> Result<(), &'static str>,
    ) -> Result<Value, SaveError> {
        let Self { mut output, staged, mut metadata, destination, original, digest, size, .. } = self;
        modules::require_on(&deployment.modules, "files").map_err(SaveError::Module)?;
        if size == 0 {
            return Err(SaveError::Limit);
        }
        let guard = tokio::select! {
        biased;
        code = interrupted => return Err(SaveError::Interrupted(code)),
        result = async {
            output.flush().await.map_err(unavailable)?;
            Ok::<NamedLockGuard, SaveError>(database_lock(state, &deployment.id).await) } => result?, };
        drop(output);
        check().map_err(SaveError::Interrupted)?;
        metadata["size"] = json!(size);
        metadata["sha256"] = json!(hex::encode(digest.finalize()));
        let fields = ["name", "type", "visibility", "folder", "sha256"]
            .map(|field| metadata[field].as_str().unwrap_or_default());
        metadata[SAVE_FINGERPRINT] = json!(digest_fields(b"konae-file-save-payload-v1", &fields));
        let index =
            WritableFileIndex::open_locked(state, deployment, guard).await.map_err(|_| SaveError::Unavailable)?;
        state.app_recovery.verify_available(&deployment.id).await.map_err(unavailable)?;
        if let Some(reference) = destination {
            let folder = upload_folder(state, deployment, actor, &reference)
                .await
                .map_err(unavailable)?
                .ok_or(SaveError::DestinationRefused)?;
            let binding = serde_json::to_value(reference).map_err(unavailable)?;
            metadata[SAVE_FINGERPRINT] = json!(digest_fields(
                b"konae-file-save-destination-v1",
                &[metadata[SAVE_FINGERPRINT].as_str().unwrap_or_default(), &binding.to_string()]
            ));
            metadata[FILE_DESTINATION] = binding;
            metadata["ownerOnly"] = json!(true);
            if super::destinations::retained(deployment, &metadata) {
                metadata["retained"] = json!(true);
            }
            if !folder.is_empty() {
                metadata["folder"] = json!(folder);
            }
        }
        let wake = if let Some(source) = original {
            if source[FILE_DESTINATION] != metadata[FILE_DESTINATION]
                || source["folder"] != metadata["folder"]
                || metadata["retained"] != true
                || !index.entries().iter().any(|entry| entry == &source)
                || crate::deployments::deployment_at_release(state, deployment).await.is_none()
                || !crate::accounts::app_store(state, deployment)
                    .and_then(|store| store.is_active(actor))
                    .unwrap_or(false)
            {
                return Err(SaveError::DestinationRefused);
            }
            None
        } else {
            crate::file_intake::retained::prepare(state, deployment, &mut metadata).await.map_err(unavailable)?
        };
        if let Some(previous) = index.entries().iter().find(|file| file[SAVE_KEY] == metadata[SAVE_KEY]) {
            if previous["ownerId"] != actor
                || previous[SAVE_FINGERPRINT] != metadata[SAVE_FINGERPRINT]
                || previous["sha256"] != metadata["sha256"]
                || previous["size"] != size
            {
                return Err(SaveError::Conflict);
            }
            index.sync().await.map_err(|_| SaveError::Unavailable)?;
            return Ok(file_view(deployment, previous, Some(actor)));
        }
        index.check_room(size).await.map_err(|response| {
            if response.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
                SaveError::Limit
            } else {
                SaveError::Unavailable
            }
        })?;
        check().map_err(SaveError::Interrupted)?;
        let id = metadata["id"].as_str().expect("A staged file has an ID");
        // Keep the index lock until the blob and catalog entry have been published.
        state.files.store.put(&deployment.id, id, staged.path()).await.map_err(unavailable)?;
        let result = publish_index_entry(index, deployment, actor, metadata, Some(staged.path()))
            .await
            .map_err(|_| SaveError::Unavailable);
        drop(wake);
        result
    }
}

fn digest_fields(domain: &[u8], fields: &[&str]) -> String {
    let mut digest = Sha256::new();
    digest.update(domain);
    for field in fields {
        digest.update((field.len() as u64).to_be_bytes());
        digest.update(field.as_bytes());
    }
    hex::encode(digest.finalize())
}

fn unavailable(failure: impl std::fmt::Display) -> SaveError {
    eprintln!("konae: could not save a Function file: {failure}");
    SaveError::Unavailable
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{pending, ready};

    fn options(name: &str) -> FileSaveOptions {
        FileSaveOptions {
            name: name.into(),
            content_type: Some("text/plain".into()),
            folder: Some("reports/2026".into()),
            visibility: None,
            to: None,
            input: None,
            idempotency_key: "save-report".into(),
        }
    }

    #[tokio::test]
    async fn concurrent_saves_reuse_the_same_file_and_refuse_changed_payloads() {
        let root = std::env::temp_dir().join(format!("konae-save-{}", Uuid::new_v4()));
        let (state, _) = crate::tests::login_test_state(&root, "public").await;
        let deployment = state.deployments.read().await.values().next().unwrap().clone();
        let attempt = |actor, name, bytes: &'static [u8]| {
            let state = &state;
            let deployment = &deployment;
            async move {
                let mut writer = FileSave::begin(state, deployment, actor, options(name)).await?;
                writer.append(bytes).await?;
                writer.finish(state, deployment, actor, pending(), || Ok(())).await
            }
        };
        let (first, replay) =
            tokio::join!(attempt("alice", "report.txt", b"report"), attempt("alice", "report.txt", b"report"));
        let first = first.unwrap();
        assert_eq!(first, replay.unwrap());
        assert_eq!(first["folder"], "reports/2026");
        assert!(first.get(SAVE_KEY).is_none());
        assert!(first.get(SAVE_FINGERPRINT).is_none());
        assert!(matches!(attempt("alice", "report.txt", b"changed").await, Err(SaveError::Conflict)));
        assert!(matches!(attempt("alice", "different-name.txt", b"report").await, Err(SaveError::Conflict)));
        assert_ne!(first["id"], attempt("bob", "report.txt", b"report").await.unwrap()["id"]);
        assert_eq!(state.files.store.list(&deployment.id).await.unwrap().len(), 2);
        assert!(std::fs::read_dir(root.join("transfers")).unwrap().next().is_none());
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn cancellation_discards_staged_bytes_and_leaves_the_store_empty() {
        let root = std::env::temp_dir().join(format!("konae-save-cancel-{}", Uuid::new_v4()));
        let (mut state, _) = crate::tests::login_test_state(&root, "public").await;
        state.files.limits.max_file_bytes = 4;
        let deployment = state.deployments.read().await.values().next().unwrap().clone();
        let mut writer = FileSave::begin(&state, &deployment, "alice", options("report.txt")).await.unwrap();
        assert!(matches!(writer.append(b"too large").await, Err(SaveError::Limit)));
        writer.append(b"four").await.unwrap();
        let result = writer.finish(&state, &deployment, "alice", ready("cancelled"), || Ok(())).await;
        assert!(matches!(result, Err(SaveError::Interrupted("cancelled"))));
        assert!(state.files.store.list(&deployment.id).await.unwrap().is_empty());
        assert!(std::fs::read_dir(root.join("transfers")).unwrap().next().is_none());
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn a_destination_rechecks_upload_at_confirmation_and_read_on_every_path() {
        retained_destination(false).await;
    }

    #[tokio::test]
    async fn retained_destination_on_s3() {
        retained_destination(true).await;
    }

    async fn retained_destination(s3: bool) {
        use crate::tests::{response_json, signed_in};
        use axum::{
            extract::{Path as AxumPath, State},
            http::StatusCode,
        };
        use rusqlite::{Connection, params};

        let fixtures: Value = serde_json::from_str(include_str!("../file-destinations-cases.json")).unwrap();
        let root = std::env::temp_dir().join(format!("konae-save-destination-{}", Uuid::new_v4()));
        let (mut state, visitor) = crate::tests::login_test_state(&root, "public").await;
        if s3 {
            state.files.store = std::sync::Arc::new(crate::file_store::tests::test_s3_store().await);
        }
        let mut deployment = state.deployments.read().await.values().next().unwrap().clone();
        deployment.actions = fixtures["program"].to_string();
        let program = crate::action_shape::read(&deployment.actions).unwrap();
        super::super::pin_destinations(
            &mut deployment.manifest,
            Some(&fixtures["cases"][1]["value"].to_string()),
            &program,
        )
        .unwrap();
        deployment.modules.get_mut("files").unwrap()["fileAccess"] = json!("app-users");
        state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
        let (alice, alice_id) = signed_in(&state, &deployment.id, &visitor, "alice@example.test");
        let (bob, bob_id) = signed_in(&state, &deployment.id, &visitor, "bob@example.test");
        let db_path = crate::layout::database(&root, &deployment.id);
        crate::initialize_database(&db_path).unwrap();
        let database = Connection::open(db_path).unwrap();
        database
            .execute_batch(
                "CREATE TABLE file_access(patient_id TEXT, member_id TEXT, may_upload INTEGER, may_read INTEGER);",
            )
            .unwrap();
        database
            .execute(
                "INSERT INTO file_access VALUES('demo', ?1, 1, 1), ('elsewhere', ?2, 1, 1)",
                params![alice_id, bob_id],
            )
            .unwrap();
        let destination = || FileSaveOptions {
            to: Some("attachments".into()),
            input: Some(BTreeMap::from([("patientId".into(), json!("demo"))])),
            folder: None,
            ..options("summary.txt")
        };
        assert!(matches!(
            FileSave::begin(&state, &deployment, &bob_id, destination()).await,
            Err(SaveError::DestinationRefused)
        ));
        let mut writer = FileSave::begin(&state, &deployment, &alice_id, destination()).await.unwrap();
        writer.append(b"synthetic note").await.unwrap();
        database.execute("UPDATE file_access SET may_upload=0 WHERE member_id=?1", [&alice_id]).unwrap();
        assert!(matches!(
            writer.finish(&state, &deployment, &alice_id, pending(), || Ok(())).await,
            Err(SaveError::DestinationRefused)
        ));
        assert!(state.files.store.list(&deployment.id).await.unwrap().is_empty());

        database.execute("UPDATE file_access SET may_upload=1 WHERE member_id=?1", [&alice_id]).unwrap();
        let mut writer = FileSave::begin(&state, &deployment, &alice_id, destination()).await.unwrap();
        writer.append(b"synthetic note").await.unwrap();
        let saved = writer.finish(&state, &deployment, &alice_id, pending(), || Ok(())).await.unwrap();
        let id = saved["id"].as_str().unwrap();
        assert_eq!(saved["folder"], "patients/demo");
        assert_eq!(saved["destination"], "attachments");
        assert_eq!(saved["retained"], true);
        assert_eq!(super::super::delete_file(&state, &alice, id).await.status(), StatusCode::FORBIDDEN);
        assert_eq!(super::super::update_file(&state, &alice, id, Some("public")).await.status(), StatusCode::FORBIDDEN);
        assert!(saved.get(FILE_DESTINATION).is_none());
        let files = super::super::FileReads::open(&state, &deployment).unwrap();
        assert!(files.open_file(Some(&alice_id), id, 100).await.unwrap().is_some());
        assert!(files.open_file(Some(&bob_id), id, 100).await.unwrap().is_none());
        assert_eq!(
            super::super::serve_file(State(state.clone()), AxumPath(id.to_owned()), alice.clone()).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            response_json(super::super::list_files(State(state.clone()), alice.clone()).await).await["result"][0]["id"],
            id
        );
        assert_eq!(response_json(super::super::list_files(State(state.clone()), bob).await).await["result"], json!([]));

        database.execute("UPDATE file_access SET may_read=0 WHERE member_id=?1", [&alice_id]).unwrap();
        assert!(files.open_file(Some(&alice_id), id, 100).await.unwrap().is_none());
        assert_eq!(
            super::super::serve_file(State(state.clone()), AxumPath(id.to_owned()), alice.clone()).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            response_json(super::super::list_files(State(state.clone()), alice).await).await["result"],
            json!([])
        );
        drop(database);
        let _ = tokio::fs::remove_dir_all(root).await;
    }
}
