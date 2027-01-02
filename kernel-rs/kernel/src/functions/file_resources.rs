use crate::{
    AppState, Deployment,
    files::{FileReadError, FileReads, FileSave, FileSaveOptions, OpenFile, SaveError},
};
use konae_functions_executor::{
    Budget, InvocationResources, RequestBodyChunk,
    protocol::{BODY_CHUNK_BYTES, RESOURCE_BYTE_LIMIT, RESOURCE_HANDLE_LIMIT},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{cell::RefCell, collections::BTreeMap, future::Future, time::Duration};

pub(super) const AFTER_ACTION: &str = "function.files-after-action";
pub(super) const UNAVAILABLE: &str = "function.files-unavailable";
pub(super) const LIMIT: &str = "function.files-limit";
pub(super) const INVALID_INPUT: &str = "function.files-input-invalid";
pub(super) const SAVE_CONFLICT: &str = "function.files-save-conflict";
pub(super) const DESTINATION_REFUSED: &str = "function.files-destination-refused";
const MAX_FILE_OPEN_ATTEMPTS: u32 = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScanArgs {
    id: ScanTarget,
    language: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum ScanTarget {
    Whole(String),
    Pages { id: String, first: u32, last: u32 },
}

impl ScanTarget {
    fn parts(&self) -> (&str, Option<konae_processing::ocr::PageRange>) {
        match self {
            Self::Whole(id) => (id, None),
            Self::Pages { id, first, last } => {
                (id, Some(konae_processing::ocr::PageRange { first: *first, last: *last }))
            }
        }
    }

    fn result(&self, text: Option<String>) -> Result<Value, String> {
        match (self, text) {
            (Self::Pages { .. }, Some(report)) => {
                serde_json::from_str(&report).map_err(|_| "function.ocr-unavailable".into())
            }
            (_, value) => Ok(json!(value)),
        }
    }
}

pub(super) struct FileResources<'a> {
    state: &'a AppState,
    deployment: &'a Deployment,
    actor: Option<&'a str>,
    authenticated_post: bool,
    budget: &'a Budget,
    resources: RefCell<Resources>,
}

#[derive(Default)]
struct Resources {
    readers: BTreeMap<u32, OpenFile>,
    writers: BTreeMap<u32, FileSave>,
    attempts: u32,
    opened_bytes: u64,
    written_bytes: usize,
    closed_for_actions: bool,
}

impl<'a> FileResources<'a> {
    pub(super) fn new(
        state: &'a AppState,
        deployment: &'a Deployment,
        actor: Option<&'a str>,
        authenticated_post: bool,
        budget: &'a Budget,
    ) -> Self {
        Self { state, deployment, actor, authenticated_post, budget, resources: RefCell::default() }
    }

    pub(super) fn open(&self, args: Value) -> Result<Value, String> {
        self.open_file(args, |id, remaining| {
            let files = FileReads::open(self.state, self.deployment).map_err(|failure| failure.code)?;
            Ok(async move {
                files.open_file(self.actor, &id, remaining).await.map_err(|failure| {
                    match failure {
                        FileReadError::AuthenticationRequired => "authentication-required",
                        FileReadError::Limit => LIMIT,
                        FileReadError::Index
                        | FileReadError::BlobMissing
                        | FileReadError::Store
                        | FileReadError::Unavailable(_) => UNAVAILABLE,
                    }
                    .into()
                })
            })
        })
    }

    fn open_file<F: Future<Output = Result<Option<OpenFile>, String>>>(
        &self,
        args: Value,
        open: impl FnOnce(String, u64) -> Result<F, String>,
    ) -> Result<Value, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct OpenArgs {
            id: String,
        }

        let mut resources = self.resources.borrow_mut();
        resources.check_storage()?;
        let args: OpenArgs = serde_json::from_value(args).map_err(|_| "function.input-invalid")?;
        let handle = resources.reserve_handle()?;
        let remaining = RESOURCE_BYTE_LIMIT as u64 - resources.opened_bytes;
        match self.wait_for_storage(open(args.id, remaining)?)?? {
            Some(file) => resources.open_reader(handle, file),
            None => Ok(Value::Null),
        }
    }

    pub(super) fn begin_save(&self, args: Value) -> Result<Value, String> {
        let mut resources = self.resources.borrow_mut();
        resources.check_storage()?;
        let actor = self.post_actor()?;
        let options: FileSaveOptions = serde_json::from_value(args).map_err(|_| INVALID_INPUT)?;
        let handle = resources.reserve_handle()?;
        let writer =
            self.wait_for_storage(FileSave::begin(self.state, self.deployment, actor, options))?.map_err(save_error)?;
        resources.writers.insert(handle, writer);
        Ok(json!({"handle": handle}))
    }

    pub(super) fn finish_save(&self, args: Value) -> Result<Value, String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct FinishArgs {
            handle: u32,
        }

        let mut resources = self.resources.borrow_mut();
        resources.check_storage()?;
        let actor = self.post_actor()?;
        let args: FinishArgs = serde_json::from_value(args).map_err(|_| INVALID_INPUT)?;
        let writer = resources.writers.remove(&args.handle).ok_or("worker_protocol_error")?;
        tokio::runtime::Handle::current()
            .block_on(writer.finish(self.state, self.deployment, actor, self.interrupted(), || {
                self.budget.check().map_err(|failure| failure.code())
            }))
            .map_err(save_error)
    }

    pub(super) fn scan(&self, args: Value) -> Result<Value, String> {
        self.resources.borrow().check_storage()?;
        let actor = self.post_actor()?;
        let args: ScanArgs = serde_json::from_value(args).map_err(|_| "function.input-invalid")?;
        let (id, range) = args.id.parts();
        let text = self.wait_for_storage(crate::ocr::scan(
            self.state,
            self.deployment,
            actor,
            id,
            args.language.as_deref(),
            range,
            self.budget,
        ))??;
        args.id.result(text)
    }

    pub(super) fn open_intake(&self, event: &super::intake::IntakeEvent, args: Value) -> Result<Value, String> {
        self.open_file(args, |id, remaining| Ok(async move { self.intake_file(event, &id, remaining).await }))
    }

    async fn intake_file(
        &self,
        event: &super::intake::IntakeEvent,
        id: &str,
        maximum: u64,
    ) -> Result<Option<OpenFile>, String> {
        if let Some(email) = event.email_index() {
            return email.open(id, maximum);
        }
        if id != event.version_id {
            return Ok(None);
        }
        if event.size > maximum {
            return Err(LIMIT.into());
        }
        let blob = event.open_blob(self.state, self.deployment).await.map_err(|_| UNAVAILABLE)?;
        let name = event.path.rsplit('/').next().unwrap_or(&event.path);
        Ok(Some(OpenFile::from_blob(
            event.version_id.clone(),
            name.to_owned(),
            event.content_type().to_owned(),
            None,
            blob,
        )))
    }

    pub(super) fn scan_intake(&self, event: &super::intake::IntakeEvent, args: Value) -> Result<Value, String> {
        self.resources.borrow().check_storage()?;
        let args: ScanArgs = serde_json::from_value(args).map_err(|_| "function.input-invalid")?;
        let (id, range) = args.id.parts();
        let text = self.wait_for_storage(async {
            let Some(file) = self.intake_file(event, id, u64::MAX).await? else {
                return Ok(None);
            };
            crate::ocr::scan_input(self.state, file, args.language.as_deref(), range, self.budget).await
        })??;
        args.id.result(text)
    }

    pub(super) fn render(&self, args: Value) -> Result<Value, String> {
        let mut resources = self.resources.borrow_mut();
        resources.check_storage()?;
        self.post_actor()?;
        let handle = resources.reserve_handle()?;
        let file = self.wait_for_storage(crate::documents::render_for_function(self.state, args, self.budget))??;
        resources.open_reader(handle, file)
    }

    fn post_actor(&self) -> Result<&str, String> {
        if !self.authenticated_post {
            return Err("function.operation-forbidden".into());
        }
        self.actor.ok_or_else(|| "authentication-required".into())
    }

    pub(super) fn enter_actions(&self, method: &str) {
        if method == "GET" && !self.state.app_recovery.protects(&self.deployment.id) {
            return;
        }

        let mut resources = self.resources.borrow_mut();
        resources.closed_for_actions = true;
        resources.readers.clear();
        resources.writers.clear();
    }

    async fn interrupted(&self) -> &'static str {
        loop {
            match self.budget.remaining() {
                Ok(remaining) => tokio::time::sleep(remaining.min(Duration::from_millis(5))).await,
                Err(failure) => return failure.code(),
            }
        }
    }

    fn wait_for_storage<T>(&self, storage: impl Future<Output = T>) -> Result<T, String> {
        self.budget.check().map_err(|error| error.code())?;
        let deadline = tokio::time::Instant::from_std(self.budget.deadline());
        tokio::runtime::Handle::current().block_on(async {
            tokio::select! {
                result = tokio::time::timeout_at(deadline, storage) => {
                    self.budget.check().map_err(|failure| failure.code())?;
                    result.map_err(|_| "deadline_exceeded".into())
                }
                code = self.interrupted() => Err(code.into()),
            }
        })
    }
}

