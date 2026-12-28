use std::{process::Command, sync::{Arc, Mutex}, time::Duration};

use axum::{Router, body::Body, extract::{Path, State}, http::{Response, Version, header}, routing::get};
use hyper_util::{rt::{TokioExecutor, TokioIo}, server::conn::auto, service::TowerToHyperService};
use rustls::{ServerConfig, pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject}};
use tokio::io::AsyncReadExt;

use super::{BoxFuture, FileStore, S3Settings, S3Store, s3_client};
use konae_backup::database_log::BucketLayout;

const PHOTO: usize = 11_000_000;
const CERTIFICATE_FOLDER: &str = "KONAE_TEST_CERTIFICATE_FOLDER";
const PROXY_PORT: &str = "KONAE_TEST_PROXY_PORT";

type Versions = Arc<Mutex<Vec<(String, Version)>>>;

async fn object(State(seen): State<Versions>, Path((_, key)): Path<(String, String)>, version: Version) -> Response<Body> {
    let bytes = if key.ends_with("head") { vec![1; 100] } else { vec![7; PHOTO] };
    seen.lock().unwrap().push((key, version));
    Response::builder().header(header::ETAG, "\"one\"").header(header::CONTENT_LENGTH, bytes.len()).body(Body::from(bytes)).unwrap()
}

async fn storage_that_offers_http2(folder: &std::path::Path) -> (String, Versions) {
    let certificate = CertificateDer::from_pem_file(folder.join("cert.pem")).unwrap();
    let key = PrivateKeyDer::from_pem_file(folder.join("key.pem")).unwrap();
    let mut tls = ServerConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
        .with_safe_default_protocol_versions().unwrap()
        .with_no_client_auth().with_single_cert(vec![certificate], key).unwrap();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let tls = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let seen = Versions::default();
    let router = Router::new().route("/{bucket}/{*key}", get(object)).with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("https://localhost:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let (tls, router) = (tls.clone(), router.clone());
            tokio::spawn(async move {
                let Ok(stream) = tls.accept(tcp).await else { return };
                let _ = auto::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), TowerToHyperService::new(router)).await;
            });
        }
    });
    (endpoint, seen)
}

fn settings(endpoint: String) -> S3Settings {
    S3Settings {
        endpoint,
        region: "us-east-1".into(),
        bucket: "konae-test".into(),
        access_key: "konae".into(),
        secret_key: "konae-secret".into(),
        path_style: true,
        layout: BucketLayout::V1,
    }
}

fn in_time<'a, T>(what: &'static str, work: impl Future<Output = T> + Send + 'a) -> BoxFuture<'a, T> {
    Box::pin(async move { tokio::time::timeout(Duration::from_secs(5), work).await.unwrap_or_else(|_| panic!("{what} waited for the paused downloads")) })
}

async fn whole_photo(store: &S3Store) -> usize {
    let mut photo = store.get("app", "photo", None).await.unwrap().unwrap();
    let mut bytes = Vec::new();
    photo.reader.read_to_end(&mut bytes).await.unwrap()
}

async fn paused_downloads_scenario(folder: &std::path::Path) {
    let (endpoint, seen) = storage_that_offers_http2(folder).await;
    let settings = settings(endpoint);
    let store = S3Store::new(settings.clone());
    let mut paused = Vec::new();
    for _ in 0..8 {
        paused.push(in_time("A new download", async {
            let mut photo = store.get("app", "photo", None).await.unwrap().unwrap();
            photo.reader.read_exact(&mut [0; 1000]).await.unwrap();
            photo
        }).await);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;

    let head = in_time("A database read", async {
        s3_client(&settings).get_object().bucket("konae-test").key("app/head").send().await.unwrap().body.collect().await.unwrap()
    }).await;
    assert_eq!(head.into_bytes().len(), 100);
    assert_eq!(seen.lock().unwrap().last().unwrap(), &("app/head".to_owned(), Version::HTTP_2));
    assert_eq!(in_time("Another visitor's photo", whole_photo(&store)).await, PHOTO);
    assert!(seen.lock().unwrap().iter().all(|(key, version)| key == "app/head" || *version == Version::HTTP_11));

    for mut photo in paused {
        let mut rest = Vec::new();
        assert_eq!(in_time("A resumed download", photo.reader.read_to_end(&mut rest)).await.unwrap(), PHOTO - 1000);
    }
}

#[test]
fn paused_downloads_do_not_hold_back_other_s3_requests() {
    if let Some(folder) = std::env::var_os(CERTIFICATE_FOLDER) {
        tokio::runtime::Runtime::new().unwrap().block_on(paused_downloads_scenario(folder.as_ref()));
        return;
    }
    let folder = crate::temporary::TemporaryDirectory::create(&std::env::temp_dir(), "konae-paused-reads-").unwrap();
    let certificate = Command::new("openssl").current_dir(&folder.0)
        .args(["req", "-x509", "-nodes", "-newkey", "rsa:2048", "-days", "1", "-subj", "/CN=localhost",
            "-addext", "subjectAltName=DNS:localhost", "-addext", "basicConstraints=critical,CA:FALSE",
            "-keyout", "key.pem", "-out", "cert.pem"]).output().unwrap();
    assert!(certificate.status.success(), "{}", String::from_utf8_lossy(&certificate.stderr));
    run_alone("paused_downloads_do_not_hold_back_other_s3_requests", &[
        (CERTIFICATE_FOLDER, folder.0.as_os_str()), ("SSL_CERT_FILE", folder.0.join("cert.pem").as_os_str()),
    ]);
}

fn run_alone(test: &str, environment: &[(&str, &std::ffi::OsStr)]) {
    let run = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("file_store::paused_reads_tests::{test}"), "--nocapture"])
        .envs(environment.iter().copied()).output().unwrap();
    assert!(run.status.success(), "{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
}

async fn proxied_read_scenario(proxy: std::net::TcpListener) {
    proxy.set_nonblocking(true).unwrap();
    let proxy = tokio::net::TcpListener::from_std(proxy).unwrap();
    let store = S3Store::new(settings("https://storage.invalid".into()));
    let read = tokio::spawn(async move { store.get("app", "photo", None).await.map(drop) });
    let asked = in_time("The proxy", async {
        let (mut client, _) = proxy.accept().await.unwrap();
        let mut asked = [0; 31];
        client.read_exact(&mut asked).await.unwrap();
        asked
    }).await;
    read.abort();
    assert_eq!(asked, *b"CONNECT storage.invalid:443 HTT");
}

#[test]
fn a_file_read_goes_through_the_configured_proxy() {
    if let Some(port) = std::env::var_os(PROXY_PORT) {
        let proxy = std::net::TcpListener::bind(format!("127.0.0.1:{}", port.to_str().unwrap())).unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(proxied_read_scenario(proxy));
        return;
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port().to_string();
    run_alone("a_file_read_goes_through_the_configured_proxy", &[
        (PROXY_PORT, port.as_ref()), ("HTTPS_PROXY", format!("http://127.0.0.1:{port}").as_ref()), ("NO_PROXY", "".as_ref()), ("no_proxy", "".as_ref()),
    ]);
}
