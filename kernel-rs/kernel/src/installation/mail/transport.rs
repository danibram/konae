use crate::boxed_async::boxed_async;
use std::{future::Future, net::IpAddr, path::Path, pin::Pin, sync::Arc, time::Duration};

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

use crate::accounts::{AccountMail, AccountMessage, DevelopmentMailbox};

use super::NOTIFY;

const DEFAULT_RESEND_API: &str = "https://api.resend.com";

pub(super) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug)]
pub struct OutgoingEmail {
    pub id: String,
    pub from: String,
    pub to: String,
    pub scope: String,
    pub subject: String,
    pub text: String,
    pub html: String,
    pub account: Option<AccountMessage>,
    pub action: Option<String>,
}

#[derive(Serialize)]
struct NoticeLine<'a> {
    to: &'a str,
    purpose: &'static str,
    scope: &'a str,
    action: &'a str,
    subject: &'a str,
    text: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Accepted { provider_id: Option<String>, delivered: bool },
    Retry(String),
    Uncertain(String),
    Rejected(String),
    SenderRefused(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreflightResult {
    Ready,
    Refused(String),
}

pub trait Transport: Send + Sync {
    fn name(&self) -> &'static str;
    fn send<'a>(&'a self, email: &'a OutgoingEmail) -> BoxFuture<'a, SendOutcome>;
    fn preflight<'a>(&'a self, sender: &'a str) -> BoxFuture<'a, PreflightResult>;
    fn webhook_secret(&self) -> Option<&[u8]> {
        None
    }
}

pub const MAILBOX_FILE: &str = "mailbox.jsonl";
pub const TEST_MAILBOX_FILE: &str = "mail-testbox.jsonl";

pub const LOCAL_MAILBOX: &str = "With KONAE_MAIL_TRANSPORT=development no email leaves this server. The Kernel writes every message, account links included, to mailbox.jsonl in its data directory. Set KONAE_MAIL_TRANSPORT to resend or smtp to send email.";

pub(super) struct DevelopmentTransport(pub(super) DevelopmentMailbox);

impl Transport for DevelopmentTransport {
    fn name(&self) -> &'static str {
        "development"
    }

    boxed_async! {
        async fn send<'a>(&'a self, email: &'a OutgoingEmail) -> SendOutcome {
            let written = match &email.account {
                Some(account) => self.0.deliver(account),
                None => self.0.append(&NoticeLine {
                    to: &email.to,
                    purpose: NOTIFY,
                    scope: &email.scope,
                    action: email.action.as_deref().unwrap_or_default(),
                    subject: &email.subject,
                    text: &email.text,
                }),
            };
            match written {
                Ok(()) => SendOutcome::Accepted { provider_id: None, delivered: true },
                Err(error_value) => SendOutcome::Retry(format!("mailbox write failed: {error_value}")),
            }
        }

        async fn preflight<'a>(&'a self, _sender: &'a str) -> PreflightResult { PreflightResult::Ready }
    }
}

pub struct ResendTransport {
    client: reqwest::Client,
    api_url: String,
    api_key: String,
    domains_key: Option<String>,
    webhook_secret: Option<Vec<u8>>,
}

impl ResendTransport {
    pub fn new(
        api_url: &str,
        api_key: &str,
        domains_key: Option<String>,
        webhook_secret: Option<Vec<u8>>,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            client,
            api_url: api_url.trim_end_matches('/').to_owned(),
            api_key: api_key.to_owned(),
            domains_key,
            webhook_secret,
        })
    }
}

fn resend_error(body: &str) -> (String, String) {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let text = |key: &str| value[key].as_str().unwrap_or("").chars().take(200).collect::<String>();
    (text("name"), text("message"))
}

