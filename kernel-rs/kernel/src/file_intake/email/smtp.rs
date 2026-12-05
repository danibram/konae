use std::{
    borrow::Cow,
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use smtp_proto::{MAIL_BODY_7BIT, MAIL_BODY_8BITMIME, Request, request::receiver::{DataReceiver, DummyDataReceiver}};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};
use tokio_rustls::TlsAcceptor;

use super::{
    config,
    event::{Envelope, EventTooLarge},
    message::StagedMessage,
};
use crate::{AppState, limits::RateLimiter};

const MINUTE: Duration = Duration::from_secs(60);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(180);
const DATA_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_COMMAND_BYTES: usize = 512;
const MAX_DISCARD_BYTES: usize = 64 * 1024;
const MAX_SESSION_COMMANDS: usize = 256;
const MAX_RECIPIENTS: usize = 100;

const OK: &str = "250 2.0.0 OK";
const SYNTAX: &str = "500 5.5.2 Invalid command";
const SEQUENCE: &str = "503 5.5.1 Bad sequence of commands";
const UNSUPPORTED_PARAMETER: &str = "555 5.5.4 Parameter not supported";
const BUSY: &str = "452 4.3.2 Email intake is at capacity. Retry later";
const UNAVAILABLE: &str = "451 4.3.0 Email intake unavailable. Retry later";
const OVERSIZE: &str = "552 5.3.4 Email exceeds maxMessageBytes";

pub(crate) struct Runtime {
    listener: JoinHandle<()>,
    #[cfg(test)]
    address: std::net::SocketAddr,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

struct Recipient {
    app_id: String,
    source_id: String,
    rate: RateLimiter,
}

struct Listener {
    state: AppState,
    hostname: String,
    max_message_bytes: usize,
    recipients: HashMap<String, Recipient>,
    domains: Vec<String>,
    automatic_rate: RateLimiter,
    tls: Option<TlsAcceptor>,
    connections: Arc<Semaphore>,
    ip_rate: RateLimiter,
    upload_slots: Semaphore,
    message_slots: Semaphore,
    delivery_rate: RateLimiter,
    admission: Mutex<()>,
}

pub(super) async fn start(state: &AppState, config: config::Smtp) -> Result<Runtime> {
    ensure!(
        !state.execution_mode.is_test() || config.bind.ip().is_loopback(),
        "SMTP in test mode must bind to a loopback address."
    );
    let tls = config
        .certificate
        .as_ref()
        .zip(config.private_key.as_ref())
        .map(|(cert, key)| crate::server::tls::load(&state.data_root, cert, key, "SMTP"))
        .transpose()?
        .map(TlsAcceptor::from);
    let listener = TcpListener::bind(config.bind)
        .await
        .with_context(|| format!("Could not bind SMTP at {}.", config.bind))?;
    let address = listener.local_addr()?;
    let server = Arc::new(Listener {
        state: state.clone(),
        hostname: config.hostname,
        max_message_bytes: config.max_message_bytes,
        recipients: config
            .addresses
            .into_iter()
            .map(|binding| {
                (
                    binding.address,
                    Recipient {
                        app_id: binding.app_id,
                        source_id: binding.source_id,
                        rate: RateLimiter::new(binding.messages_per_minute, MINUTE, 1),
                    },
                )
            })
            .collect(),
        domains: config.domains,
        automatic_rate: RateLimiter::new(6, MINUTE, 4096),
        tls,
        connections: Arc::new(Semaphore::new(32)),
        ip_rate: RateLimiter::new(20, MINUTE, 4096),
        upload_slots: Semaphore::new(4),
        message_slots: Semaphore::new(2),
        delivery_rate: RateLimiter::new(MAX_RECIPIENTS as u32, Duration::from_secs(200), 1),
        admission: Mutex::new(()),
    });
    eprintln!("SMTP intake listening on {address}.");
    Ok(Runtime {
        listener: tokio::spawn(server.run(listener)),
        #[cfg(test)]
        address,
    })
}

impl Listener {
    async fn run(self: Arc<Self>, listener: TcpListener) {
        let mut connections = JoinSet::new();
        loop {
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                Some(_) = connections.join_next(), if !connections.is_empty() => continue,
            };
            let Ok((mut stream, peer)) = accepted else {
                sleep(Duration::from_millis(100)).await;
                continue;
            };
            let permit = self.connections.clone().try_acquire_owned();
            if let Ok(permit) = permit
                && self
                    .ip_rate
                    .check(&peer.ip().to_canonical().to_string())
                    .is_ok()
            {
                let server = self.clone();
                connections.spawn(async move {
                    let _permit = permit;
                    let _ = timeout(CONNECTION_TIMEOUT, server.connection(stream)).await;
                });
            } else {
                let _ = timeout(
                    Duration::from_millis(100),
                    reply(&mut stream, "421 4.3.2 Too many connections. Retry later"),
                )
                .await;
            }
        }
    }