fn save_error(failure: SaveError) -> String {
    match failure {
        SaveError::Module(refusal) => refusal.code,
        SaveError::InvalidInput => INVALID_INPUT,
        SaveError::Conflict => SAVE_CONFLICT,
        SaveError::DestinationRefused => DESTINATION_REFUSED,
        SaveError::Limit => LIMIT,
        SaveError::Unavailable => UNAVAILABLE,
        SaveError::Interrupted(code) => code,
    }
    .into()
}

impl Resources {
    fn open_reader(&mut self, handle: u32, file: OpenFile) -> Result<Value, String> {
        if file.size > RESOURCE_BYTE_LIMIT as u64 - self.opened_bytes {
            return Err(LIMIT.into());
        }
        let mut payload = json!({
            "handle": handle, "id": file.id, "name": file.name, "type": file.content_type, "size": file.size,
        });
        if let Some(folder) = &file.folder {
            payload["folder"] = json!(folder);
        }
        self.opened_bytes += file.size;
        self.readers.insert(handle, file);
        Ok(payload)
    }

    fn reserve_handle(&mut self) -> Result<u32, String> {
        if self.attempts >= MAX_FILE_OPEN_ATTEMPTS || self.readers.len() + self.writers.len() >= RESOURCE_HANDLE_LIMIT {
            return Err(LIMIT.into());
        }
        self.attempts += 1;
        Ok(self.attempts)
    }

