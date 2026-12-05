use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use konae_functions_executor::{Budget, protocol::BODY_CHUNK_BYTES};
use konae_processing::{
    Adapter, ProcessingError,
    ocr::{LocalOcr, MAX_INPUT_BYTES, Scan, ScanInput, default_language},
    sidecar::UnixOcr,
};

use crate::{
    AppState, Deployment,
    files::{FileReadError, FileReads, OpenFile},
};

pub(crate) type OcrAdapter = Arc<dyn Adapter<Scan>>;

pub(crate) fn local(root: &Path) -> OcrAdapter {
    Arc::new(LocalOcr::new(root.join("transfers").join("ocr")))
}

pub(crate) fn configured(root: &Path) -> anyhow::Result<OcrAdapter> {
    let Some(socket) = std::env::var_os("KONAE_OCR_SOCKET").filter(|path| !path.is_empty()) else {
        return Ok(local(root));
    };
    let socket = PathBuf::from(socket);
    anyhow::ensure!(
        socket.is_absolute(),
        "KONAE_OCR_SOCKET must be an absolute path."
    );
    Ok(Arc::new(UnixOcr::new(socket, default_language())))
}

pub(crate) async fn scan(
    state: &AppState,
    deployment: &Deployment,
    actor: &str,
    id: &str,
    language: Option<&str>,
    budget: &Budget,
) -> Result<Option<String>, String> {
    let files = FileReads::open(state, deployment).map_err(|error| error.code)?;
    let Some(file) = files
        .open_file(Some(actor), id, MAX_INPUT_BYTES)
        .await
        .map_err(|failure| match failure {
            FileReadError::Limit => "function.ocr-limit",
            _ => "function.ocr-unavailable",
        })?
    else {
        return Ok(None);
    };
    scan_input(state, file, language, budget).await
}

pub(crate) async fn scan_input(
    state: &AppState,
    file: OpenFile,
    language: Option<&str>,
    budget: &Budget,
) -> Result<Option<String>, String> {
    let size = file.size;
    let content_type = file.content_type.clone();
    let language = language.map(str::to_owned).unwrap_or_else(default_language);
    let stream = futures_util::stream::try_unfold(Some(file), |file| async {
        let Some(mut file) = file else {
            return Ok::<_, std::io::Error>(None);
        };
        let (bytes, done) = file.read_chunk(BODY_CHUNK_BYTES).await?;
        Ok(Some((
            axum::body::Bytes::from(bytes),
            (!done).then_some(file),
        )))
    });
    let input = ScanInput {
        body: Box::pin(tokio_util::io::StreamReader::new(stream)),
        size,
        content_type,
        language,
    };
    budget.check().map_err(|error| error.code())?;
    state
        .ocr
        .execute(input, tokio::time::Instant::from_std(budget.deadline()))
        .await
        .map(Some)
        .map_err(|error| {
            match error {
                ProcessingError::Invalid => "function.ocr-input",
                ProcessingError::Limit => "function.ocr-limit",
                ProcessingError::Unavailable => "function.ocr-unavailable",
                ProcessingError::Deadline => "deadline_exceeded",
            }
            .into()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    use axum::{body::Body, extract::State, http::Request};
    use serde_json::json;

    #[tokio::test]
    async fn oversized_files_and_intake_inputs_report_the_same_limit() {
        let root = Scratch(std::env::temp_dir().join(format!("konae-ocr-limit-{}", uuid::Uuid::new_v4())));
        let (state, _) = crate::tests::login_test_state(&root.0, "private").await;
        let deployment = state.deployments.read().await.values().next().unwrap().clone();
        let size = MAX_INPUT_BYTES + 1;
        let id = uuid::Uuid::new_v4().to_string();
        let directory = crate::layout::files(&root.0, &deployment.id);
        tokio::fs::create_dir_all(&directory).await.unwrap();
        let index = json!([{"id":id, "name":"scan.pdf", "size":size, "ownerId":"owner", "type":"application/pdf"}]);
        tokio::fs::write(directory.join("index.json"), index.to_string()).await.unwrap();
        let budget = Budget::new(std::time::Duration::from_secs(5));
        let http = scan(&state, &deployment, "owner", &id, None, &budget).await;
        let file = OpenFile::from_blob(id, "scan.pdf".into(), "application/pdf".into(), None,
            crate::file_store::Blob { length: size, reader: Box::pin(tokio::io::empty()) });
        let intake = scan_input(&state, file, None, &budget).await;
        assert_eq!(http.unwrap_err(), "function.ocr-limit");
        assert_eq!(intake.unwrap_err(), "function.ocr-limit");
    }

    #[tokio::test]
    #[ignore = "requires Typst and the Poppler executables"]
    async fn scans_an_authorized_pdf_through_files() {
        let root = std::env::temp_dir().join(format!("konae-ocr-test-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir(&root).await.unwrap();
        let scratch = Scratch(root);
        let (state, visitor) = crate::tests::login_test_state(&scratch.0, "public").await;
        let deployment = state
            .deployments
            .read()
            .await
            .values()
            .next()
            .unwrap()
            .clone();
        let (owner_headers, owner) =
            crate::tests::signed_in(&state, &deployment.id, &visitor, "owner@example.test");
        let (_, other) =
            crate::tests::signed_in(&state, &deployment.id, &visitor, "other@example.test");
        let pdf = state
            .documents
            .execute(
                crate::documents::RenderInput {
                    template: "The trail is open.".into(),
                    resources: Default::default(),
                    snapshot: json!({}),
                    typst_version: crate::documents::DEFAULT_TYPST_VERSION.into(),
                },
                tokio::time::Instant::now() + crate::documents::RENDER_TIMEOUT,
            )
            .await
            .unwrap();
        let data = tokio::fs::read(pdf.path()).await.unwrap();
        let upload = json!({
            "name": "sample.pdf",
            "type": "application/pdf",
            "dataUrl": crate::encode_base64(&data),
        });
        let saved = crate::tests::response_json(
            crate::files::upload_file(
                State(state.clone()),
                owner_headers,
                Request::new(Body::from(upload.to_string())),
            )
            .await,
        )
        .await;
        let id = saved["result"]["id"].as_str().unwrap();
        let budget = Budget::new(std::time::Duration::from_secs(10));
        assert_eq!(
            scan(&state, &deployment, &owner, id, None, &budget)
                .await
                .unwrap(),
            Some("The trail is open.".into())
        );
        assert_eq!(
            scan(&state, &deployment, &other, id, None, &budget)
                .await
                .unwrap(),
            None
        );
    }
}