    async fn connection(&self, stream: TcpStream) -> io::Result<()> {
        let mut stream = BufReader::new(stream);
        reply(&mut stream, &format!("220 {} ESMTP Konae", self.hostname)).await?;
        if self.session(&mut stream, self.tls.is_some()).await?
            && let Some(tls) = &self.tls
        {
            let stream = timeout(COMMAND_TIMEOUT, tls.accept(stream.into_inner())).await??;
            self.session(&mut BufReader::new(stream), false).await?;
        }
        Ok(())
    }

    async fn session<IO>(&self, stream: &mut BufReader<IO>, can_start_tls: bool) -> io::Result<bool>
    where
        IO: AsyncRead + AsyncWrite + Unpin,
    {
        let mut greeted = false;
        let mut transaction = None::<Transaction<'_>>;
        let mut line = Vec::new();
        for _ in 0..MAX_SESSION_COMMANDS {
            if !timeout(COMMAND_TIMEOUT, read_command(stream, &mut line)).await?? {
                return Ok(false);
            }
            let response = match Request::parse(&mut line.iter()).map_err(command_error) {
                Ok(Request::Ehlo { .. }) => {
                    greeted = true;
                    transaction = None;
                    let tls = if can_start_tls {
                        "\r\n250-STARTTLS"
                    } else {
                        ""
                    };
                    let response = format!(
                        "250-{}\r\n250-8BITMIME{tls}\r\n250 SIZE {}",
                        self.hostname, self.max_message_bytes,
                    );
                    reply(stream, &response).await?;
                    continue;
                }
                Ok(Request::Helo { .. }) => {
                    greeted = true;
                    transaction = None;
                    reply(stream, &format!("250 {}", self.hostname)).await?;
                    continue;
                }
                Ok(Request::Mail { from }) if greeted && transaction.is_none() => {
                    if from.size > self.max_message_bytes {
                        OVERSIZE
                    } else if from.flags & !(MAIL_BODY_7BIT | MAIL_BODY_8BITMIME) != 0
                        || from.auth.is_some()
                    {
                        UNSUPPORTED_PARAMETER
                    } else {
                        transaction = Some(Transaction {
                            from: from.address.into_owned(),
                            recipients: Vec::new(),
                        });
                        OK
                    }
                }
                Ok(Request::Rcpt { to }) if transaction.is_some() => {
                    self.recipient(&mut transaction.as_mut().unwrap().recipients, to)
                        .await
                }
                Ok(Request::Data)
                    if transaction
                        .as_ref()
                        .is_some_and(|tx| !tx.recipients.is_empty()) =>
                {
                    let (response, close) = self.data(stream, transaction.take().unwrap()).await?;
                    reply(stream, response).await?;
                    if close {
                        return Ok(false);
                    }
                    continue;
                }
                Ok(Request::Mail { .. } | Request::Rcpt { .. } | Request::Data) => SEQUENCE,
                Ok(Request::Rset) => {
                    transaction = None;
                    OK
                }
                Ok(Request::Noop { .. }) => OK,
                Ok(Request::Quit) => {
                    reply(stream, "221 2.0.0 Closing connection").await?;
                    return Ok(false);
                }
                Ok(Request::StartTls) if can_start_tls && transaction.is_none() => {
                    if !stream.buffer().is_empty() {
                        reply(stream, "554 5.5.1 Send STARTTLS without pipelining").await?;
                        return Ok(false);
                    }
                    reply(stream, "220 2.0.0 Ready to start TLS").await?;
                    return Ok(true);
                }
                Ok(Request::StartTls) if can_start_tls => SEQUENCE,
                Ok(Request::Vrfy { .. }) => "252 2.5.2 Cannot verify recipient",
                Ok(_) => "502 5.5.1 Command not implemented",
                Err(response) => response,
            };
            reply(stream, response).await?;
        }
        reply(
            stream,
            "421 4.3.2 Command limit reached. Reconnect to continue",
        )
        .await?;
        Ok(false)
    }