impl Transport for ResendTransport {
    fn name(&self) -> &'static str {
        "resend"
    }

    fn webhook_secret(&self) -> Option<&[u8]> {
        self.webhook_secret.as_deref()
    }

    boxed_async! {
            async fn send<'a>(&'a self, email: &'a OutgoingEmail) -> SendOutcome {
                let body = json!({
                    "from": email.from,
                    "to": [email.to],
                    "subject": email.subject,
                    "text": email.text,
                    "html": email.html,
                });
                let response = match self
                    .client
                    .post(format!("{}/emails", self.api_url))
                    .bearer_auth(&self.api_key)
                    .header("Idempotency-Key", &email.id)
                    .json(&body)
                    .send()
                    .await
                {
                    Ok(response) => response,
                    Err(error_value) => return SendOutcome::Retry(format!("Resend unreachable: {}", error_value.without_url())),
                };
                let status = response.status().as_u16();
                let text = response.text().await.unwrap_or_default();
                if (200..300).contains(&status) {
                    let id = serde_json::from_str::<Value>(&text).ok().and_then(|value| value["id"].as_str().map(str::to_owned));
                    return match id {
                        Some(id) => SendOutcome::Accepted { provider_id: Some(id), delivered: false },
                        None => SendOutcome::Retry("Resend answered without an email ID".into()),
                    };
                }
                let (name, message) = resend_error(&text);
                match (status, name.as_str()) {
                    (401, _) => SendOutcome::SenderRefused(format!("Resend refused the API key ({name})")),
                    (403, _) => SendOutcome::SenderRefused(format!("Resend refused the sender: {message}")),
                    (409, "concurrent_idempotent_requests") | (429, _) => SendOutcome::Retry(format!("Resend {status} {name}")),
                    (status, _) if status >= 500 => SendOutcome::Retry(format!("Resend {status} {name}")),
                    _ => SendOutcome::Rejected(format!("Resend {status} {name}")),
                }
            }

            async fn preflight<'a>(&'a self, sender: &'a str) -> PreflightResult {
                let Some(domain) = sender_domain(sender) else {
                    return PreflightResult::Refused("KONAE_MAIL_FROM has no domain.".into());
                };
                let key = self.domains_key.as_deref().unwrap_or(&self.api_key);
                let response = match self.client.get(format!("{}/domains", self.api_url)).bearer_auth(key).send().await {
                    Ok(response) => response,
                    Err(error_value) => {
                        return PreflightResult::Refused(format!(
                            "Resend could not be reached to check the sender domain: {}",
                            error_value.without_url()));
                    }
                };
                let status = response.status().as_u16();
                let text = response.text().await.unwrap_or_default();
                if status == 401 || status == 403 {
                    return PreflightResult::Refused(
                        "The Resend key cannot read domains, so the sender domain cannot be checked. Set KONAE_RESEND_DOMAINS_KEY to a full-access key.".into(),
                    );
                }
                if !(200..300).contains(&status) {
                    return PreflightResult::Refused(format!("Resend answered {status} when listing domains."));
                }
                let listed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                let found = listed["data"]
                    .as_array()
    .into_iter().flatten().find(|item| item["name"].as_str().is_some_and(|name| name.eq_ignore_ascii_case(&domain)));
                match found.and_then(|item| item["status"].as_str()) {
                    Some("verified") => PreflightResult::Ready,
                    Some(status) => PreflightResult::Refused(format!(
                        "The sender domain {domain} is {status} in Resend. Verify it there, then check again."
                    )),
                    None => PreflightResult::Refused(format!("The sender domain {domain} is not a domain of this Resend account.")),
                }
            }
        }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmtpTls {
    StartTls,
    Implicit,
    None,
}

pub struct SmtpTransport {
    mailer: lettre::AsyncSmtpTransport<lettre::Tokio1Executor>,
}

impl SmtpTransport {
    pub fn new(host: &str, port: u16, tls: SmtpTls, credentials: Option<(String, String)>) -> Result<Self> {
        use lettre::{AsyncSmtpTransport, Tokio1Executor, transport::smtp::authentication::Credentials};
        let mut builder = match tls {
            SmtpTls::StartTls => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host)?,
            SmtpTls::Implicit => AsyncSmtpTransport::<Tokio1Executor>::relay(host)?,
            SmtpTls::None => {
                anyhow::ensure!(
                    host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()),
                    "KONAE_SMTP_TLS=none is only accepted for a loopback host."
                );
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
            }
        };
        builder = builder.port(port).timeout(Some(Duration::from_secs(30)));
        if let Some((user, password)) = credentials {
            builder = builder.credentials(Credentials::new(user, password));
        }
        Ok(Self { mailer: builder.build() })
    }
}

impl Transport for SmtpTransport {
    fn name(&self) -> &'static str {
        "smtp"
    }

    fn send<'a>(&'a self, email: &'a OutgoingEmail) -> BoxFuture<'a, SendOutcome> {
        use lettre::{AsyncTransport, Message, message::MultiPart};
        Box::pin(async move {
            let domain = sender_domain(&email.from).unwrap_or_else(|| "konae.invalid".into());
            let (Ok(from), Ok(to)) = (email.from.parse(), email.to.parse()) else {
                return SendOutcome::Rejected("an address is not valid for SMTP".into());
            };
            let message = match Message::builder()
                .from(from)
                .to(to)
                .subject(&email.subject)
                .message_id(Some(format!("<{}@{domain}>", email.id)))
                .multipart(MultiPart::alternative_plain_html(email.text.clone(), email.html.clone()))
            {
                Ok(message) => message,
                Err(error_value) => return SendOutcome::Rejected(format!("message could not be built: {error_value}")),
            };
            match self.mailer.send(message).await {
                Ok(_) => SendOutcome::Accepted { provider_id: None, delivered: false },
                Err(error_value) => {
                    let code = error_value.status().map(|code| code.to_string()).unwrap_or_default();
                    if code == "530" || code == "535" {
                        SendOutcome::SenderRefused(format!("the SMTP server refused the credentials ({code})"))
                    } else if error_value.is_permanent() {
                        SendOutcome::Rejected(format!("SMTP {code}"))
                    } else if code.is_empty() {
                        SendOutcome::Uncertain("SMTP ended without an acknowledgement".into())
                    } else {
                        SendOutcome::Retry(format!("SMTP {code}"))
                    }
                }
            }
        })
    }

    boxed_async! {
        async fn preflight<'a>(&'a self, _sender: &'a str) -> PreflightResult {
            match self.mailer.test_connection().await {
                Ok(true) => PreflightResult::Ready,
                Ok(false) => PreflightResult::Refused("The SMTP server did not answer the connection check.".into()),
                Err(error_value) => PreflightResult::Refused(format!("The SMTP connection check failed: {error_value}")),
            }
        }
    }
}

