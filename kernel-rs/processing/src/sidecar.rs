use std::{
    io,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::TryStreamExt;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::{
    net::{UnixListener, UnixStream},
    sync::Semaphore,
    time::{Instant, timeout_at},
};
use tokio_util::io::{ReaderStream, StreamReader};

use crate::{
    Adapter, Operation, ProcessingError as Error, ProcessingFuture,
    ocr::{LocalOcr, MAX_SCAN_DURATION, MAX_TEXT_BYTES, Scan, ScanInput, bounded_scan, supports_language},
};

pub const PAGES_ID: &str = "ocr.pages/1";
const PAGES_PATH: &str = "/v1/ocr/pages";
const RANGE: &str = "x-konae-ocr-pages";
const SCAN_PATH: &str = "/v1/ocr/scan";
const CAPABILITIES_PATH: &str = "/v1/capabilities";
const BUDGET: &str = "x-konae-budget-ms";
const LANGUAGE: &str = "x-konae-ocr-language";
const MAX_BUDGET_MS: u64 = MAX_SCAN_DURATION.as_millis() as u64;

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Capabilities {
    operations: Vec<String>,
    languages: Vec<String>,
}

pub struct UnixOcr {
    socket: PathBuf,
    language: String,
    slots: Semaphore,
}

impl UnixOcr {
    pub fn new(socket: PathBuf, language: String) -> Self {
        Self { socket, language, slots: Semaphore::new(2) }
    }

    pub async fn check(&self) -> Result<(), Error> {
        let request = Request::get(CAPABILITIES_PATH)
            .header(header::HOST, "konae-ocr")
            .body(Body::empty())
            .map_err(|_| Error::Unavailable)?;
        let (status, response) = timeout_at(Instant::now() + Duration::from_secs(2), self.request(request, 4096))
            .await
            .map_err(|_| Error::Unavailable)??;
        let capabilities: Capabilities = serde_json::from_slice(&response).map_err(|_| Error::Unavailable)?;
        if status == StatusCode::OK
            && [Scan::ID, PAGES_ID].iter().all(|required| capabilities.operations.iter().any(|id| id == required))
            && supports_language(&capabilities.languages, &self.language)
        {
            Ok(())
        } else {
            Err(Error::Unavailable)
        }
    }

    async fn request(&self, request: Request, maximum: usize) -> Result<(StatusCode, Bytes), Error> {
        let stream = UnixStream::connect(&self.socket).await.map_err(|_| Error::Unavailable)?;
        let (mut client, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(|_| Error::Unavailable)?;
        let _connection = Connection(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let response = client.send_request(request).await.map_err(|_| Error::Unavailable)?;
        let status = response.status();
        let body = Limited::new(response.into_body(), maximum)
            .collect()
            .await
            .map_err(|error| if error.is::<LengthLimitError>() { Error::Limit } else { Error::Unavailable })?
            .to_bytes();
        Ok((status, body))
    }

    async fn scan(&self, input: ScanInput, deadline: Instant) -> Result<String, Error> {
        input.extension()?;
        let _slot = self.slots.acquire().await.map_err(|_| Error::Unavailable)?;
        let provisioned_ms =
            deadline.saturating_duration_since(Instant::now()).as_millis().clamp(1, MAX_BUDGET_MS.into());
        let mut request = Request::post(if input.range.is_some() { PAGES_PATH } else { SCAN_PATH });
        if let Some(range) = input.range {
            request = request.header(RANGE, serde_json::to_string(&range).map_err(|_| Error::Invalid)?);
        }
        let request = request
            .header(header::HOST, "konae-ocr")
            .header(header::CONTENT_TYPE, &input.content_type)
            .header(header::CONTENT_LENGTH, input.size)
            .header(BUDGET, provisioned_ms.to_string())
            .header(LANGUAGE, &input.language)
            .body(Body::from_stream(ReaderStream::with_capacity(input.body, 64 * 1024)))
            .map_err(|_| Error::Invalid)?;
        let (status, body) = self.request(request, MAX_TEXT_BYTES).await?;
        if status != StatusCode::OK {
            return Err(serde_json::from_slice::<Error>(&body)
                .ok()
                .filter(|error| error_status(*error) == status)
                .unwrap_or(Error::Unavailable));
        }
        String::from_utf8(body.into()).map_err(|_| Error::Unavailable)
    }
}

struct Connection(tokio::task::JoinHandle<()>);

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Adapter<Scan> for UnixOcr {
    fn check(&self) -> ProcessingFuture<'_, ()> {
        Box::pin(UnixOcr::check(self))
    }

    fn execute(&self, input: ScanInput, deadline: Instant) -> ProcessingFuture<'_, String> {
        bounded_scan(deadline, |deadline| self.scan(input, deadline))
    }
}

fn router(processor: Arc<dyn Adapter<Scan>>, languages: Vec<String>) -> Router {
    let capabilities = Capabilities { operations: vec![Scan::ID.into(), PAGES_ID.into()], languages };
    Router::new()
        .route(CAPABILITIES_PATH, get(move || async move { Json(capabilities) }))
        .route(SCAN_PATH, post(scan))
        .route(PAGES_PATH, post(scan))
        .with_state(processor)
}

async fn scan(State(processor): State<Arc<dyn Adapter<Scan>>>, request: Request) -> Response {
    match run_scan(processor, request).await {
        Ok(text) if text.len() <= MAX_TEXT_BYTES => text.into_response(),
        Ok(_) => (error_status(Error::Limit), Json(Error::Limit)).into_response(),
        Err(error) => (error_status(error), Json(error)).into_response(),
    }
}

async fn run_scan(processor: Arc<dyn Adapter<Scan>>, request: Request) -> Result<String, Error> {
    let (parts, body) = request.into_parts();
    let get = |name| parts.headers.get(name).and_then(|value| value.to_str().ok()).ok_or(Error::Invalid);
    let size = get(header::CONTENT_LENGTH.as_str())?.parse::<u64>().map_err(|_| Error::Invalid)?;
    let budget = get(BUDGET)?.parse::<u64>().map_err(|_| Error::Invalid)?;
    if !(1..=MAX_BUDGET_MS).contains(&budget) {
        return Err(Error::Invalid);
    }
    let deadline = Instant::now() + Duration::from_millis(budget);
    let input = ScanInput {
        body: Box::pin(StreamReader::new(TryStreamExt::map_err(body.into_data_stream(), io::Error::other))),
        size,
        content_type: get(header::CONTENT_TYPE.as_str())?.to_owned(),
        language: get(LANGUAGE)?.to_owned(),
        range: if parts.uri.path() == PAGES_PATH {
            Some(serde_json::from_str(get(RANGE)?).map_err(|_| Error::Invalid)?)
        } else {
            None
        },
    };
    input.extension()?;
    timeout_at(deadline, processor.execute(input, deadline)).await.map_err(|_| Error::Deadline)?
}

fn error_status(error: Error) -> StatusCode {
    match error {
        Error::Invalid => StatusCode::BAD_REQUEST,
        Error::Limit => StatusCode::PAYLOAD_TOO_LARGE,
        Error::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        Error::Deadline => StatusCode::GATEWAY_TIMEOUT,
    }
}

pub async fn listen(path: &Path) -> io::Result<UnixListener> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(entry) if entry.file_type().is_socket() => match UnixStream::connect(path).await {
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                tokio::fs::remove_file(path).await?;
            }
            _ => {
                return Err(io::Error::new(io::ErrorKind::AddrInUse, "OCR socket is in use"));
            }
        },
        Ok(_) => {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "OCR socket path is not a socket"));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660)).await?;
    Ok(listener)
}