    fn check_storage(&self) -> Result<(), String> {
        if self.closed_for_actions {
            return Err(AFTER_ACTION.into());
        }
        Ok(())
    }
}

impl InvocationResources for FileResources<'_> {
    fn read(&self, handle: u32, maximum: usize) -> Result<RequestBodyChunk, String> {
        let mut resources = self.resources.borrow_mut();
        resources.check_storage()?;
        if maximum == 0 || maximum > BODY_CHUNK_BYTES {
            return Err("worker_protocol_error".into());
        }
        let file = resources.readers.get_mut(&handle).ok_or("worker_protocol_error")?;
        let (bytes, done) = self.wait_for_storage(file.read_chunk(maximum))?.map_err(|_| UNAVAILABLE)?;
        if done {
            resources.readers.remove(&handle);
        }
        Ok(RequestBodyChunk::new(bytes, done))
    }

    fn write(&self, handle: u32, bytes: &[u8]) -> Result<(), String> {
        let mut resources = self.resources.borrow_mut();
        resources.check_storage()?;
        self.post_actor()?;
        if bytes.is_empty() || bytes.len() > BODY_CHUNK_BYTES {
            return Err("worker_protocol_error".into());
        }
        let written = resources.written_bytes.saturating_add(bytes.len());
        if written > RESOURCE_BYTE_LIMIT {
            return Err(LIMIT.into());
        }
        let writer = resources.writers.get_mut(&handle).ok_or("worker_protocol_error")?;
        match self.wait_for_storage(writer.append(bytes)).and_then(|result| result.map_err(save_error)) {
            Ok(()) => {
                resources.written_bytes = written;
                Ok(())
            }
            Err(error) => {
                resources.writers.remove(&handle);
                Err(error)
            }
        }
    }

    fn close(&self, handle: u32) {
        let mut resources = self.resources.borrow_mut();
        resources.readers.remove(&handle);
        resources.writers.remove(&handle);
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_protected_query_retires_readers_when_entering_actions() {
        let root = std::env::temp_dir().join(format!("konae-action-readers-{}", uuid::Uuid::new_v4()));
        let (state, _) = crate::tests::login_test_state(&root, "private").await;
        let deployment = state.deployments.read().await.values().next().unwrap().clone();
        let budget = Budget::new(Duration::from_secs(5));
        let files = FileResources::new(&state, &deployment, None, false, &budget);
        let blob = crate::file_store::Blob { length: 1, reader: Box::pin(std::io::Cursor::new([1u8])) };
        let file =
            OpenFile::from_blob("fixture".into(), "fixture".into(), "application/octet-stream".into(), None, blob);
        files.resources.borrow_mut().open_reader(1, file).unwrap();

        files.enter_actions("GET");
        assert!(files.resources.borrow().readers.contains_key(&1));
        state.app_recovery.mark_unavailable(&deployment.id);
        files.enter_actions("GET");
        assert!(files.resources.borrow().readers.is_empty());
        assert_eq!(files.resources.borrow().check_storage().unwrap_err(), AFTER_ACTION);
        std::fs::remove_dir_all(root).unwrap();
    }
}
