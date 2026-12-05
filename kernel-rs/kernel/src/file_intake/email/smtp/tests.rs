use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{Value, json};

use super::*;
use crate::Deployment;

const INBOX: &str = "docs@inbox.example.invalid";
const SECOND: &str = "invoices@inbox.example.invalid";

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("konae-smtp-{}", uuid::Uuid::new_v4())))
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn start_fixture(state: &mut AppState, options: Value) -> Runtime {
    use std::fs::OpenOptions;
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;

    let mut file = OpenOptions::new();
    file.write(true).create_new(true);
    #[cfg(unix)]
    file.mode(0o600);
    let mut file = file
        .open(state.data_root.join("email-intake.json"))
        .unwrap();
    write!(file, "{}", json!({"version": 1, "smtp": options})).unwrap();
    crate::file_intake::start_email(state)
        .await
        .unwrap()
        .unwrap()
}

async fn mail_app(state: Option<&mut AppState>, root: &Path, name: &str) -> (AppState, Deployment) {
    let state = match state {
        Some(state) => state.clone(),
        None => AppState::for_test(root),
    };
    let mut payload = crate::file_intake::tests::function_release(
        name,
        "export const handle = () => new Response();",
        false,
    );
    payload["project"]["files"]["file-intake.json"] = json!(
        json!({
            "version": 1,
            "sources": [{"id": "mailbox", "email": "docs", "version": 1}],
            "consumers": [{"id": "receive", "source": "mailbox", "function": "orders"}]
        })
        .to_string()
    );
    let app = crate::functions::tests::publish(&state, &payload).await;
    (state, app)
}

fn open_db(state: &AppState, deployment: &Deployment) -> Connection {
    Connection::open(crate::layout::database(&state.data_root, &deployment.id)).unwrap()
}

async fn connect(runtime: &Runtime) -> BufReader<TcpStream> {
    let stream = TcpStream::connect(runtime.address).await.unwrap();
    let mut smtp = BufReader::new(stream);
    expect_reply(&mut smtp, "220").await;
    smtp
}

async fn expect_reply(
    stream: &mut (impl tokio::io::AsyncBufRead + Unpin),
    code: &str,
) -> Vec<String> {
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        let size = timeout(Duration::from_secs(8), stream.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        assert!(size > 0, "Connection closed before the expected {code}");
        assert!(line.starts_with(code), "Expected {code}, received {line:?}");
        let done = line.as_bytes()[3] == b' ';
        lines.push(line);
        if done {
            return lines;
        }
    }
}

async fn send<IO>(stream: &mut BufReader<IO>, command: &str, code: &str) -> Vec<String>
where
    IO: AsyncRead + AsyncWrite + Unpin,
{
    reply(stream, command).await.unwrap();
    expect_reply(stream, code).await
}

async fn send_message<IO>(
    stream: &mut BufReader<IO>,
    recipients: &[&str],
    message: &str,
    status: &str,
) where
    IO: AsyncRead + AsyncWrite + Unpin,
{
    send(stream, "MAIL FROM:<sender@example.invalid>", "250").await;
    for recipient in recipients {
        send(stream, &format!("RCPT TO:<{recipient}>"), "250").await;
    }
    send(stream, "DATA", "354").await;
    send(stream, &format!("{message}\r\n."), status).await;
}