    async fn recipient<'a>(
        &'a self,
        deliveries: &mut Vec<Delivery<'a>>,
        to: smtp_proto::RcptTo<Cow<'_, str>>,
    ) -> &'static str {
        if to.flags != 0 || to.orcpt.is_some() || to.rrvs != 0 {
            return UNSUPPORTED_PARAMETER;
        }
        let address = to.address.to_ascii_lowercase();
        if deliveries.iter().any(|entry| entry.address == address) {
            return OK;
        }
        if deliveries.len() == MAX_RECIPIENTS {
            return "452 4.5.3 Too many recipients";
        }
        let bound = self.recipients.get(&address);
        let apps = self.state.deployments.read().await;
        let (deployment, source) = if let Some(recipient) = bound {
            let Some(deployment) = apps.values().find(|app| app.id == recipient.app_id) else {
                return UNAVAILABLE;
            };
            let Ok((definition, _)) =
                crate::file_intake::accept::declared_source(deployment, &recipient.source_id)
            else {
                return UNAVAILABLE;
            };
            if definition.email.is_none() {
                return UNAVAILABLE;
            }
            (deployment, definition.id)
        } else {
            let Some((local, domain)) = address.split_once('@') else {
                return "550 5.1.1 Recipient unavailable";
            };
            let Some((alias, app_id)) = local.rsplit_once('.') else {
                return "550 5.1.1 Recipient unavailable";
            };
            if !self.domains.iter().any(|known| known == domain) || !config::valid_address(&address)
            {
                return "550 5.1.1 Recipient unavailable";
            }
            let Some(app) = apps.values().find(|app| app.id == app_id) else {
                return "550 5.1.1 Recipient unavailable";
            };
            let source =
                crate::file_intake::accept::declaration(app)
                    .ok()
                    .and_then(|declaration| {
                        declaration
                            .sources
                            .into_iter()
                            .find(|source| source.email.as_deref() == Some(alias))
                    });
            let Some(source) =
                source.filter(|_| crate::modules::is_on(&app.modules, "file-intake"))
            else {
                return "550 5.1.1 Recipient unavailable";
            };
            (app, source.id)
        };
        if self
            .state
            .app_recovery
            .ensure_available(&deployment.id)
            .is_err()
            || crate::maintenance::pause(&self.state.data_root, &deployment.id).is_some()
        {
            return UNAVAILABLE;
        }
        let app_id = deployment.id.clone();
        let release_id = deployment.artifact_version.clone();
        drop(apps);
        deliveries.push(Delivery {
            address,
            bound,
            app_id,
            release_id,
            source,
        });
        OK
    }

    async fn data<IO>(
        &self,
        stream: &mut BufReader<IO>,
        transaction: Transaction<'_>,
    ) -> io::Result<(&'static str, bool)>
    where
        IO: AsyncRead + AsyncWrite + Unpin,
    {
        let Ok(_upload) = self.upload_slots.try_acquire() else {
            return Ok((BUSY, false));
        };
        if self.reserve_deliveries(&transaction.recipients).is_err() {
            return Ok((BUSY, false));
        }
        reply(stream, "354 End data with <CRLF>.<CRLF>").await?;
        let raw = match timeout(DATA_TIMEOUT, read_data(stream, self.max_message_bytes)).await {
            Ok(Ok(Some(raw))) if !raw.is_empty() => raw,
            Ok(Ok(Some(_))) => return Ok(("554 5.6.0 Empty email message", false)),
            Ok(Ok(None)) => return Ok((OVERSIZE, false)),
            Ok(Err(failure)) => return Err(failure),
            Err(_) => return Ok(("421 4.4.2 Email upload timed out", true)),
        };

        let Ok(_processing) = self.message_slots.try_acquire() else {
            return Ok((BUSY, false));
        };
        match self.deliver(&raw, transaction).await {
            Ok(true) => Ok(("250 2.0.0 Email accepted", false)),
            Ok(false) => Ok((
                "554 5.6.0 Invalid MIME or attachment limits exceeded",
                false,
            )),
            Err(failure) if failure.is::<EventTooLarge>() => Ok((OVERSIZE, false)),
            Err(failure) => {
                eprintln!("SMTP intake could not confirm delivery: {failure:#}");
                Ok((UNAVAILABLE, false))
            }
        }
    }

    fn reserve_deliveries(&self, deliveries: &[Delivery<'_>]) -> Result<(), Duration> {
        let _admission = self
            .admission
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let recipients = deliveries.len() as u32;
        let now = Instant::now();
        for delivery in deliveries {
            delivery
                .rate_limit(&self.automatic_rate)
                .peek_units(&delivery.address, 1, now)?;
        }
        self.delivery_rate.check_units("", recipients, now)?;
        for delivery in deliveries {
            delivery
                .rate_limit(&self.automatic_rate)
                .check_units(&delivery.address, 1, now)?;
        }
        Ok(())
    }

    async fn deliver(&self, raw: &[u8], transaction: Transaction<'_>) -> Result<bool> {
        let Some(message) =
            StagedMessage::parse(&self.state, raw, self.max_message_bytes, true).await?
        else {
            return Ok(false);
        };
        let messages = transaction
            .recipients
            .into_iter()
            .map(|delivery| {
                let envelope = Envelope {
                    from: &transaction.from,
                    to: &delivery.address,
                };
                let prepared = message.prepare_email(&envelope, &self.state.files.limits)?;
                Ok::<_, anyhow::Error>((delivery, prepared))
            })
            .collect::<Result<Vec<_>>>()?;
        for (delivery, message) in messages {
            let deployment = self
                .state
                .deployments
                .read()
                .await
                .values()
                .find(|app| {
                    app.id == delivery.app_id && app.artifact_version == delivery.release_id
                })
                .cloned()
                .context("The email recipient's publication changed.")?;
            message
                .accept(&self.state, &deployment, &delivery.source, None)
                .await?;
        }
        Ok(true)
    }
}

struct Transaction<'a> {
    from: String,
    recipients: Vec<Delivery<'a>>,
}