fn sender_domain(sender: &str) -> Option<String> {
    let address = sender.rsplit_once('<').map_or(sender, |(_, rest)| rest.trim_end_matches('>'));
    let domain = address.trim().rsplit_once('@')?.1.trim().to_ascii_lowercase();
    (!domain.is_empty()).then_some(domain)
}

pub(super) fn transport_from_env(data_root: &Path, force_local: bool) -> Result<Option<(Arc<dyn Transport>, String)>> {
    let required = |name: &str| -> Result<String> {
        std::env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow::anyhow!("{name} is required for this mail transport."))
    };
    let optional = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    if force_local {
        let transport: Arc<dyn Transport> =
            Arc::new(DevelopmentTransport(DevelopmentMailbox::new(data_root.join(TEST_MAILBOX_FILE))));
        return Ok(Some((transport, "Konae <konae@localhost>".into())));
    }
    let transport: Arc<dyn Transport> = match std::env::var("KONAE_MAIL_TRANSPORT").as_deref() {
        Err(_) | Ok("") => return Ok(None),
        Ok("development") => Arc::new(DevelopmentTransport(DevelopmentMailbox::new(data_root.join(MAILBOX_FILE)))),
        Ok("resend") => {
            let secret = match optional("KONAE_RESEND_WEBHOOK_SECRET") {
                Some(value) => Some(webhook_key(&value)?),
                None => None,
            };
            Arc::new(ResendTransport::new(
                &optional("KONAE_RESEND_API_URL").unwrap_or_else(|| DEFAULT_RESEND_API.into()),
                &required("KONAE_RESEND_API_KEY")?,
                optional("KONAE_RESEND_DOMAINS_KEY"),
                secret,
            )?)
        }
        Ok("smtp") => {
            let tls = match optional("KONAE_SMTP_TLS").as_deref() {
                None | Some("starttls") => SmtpTls::StartTls,
                Some("implicit") => SmtpTls::Implicit,
                Some("none") => SmtpTls::None,
                Some(other) => anyhow::bail!("KONAE_SMTP_TLS={other} is not valid. Use starttls or implicit."),
            };
            let default_port = match tls {
                SmtpTls::Implicit => "465",
                SmtpTls::StartTls => "587",
                SmtpTls::None => "25",
            };
            let port = optional("KONAE_SMTP_PORT").unwrap_or_else(|| default_port.into()).parse::<u16>()?;
            let credentials = match (optional("KONAE_SMTP_USERNAME"), optional("KONAE_SMTP_PASSWORD")) {
                (Some(user), Some(password)) => Some((user, password)),
                (None, None) => None,
                _ => anyhow::bail!("Set both KONAE_SMTP_USERNAME and KONAE_SMTP_PASSWORD, or neither."),
            };
            Arc::new(SmtpTransport::new(&required("KONAE_SMTP_HOST")?, port, tls, credentials)?)
        }
        Ok(other) => {
            anyhow::bail!("KONAE_MAIL_TRANSPORT={other} is not a known transport. Use resend, smtp or development.")
        }
    };
    let from = match transport.name() {
        "development" => optional("KONAE_MAIL_FROM").unwrap_or_else(|| "Konae <konae@localhost>".into()),
        _ => required("KONAE_MAIL_FROM")?,
    };
    anyhow::ensure!(
        sender_domain(&from).is_some() && !from.contains(['\r', '\n']),
        "KONAE_MAIL_FROM must be an address such as 'Konae <no-reply@example.com>'."
    );
    Ok(Some((transport, from)))
}

pub(super) fn webhook_key(secret: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    let encoded = secret.strip_prefix("whsec_").unwrap_or(secret);
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| anyhow::anyhow!("KONAE_RESEND_WEBHOOK_SECRET is not a whsec_ signing secret."))
}