pub async fn serve(listener: UnixListener, scratch: PathBuf, languages: Vec<String>) -> io::Result<()> {
    axum::serve(listener, router(Arc::new(LocalOcr::new(scratch)), languages)).await
}
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncReadExt, sync::Notify, time::timeout};

    struct BlockingProcessor {
        started: Notify,
        stopped: Notify,
    }

    struct Stopped<'a>(&'a Notify);

    impl Drop for Stopped<'_> {
        fn drop(&mut self) {
            self.0.notify_one();
        }
    }

    impl Adapter<Scan> for BlockingProcessor {
        fn execute(&self, mut input: ScanInput, _: Instant) -> ProcessingFuture<'_, String> {
            Box::pin(async move {
                let _stopped = Stopped(&self.stopped);
                let mut bytes = Vec::new();
                input.body.read_to_end(&mut bytes).await.unwrap();
                assert_eq!(bytes, b"authorized bytes");
                self.started.notify_one();
                std::future::pending().await
            })
        }
    }

    struct BoundaryText;

    impl Adapter<Scan> for BoundaryText {
        fn execute(&self, input: ScanInput, _: Instant) -> ProcessingFuture<'_, String> {
            Box::pin(async move { Ok("\0".repeat(MAX_TEXT_BYTES + usize::from(input.language == "spa"))) })
        }
    }

    #[tokio::test]
    async fn a_scan_only_sidecar_cannot_serve_the_range_overload() {
        let socket = Path::new("/tmp").join(format!("legacy-ocr-{}.sock", uuid::Uuid::new_v4().simple()));
        let listener = listen(&socket).await.unwrap();
        let app = Router::new().route(
            CAPABILITIES_PATH,
            get(|| async { Json(Capabilities { operations: vec![Scan::ID.into()], languages: vec!["eng".into()] }) }),
        );
        let worker = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result = UnixOcr::new(socket.clone(), "eng".into()).check().await;
        worker.abort();
        tokio::fs::remove_file(socket).await.unwrap();
        assert_eq!(result, Err(Error::Unavailable));
    }

    #[tokio::test]
    async fn scan_bounds_the_utf8_response_on_the_wire() {
        let root = Path::new("/tmp").join(format!("ocr-limit-{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::create_dir(&root).await.unwrap();
        let socket = root.join("ocr.sock");
        let listener = listen(&socket).await.unwrap();
        let app = router(Arc::new(BoundaryText), vec!["eng".into()]);
        let worker = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = UnixOcr::new(socket.clone(), "eng".into());
        client.check().await.unwrap();
        assert_eq!(UnixOcr::new(socket, "eng+spa".into()).check().await, Err(Error::Unavailable));

        let request = Request::post(SCAN_PATH)
            .header(header::HOST, "konae-ocr")
            .header(header::CONTENT_TYPE, "image/png")
            .header(header::CONTENT_LENGTH, "0")
            .header(BUDGET, "2000")
            .header(LANGUAGE, "eng")
            .body(Body::empty())
            .unwrap();
        let (status, body) = client.request(request, MAX_TEXT_BYTES).await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.as_ref(), vec![0; MAX_TEXT_BYTES]);

        let result = client
            .execute(
                ScanInput {
                    range: None,
                    body: Box::pin(tokio::io::empty()),
                    size: 0,
                    content_type: "image/png".into(),
                    language: "spa".into(),
                },
                Instant::now() + Duration::from_secs(2),
            )
            .await;
        assert_eq!(result, Err(Error::Limit));

        worker.abort();
        let _ = worker.await;
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn disconnect_cancels_running_work_and_restart_reuses_the_socket() {
        let root = Path::new("/tmp").join(format!("ocr-worker-{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::create_dir(&root).await.unwrap();
        let socket = root.join("ocr.sock");
        let listener = listen(&socket).await.unwrap();
        assert_eq!(listen(&socket).await.unwrap_err().kind(), io::ErrorKind::AddrInUse);
        let processor = Arc::new(BlockingProcessor { started: Notify::new(), stopped: Notify::new() });
        let app = router(processor.clone(), vec!["eng".into(), "spa".into()]);
        let worker = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Arc::new(UnixOcr::new(socket.clone(), "spa+eng".into()));
        client.check().await.unwrap();

        let scan = tokio::spawn({
            let client = client.clone();
            async move {
                client
                    .execute(
                        ScanInput {
                            range: None,
                            body: Box::pin(&b"authorized bytes"[..]),
                            size: 16,
                            content_type: "image/png".into(),
                            language: "spa+eng".into(),
                        },
                        Instant::now() + Duration::from_secs(30),
                    )
                    .await
            }
        });
        timeout(Duration::from_secs(2), processor.started.notified()).await.unwrap();
        scan.abort();
        assert!(scan.await.unwrap_err().is_cancelled());
        timeout(Duration::from_secs(2), processor.stopped.notified()).await.unwrap();
        client.check().await.unwrap();

        worker.abort();
        let _ = worker.await;
        assert_eq!(client.check().await.unwrap_err(), Error::Unavailable);
        let second = listen(&socket).await.unwrap();
        drop(second);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }
}