struct Delivery<'a> {
    address: String,
    bound: Option<&'a Recipient>,
    app_id: String,
    release_id: String,
    source: String,
}

impl Delivery<'_> {
    fn rate_limit<'a>(&'a self, automatic: &'a RateLimiter) -> &'a RateLimiter {
        self.bound.map_or(automatic, |recipient| &recipient.rate)
    }
}

fn command_error(error: smtp_proto::Error) -> &'static str {
    match error {
        smtp_proto::Error::UnknownCommand => "500 5.5.1 Unknown command",
        smtp_proto::Error::InvalidParameter { .. }
        | smtp_proto::Error::UnsupportedParameter { .. } => UNSUPPORTED_PARAMETER,
        _ => SYNTAX,
    }
}

async fn reply(stream: &mut (impl AsyncWrite + Unpin), response: &str) -> io::Result<()> {
    stream.write_all(response.as_bytes()).await?;
    stream.write_all(b"\r\n").await?;
    stream.flush().await
}

async fn read_command(
    stream: &mut (impl tokio::io::AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
) -> io::Result<bool> {
    line.clear();
    loop {
        let chunk = stream.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(false);
        }
        let newline = memchr::memchr(b'\n', chunk);
        let consumed = newline.map_or(chunk.len(), |index| index + 1);
        if consumed > MAX_COMMAND_BYTES - line.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SMTP command exceeds 512 bytes",
            ));
        }
        line.extend_from_slice(&chunk[..consumed]);
        stream.consume(consumed);
        if newline.is_some() {
            return Ok(true);
        }
    }
}

async fn read_data(
    stream: &mut (impl tokio::io::AsyncBufRead + Unpin),
    maximum: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut receiver = DataReceiver::new();
    let mut raw = Vec::new();
    receiver.ingest(&mut b"\r\n".iter(), &mut raw);
    raw.clear();
    let mut discard: Option<DummyDataReceiver> = None;
    let mut discarded = 0;
    loop {
        let chunk = stream.fill_buf().await?;
        if chunk.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut bytes = chunk.iter();
        let done = match &mut discard {
            Some(sink) => sink.ingest(&mut bytes),
            None => receiver.ingest(&mut bytes, &mut raw),
        };
        let consumed = chunk.len() - bytes.len();
        stream.consume(consumed);
        if discard.is_some() {
            discarded += consumed;
        } else if raw.len() > maximum + 1 {
            discarded = raw.len() - maximum;
            discard = Some(DummyDataReceiver::new_data(&receiver));
            raw = Vec::new();
        }
        if discarded > MAX_DISCARD_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "SMTP discard limit exceeded."));
        }
        if done {
            return Ok((discard.is_none() && raw.len() <= maximum).then_some(raw));
        }
    }
}

#[cfg(test)]
mod tests;