#[tokio::test]
async fn smtp_routes_by_envelope_and_retry_recovers_a_partial_delivery() {
    let root = Directory::new();
    let (mut state, documents) = mail_app(None, &root.0, "documents").await;
    let (_, invoices) = mail_app(Some(&mut state), &root.0, "invoices").await;

    let smtp = start_fixture(
        &mut state,
        json!({
            "bind": "127.0.0.1:0", "hostname": "mx.example.invalid", "maxMessageBytes": 4096,
            "addresses": [
                {"address": INBOX, "appId": documents.id, "sourceId": "mailbox"},
                {"address": SECOND, "appId": invoices.id, "sourceId": "mailbox"}
            ]
        }),
    )
    .await;
    let mut client = connect(&smtp).await;
    let extensions = send(&mut client, "EHLO sender.example.invalid", "250").await;
    assert!(extensions.iter().any(|line| line == "250 SIZE 4096\r\n"));
    send(&mut client, &format!("RCPT TO:<{INBOX}>"), "503").await;
    send(
        &mut client,
        "MAIL FROM:<sender@example.invalid> SIZE=4097",
        "552",
    )
    .await;
    send(&mut client, "MAIL FROM:<>", "250").await;
    send(&mut client, "RCPT TO:<arbitrary@example.net>", "550").await;
    send(&mut client, "DATA", "503").await;
    send(&mut client, "RSET", "250").await;

    let db = open_db(&state, &documents);
    let invoices_db = open_db(&state, &invoices);
    crate::file_intake::accept::ensure_schema(&invoices_db).unwrap();
    invoices_db
        .execute_batch(
            "CREATE TRIGGER reject_delivery BEFORE INSERT ON __konae_intake_versions
         BEGIN SELECT RAISE(ABORT, 'fixture interruption'); END;",
        )
        .unwrap();
    let raw = include_str!("../mixed.eml").replace('\n', "\r\n");
    let message = format!("To: {SECOND}\r\n{raw}");
    send_message(&mut client, &[INBOX, SECOND], &message, "451").await;
    let first: String = db
        .query_row("SELECT id FROM __konae_intake_versions", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        crate::modules::blob_references(&root.0, &invoices.id)
            .unwrap()
            .is_empty()
    );
    invoices_db
        .execute_batch("DROP TRIGGER reject_delivery")
        .unwrap();
    send_message(&mut client, &[INBOX, SECOND, SECOND], &message, "250").await;
    send_message(&mut client, &[INBOX, SECOND], &message, "250").await;

    let document_ids = crate::modules::blob_references(&root.0, &documents.id).unwrap();
    assert_eq!(document_ids.len(), 1);
    assert_eq!(
        db.query_row("SELECT id FROM __konae_intake_versions", [], |row| row
            .get::<_, String>(
            0
        ))
        .unwrap(),
        first
    );
    assert_eq!(
        crate::modules::blob_references(&root.0, &invoices.id)
            .unwrap()
            .len(),
        1
    );
    let jobs: i64 = db
        .query_row(
            "SELECT count(*) FROM __konae_intake_function_jobs",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(jobs, 1);
    send(&mut client, "QUIT", "221").await;
}

#[tokio::test]
async fn smtp_enforces_the_actual_message_size_and_recipient_rate() {
    let root = Directory::new();
    let (mut state, app) = mail_app(None, &root.0, "limited").await;
    let smtp = start_fixture(&mut state, json!({
        "bind": "127.0.0.1:0", "hostname": "mx.example.invalid", "maxMessageBytes": 256,
        "addresses": [{"address": INBOX, "appId": app.id, "sourceId": "mailbox", "messagesPerMinute": 1}]
    })).await;

    let mut client = connect(&smtp).await;
    send(&mut client, "HELO sender.example.invalid", "250").await;
    send_message(&mut client, &[INBOX], &"x".repeat(20_000), "552").await;
    send(&mut client, "NOOP", "250").await;
    send(&mut client, "EHLO sender.example.invalid", "250").await;
    send(&mut client, "MAIL FROM:<sender@example.invalid>", "250").await;
    send(&mut client, &format!("RCPT TO:<{INBOX}>"), "250").await;
    send(&mut client, "DATA", "452").await;
    send(&mut client, "NOOP", "250").await;
    assert!(
        crate::modules::blob_references(&root.0, &app.id)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn smtp_reads_dot_stuffed_data_without_consuming_the_next_command() {
    let raw = b"Subject: Dot test\r\n\r\n..in the body\r\n.\r\nQUIT\r\n";
    for buffer in [1, 2, 7, 8192] {
        let mut stream = BufReader::with_capacity(buffer, &raw[..]);
        let result = read_data(&mut stream, 128).await.unwrap().unwrap();
        assert_eq!(result, b"Subject: Dot test\r\n\r\n.in the body\r\n");
        let mut command = Vec::new();
        assert!(read_command(&mut stream, &mut command).await.unwrap());
        assert_eq!(command, b"QUIT\r\n");
    }
    let mut empty = BufReader::new(&b".\r\n"[..]);
    assert!(read_data(&mut empty, 10).await.unwrap().unwrap().is_empty());
}

#[tokio::test]
async fn smtp_stops_discarding_an_oversized_message_at_its_byte_limit() {
    let wire = vec![b'x'; MAX_DISCARD_BYTES + 512];
    let mut stream = BufReader::with_capacity(256, wire.as_slice());
    assert_eq!(read_data(&mut stream, 128).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
}

#[tokio::test]
async fn smtp_with_starttls_resets_the_session() {
    use rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
    };
    use tokio_rustls::TlsConnector;

    let root = Directory::new();
    let (mut state, app) = mail_app(None, &root.0, "encrypted").await;
    let key = root.0.join("smtp-key.pem");
    let cert = root.0.join("smtp-cert.pem");
    let result = std::process::Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-nodes",
            "-newkey",
            "rsa:2048",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-keyout",
        ])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let smtp = start_fixture(&mut state, json!({
        "bind": "127.0.0.1:0", "hostname": "localhost", "certificate": "smtp-cert.pem", "privateKey": "smtp-key.pem",
        "addresses": [{"address": INBOX, "appId": app.id, "sourceId": "mailbox"}]
    })).await;
    let mut client = connect(&smtp).await;
    assert!(
        send(&mut client, "EHLO sender.example.invalid", "250")
            .await
            .iter()
            .any(|line| line == "250-STARTTLS\r\n")
    );
    send(&mut client, "STARTTLS", "220").await;

    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_file(&cert).unwrap())
        .unwrap();
    let tls =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    let io = TlsConnector::from(Arc::new(tls))
        .connect(
            ServerName::try_from("localhost").unwrap(),
            client.into_inner(),
        )
        .await
        .unwrap();
    let mut client = BufReader::new(io);
    send(&mut client, "MAIL FROM:<sender@example.invalid>", "503").await;
    assert!(
        !send(&mut client, "EHLO sender.example.invalid", "250")
            .await
            .iter()
            .any(|line| line == "250-STARTTLS\r\n")
    );
    send_message(
        &mut client,
        &[INBOX],
        "Subject: TLS\r\n\r\nNo attachments",
        "250",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires a real Functions runner"]
async fn smtp_and_webhook_deliver_one_normalized_event_and_stream_its_attachments() {
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    let root = Directory::new();
    let mut state = AppState::for_test(&root.0);
    state.functions = Arc::new(crate::functions::runtime::Runtime::configured(
        PathBuf::from(std::env::var_os("KONAE_TEST_FUNCTION_WORKER").unwrap()),
        konae_functions_executor::MemoryPolicy::DevelopmentPolling,
        Duration::from_secs(10),
        Duration::from_secs(1),
    ));
    let handler = r#"
        export async function handle(request, ctx) {
            const event = await request.json();
            if (event.type !== "email" || ctx.actor.userId !== null) return new Response(null, {status: 400});
            const email = event.email;
            if (email.from !== "sender@example.invalid" || email.to.length !== 1 ||
                !email.to[0].startsWith("docs.") || email.subject !== "Fixture" ||
                !email.text.includes("Email body") || email.attachments.length !== 2 ||
                email.authentication.spf !== "unverified") return new Response(null, {status: 422});
            if (await ctx.files.open(email.id) !== null || await ctx.files.open("another-version:1") !== null) {
                return new Response(null, {status: 403});
            }
            const values = [];
            for (const attachment of [...email.attachments].reverse()) {
                const file = await ctx.files.open(attachment.id);
                if (attachment.size !== file.size || attachment.contentType !== file.type) {
                    return new Response(null, {status: 422});
                }
                values.push(new TextDecoder().decode(await new Response(file.body).arrayBuffer()));
            }
            await ctx.actions.call("received.add", { versionId: email.id, content: values.join(",") });
            return new Response(null, {status: 204});
        }
    "#;
    let mut payload = crate::file_intake::tests::function_release("email-event", handler, false);
    let declarations = &mut payload["project"]["files"];
    declarations["file-intake.json"] = json!(
        json!({
            "version": 1,
            "sources": [{"id": "mailbox", "email": "docs", "version": 1}],
            "consumers": [{"id": "receive", "source": "mailbox", "function": "orders"}]
        })
        .to_string()
    );
    let mut function: Value =
        serde_json::from_str(declarations["functions.json"].as_str().unwrap()).unwrap();
    function["functions"]["orders"]["operations"] = json!(["files.open"]);
    declarations["functions.json"] = json!(function.to_string());
    payload["serverArtifact"]["manifest"]["functions"]["orders"]["operations"] =
        json!(["files.open"]);
    payload["initialModules"]["files"]["on"] = json!(true);
    payload["initialModules"]["auth"]["on"] = json!(true);
    let app = crate::functions::tests::publish(&state, &payload).await;
    let address = format!("docs.{}@inbox.example.invalid", app.id);
    let token = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    let config_file = root.0.join("email-intake.json");
    std::fs::write(&config_file, json!({
        "version": 1,
        "smtp": {"bind": "127.0.0.1:0", "hostname": "localhost", "domains": ["inbox.example.invalid"]},
        "webhooks": [{"id": "docs", "appId": app.id, "sourceId": "mailbox", "address": address, "token": token}]
    }).to_string()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(config_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let smtp = crate::file_intake::start_email(&mut state)
        .await
        .unwrap()
        .unwrap();
    let mut client = connect(&smtp).await;
    send(&mut client, "EHLO sender.example.invalid", "250").await;
    let message = concat!(
        "To: unrelated@example.invalid\r\nSubject: Fixture\r\nMessage-ID: <event@example.invalid>\r\n",
        "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=test\r\n\r\n",
        "--test\r\nContent-Type: text/plain\r\n\r\nEmail body\r\n",
        "--test\r\nContent-Type: text/plain\r\nContent-Disposition: attachment; filename=one.txt\r\n\r\nFirst\r\n",
        "--test\r\nContent-Type: text/plain\r\nContent-Disposition: attachment; filename=two.txt\r\n\r\nSecond\r\n",
        "--test--"
    );
    send_message(&mut client, &[&address], message, "250").await;
    let request = |recipient: &str| {
        Request::post("/_konae/email/inbound/docs")
            .header("host", "localhost")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "message/rfc822")
            .header("x-konae-mail-from", "sender@example.invalid")
            .header("x-konae-mail-to", recipient)
            .body(Body::from(format!("{message}\r\n")))
            .unwrap()
    };
    let router = crate::server::stack(state.clone(), Router::new());
    let wrong = router
        .clone()
        .oneshot(request("unrelated@example.invalid"))
        .await
        .unwrap();
    assert_eq!(wrong.status(), axum::http::StatusCode::FORBIDDEN);
    let response = router.oneshot(request(&address)).await.unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(result["event"]["created"], false);

    assert_eq!(
        crate::modules::blob_references(&root.0, &app.id)
            .unwrap()
            .len(),
        1
    );
    assert!(
        crate::file_intake::worker::run_one(&state, &app.id)
            .await
            .unwrap()
    );
    assert!(
        !crate::file_intake::worker::run_one(&state, &app.id)
            .await
            .unwrap()
    );
    let db = open_db(&state, &app);
    let job: (String, Option<u16>, Option<String>) = db
        .query_row(
            "SELECT outcome,status,reason FROM __konae_intake_function_jobs",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(job, ("done".into(), Some(204), None));
    let saved: (String, String) = db
        .query_row("SELECT version_id,content FROM received", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(
        saved,
        (
            result["event"]["versionId"].as_str().unwrap().into(),
            "Second,First".into()
        )
    );
    db.execute(
        "UPDATE __konae_intake_jobs SET state='pending',next_attempt_at=0",
        [],
    )
    .unwrap();
    assert!(
        crate::file_intake::worker::run_one(&state, &app.id)
            .await
            .unwrap()
    );
    let replay: (String, u16) = db
        .query_row(
            "SELECT outcome,status FROM __konae_intake_function_jobs",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(replay, ("done".into(), 409));
    assert_eq!(
        db.query_row("SELECT count(*) FROM received", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    crate::usage::flush();
}

#[tokio::test]
async fn smtp_admits_only_events_that_fit_the_portable_file_limit() {
    let root = Directory::new();
    let (mut state, app) = mail_app(None, &root.0, "portable").await;
    state.files.limits.max_file_bytes = 1024;
    let smtp = start_fixture(
        &mut state,
        json!({
            "bind": "127.0.0.1:0", "hostname": "mx.example.invalid",
            "addresses": [{"address": INBOX, "appId": app.id, "sourceId": "mailbox"}]
        }),
    )
    .await;
    let mut client = connect(&smtp).await;
    send(&mut client, "EHLO sender.example.invalid", "250").await;
    let message = |size| {
        let part = format!(
            "--test\r\nContent-Type: text/plain\r\nContent-Disposition: attachment; filename=part.txt\r\n\r\n{}\r\n",
            "x".repeat(size),
        );
        format!("Content-Type: multipart/mixed; boundary=test\r\n\r\n{part}{part}--test--")
    };

    send_message(&mut client, &[INBOX], &message(550), "552").await;
    assert!(
        crate::modules::blob_references(&root.0, &app.id)
            .unwrap()
            .is_empty()
    );
    send_message(&mut client, &[INBOX], &message(40), "250").await;
    let references = crate::modules::blob_references(&root.0, &app.id).unwrap();
    assert_eq!(references.len(), 1);
    let source = crate::layout::files(&root.0, &app.id);
    let archive = root.0.join("email-files.tar");
    crate::app_folders::package::folder_files_tar_with_references(&source, &archive, &references)
        .unwrap();
    assert_eq!(
        crate::app_folders::package::unpack_files_with_references(
            &archive,
            None,
            None,
            &state.files.limits,
            &references,
        )
        .unwrap(),
        1
    );
}

#[tokio::test]
async fn the_worker_refuses_a_same_size_change_to_an_accepted_email() {
    let root = Directory::new();
    let (mut state, app) = mail_app(None, &root.0, "tampered").await;
    let smtp = start_fixture(
        &mut state,
        json!({
            "bind": "127.0.0.1:0", "hostname": "mx.example.invalid",
            "addresses": [{"address": INBOX, "appId": app.id, "sourceId": "mailbox"}]
        }),
    )
    .await;
    let mut client = connect(&smtp).await;
    send(&mut client, "EHLO sender.example.invalid", "250").await;
    send_message(
        &mut client,
        &[INBOX],
        "Subject: Original subject\r\n\r\nText",
        "250",
    )
    .await;

    let references = crate::modules::blob_references(&root.0, &app.id).unwrap();
    let blob = crate::layout::files(&root.0, &app.id).join(format!("{}.blob", references[0].id));
    let mut bytes = std::fs::read(&blob).unwrap();
    let offset = memchr::memmem::find(&bytes, b"Original subject").unwrap();
    bytes[offset] = b'A';
    std::fs::write(&blob, bytes).unwrap();

    assert!(
        crate::file_intake::worker::run_one(&state, &app.id)
            .await
            .unwrap()
    );
    let error = open_db(&state, &app)
        .query_row(
            "SELECT reason FROM __konae_intake_function_jobs WHERE outcome='failed'",
            [],
            |row| row.get::<_, String>(0),
        )
        .unwrap();
    assert_eq!(error, "The email event differs from the accepted bytes.");
}

#[tokio::test]
async fn smtp_does_not_charge_ready_recipients_when_another_is_at_capacity() {
    let root = Directory::new();
    let (mut state, documents) = mail_app(None, &root.0, "docs-budget").await;
    let (_, invoices) = mail_app(Some(&mut state), &root.0, "invoices-budget").await;
    let smtp = start_fixture(&mut state, json!({
        "bind": "127.0.0.1:0", "hostname": "mx.example.invalid",
        "addresses": [
            {"address": INBOX, "appId": documents.id, "sourceId": "mailbox", "messagesPerMinute": 1},
            {"address": SECOND, "appId": invoices.id, "sourceId": "mailbox", "messagesPerMinute": 1}
        ]
    })).await;
    let mut client = connect(&smtp).await;
    send(&mut client, "EHLO sender.example.invalid", "250").await;
    let mail = "Subject: Rate limit\r\n\r\nText";
    send_message(&mut client, &[SECOND], mail, "250").await;
    send(&mut client, "MAIL FROM:<sender@example.invalid>", "250").await;
    send(&mut client, &format!("RCPT TO:<{INBOX}>"), "250").await;
    send(&mut client, &format!("RCPT TO:<{SECOND}>"), "250").await;
    send(&mut client, "DATA", "452").await;
    send_message(&mut client, &[INBOX], mail, "250").await;
}

#[tokio::test]
async fn smtp_replays_a_delivery_after_renaming_its_source() {
    let root = Directory::new();
    let (mut state, original) = mail_app(None, &root.0, "rename-source").await;
    let smtp = start_fixture(&mut state, json!({
        "bind": "127.0.0.1:0", "hostname": "mx.example.invalid", "domains": ["inbox.example.invalid"]
    })).await;
    let address = format!("docs.{}@inbox.example.invalid", original.id);
    let mut client = connect(&smtp).await;
    send(&mut client, "EHLO sender.example.invalid", "250").await;
    let mail = "Subject: Original delivery\r\n\r\nText";
    send_message(&mut client, &[&address], mail, "250").await;
    let first = crate::modules::blob_references(&root.0, &original.id).unwrap();

    let mut payload = crate::file_intake::tests::function_release(
        "rename-source",
        "export const handle = () => new Response();",
        false,
    );
    payload.as_object_mut().unwrap().remove("initialModules");
    payload["project"]["files"]["file-intake.json"] = json!(
        json!({
            "version":1,
            "sources":[{"id":"renamed","version":1,"email":"docs"}],
            "consumers":[{"id":"receive","source":"renamed","function":"orders"}]
        })
        .to_string()
    );
    let updated = crate::functions::tests::publish(&state, &payload).await;
    assert_eq!(original.id, updated.id);
    assert_ne!(original.artifact_version, updated.artifact_version);

    send_message(&mut client, &[&address], mail, "250").await;
    assert_eq!(
        crate::modules::blob_references(&root.0, &updated.id).unwrap(),
        first
    );
}

#[tokio::test]
async fn smtp_budgets_multiple_domains_of_the_same_email_source_independently() {
    let root = Directory::new();
    let (mut state, app) = mail_app(None, &root.0, "domain-budget").await;
    let domains = (0..7)
        .map(|id| format!("mail{id}.example.invalid"))
        .collect::<Vec<_>>();
    let smtp = start_fixture(
        &mut state,
        json!({
            "bind": "127.0.0.1:0", "hostname": "mx.example.invalid", "domains": domains
        }),
    )
    .await;
    let addresses = domains
        .iter()
        .map(|domain| format!("docs.{}@{domain}", app.id))
        .collect::<Vec<_>>();
    let recipients = addresses.iter().map(String::as_str).collect::<Vec<_>>();
    let mut client = connect(&smtp).await;
    send(&mut client, "EHLO sender.example.invalid", "250").await;
    send_message(
        &mut client,
        &recipients,
        "Subject: Same source\r\n\r\nText",
        "250",
    )
    .await;
    assert_eq!(
        crate::modules::blob_references(&root.0, &app.id)
            .unwrap()
            .len(),
        recipients.len()
    );
}
