use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::{ErrorKind, Read},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::super::accept::valid_component;

const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_MESSAGE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Config {
    version: u8,
    #[serde(default = "poll_seconds")]
    pub poll_seconds: u64,
    #[serde(default)]
    pub accounts: Vec<Account>,
    #[serde(default)]
    pub webhooks: Vec<Webhook>,
    pub smtp: Option<Smtp>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Account {
    pub id: String,
    pub app_id: String,
    pub source_id: String,
    pub host: String,
    #[serde(default = "port")]
    pub port: u16,
    pub username: String,
    pub password: String,
    #[serde(default = "mailbox")]
    pub mailbox: String,
    #[serde(default = "max_message_bytes")]
    pub max_message_bytes: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Webhook {
    pub id: String,
    pub app_id: String,
    pub source_id: String,
    pub token: String,
    pub address: Option<String>,
    #[serde(default = "ingress_message_bytes")]
    pub max_message_bytes: usize,
    #[serde(default = "ingress_messages_per_minute")]
    pub messages_per_minute: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Smtp {
    pub bind: SocketAddr,
    pub hostname: String,
    #[serde(default = "ingress_message_bytes")]
    pub max_message_bytes: usize,
    pub certificate: Option<PathBuf>,
    pub private_key: Option<PathBuf>,
    #[serde(default)]
    pub addresses: Vec<SmtpAddress>,
    #[serde(default)]
    pub domains: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SmtpAddress {
    pub address: String,
    pub app_id: String,
    pub source_id: String,
    #[serde(default = "ingress_messages_per_minute")]
    pub messages_per_minute: u32,
}

impl Smtp {
    fn validate(&mut self) -> Result<()> {
        ensure!(
            valid_host(&self.hostname) && self.hostname.parse::<IpAddr>().is_err(),
            "SMTP hostname must be a DNS name."
        );
        ensure!(
            (1..=MAX_INGRESS_BYTES).contains(&self.max_message_bytes),
            "SMTP maxMessageBytes must be between 1 and {MAX_INGRESS_BYTES}."
        );
        ensure!(
            self.certificate.is_some() == self.private_key.is_some(),
            "SMTP certificate and privateKey must be configured together."
        );
        ensure!(
            self.addresses.len() <= 128
                && self.domains.len() <= 16
                && (!self.addresses.is_empty() || !self.domains.is_empty()),
            "SMTP requires at least one route and allows up to 128 explicit addresses and 16 domains."
        );
        let mut domains = HashSet::new();
        for domain in &mut self.domains {
            domain.make_ascii_lowercase();
            ensure!(
                valid_address(&format!("a@{domain}")) && domains.insert(domain.as_str()),
                "SMTP domains must be unique ASCII DNS names."
            );
        }
        let mut addresses = HashSet::new();
        let mut destinations = HashSet::new();
        for binding in &mut self.addresses {
            binding.address.make_ascii_lowercase();
            ensure!(
                valid_address(&binding.address) && addresses.insert(binding.address.as_str()),
                "SMTP addresses must be unique ASCII email addresses."
            );
            ensure!(
                crate::runtime::valid_app_id(&binding.app_id)
                    && valid_component(&binding.source_id)
                    && destinations.insert((&binding.app_id, &binding.source_id)),
                "Each SMTP address needs a unique appId and sourceId binding."
            );
            ensure!(
                (1..=30).contains(&binding.messages_per_minute),
                "SMTP messagesPerMinute must be between 1 and 30."
            );
        }
        Ok(())
    }
}

pub(super) fn valid_address(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    (1..=64).contains(&local.len())
        && address.len() <= 254
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
        && valid_host(domain)
        && domain.parse::<IpAddr>().is_err()
        && !domain.ends_with('.')
}

const MAX_INGRESS_BYTES: usize = 16 * 1024 * 1024;

fn ingress_message_bytes() -> usize {
    8 * 1024 * 1024
}

fn ingress_messages_per_minute() -> u32 {
    6
}

pub(super) fn valid_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn poll_seconds() -> u64 {
    30
}
fn port() -> u16 {
    993
}
fn mailbox() -> String {
    "INBOX".to_owned()
}
fn max_message_bytes() -> u64 {
    16 * 1024 * 1024
}

impl Config {
    pub fn load(root: &Path) -> Result<Option<Self>> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = match options.open(root.join("email-intake.json")) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("Could not open private email-intake.json."),
        };
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file(),
            "email-intake.json must be a regular file."
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                metadata.permissions().mode() & 0o077 == 0,
                "Restrict email-intake.json to the installation user with chmod 600."
            );
        }
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_CONFIG_BYTES,
            "email-intake.json exceeds 65536 bytes."
        );
        let mut config: Self = serde_json::from_slice(&bytes).map_err(|error| {
            anyhow::anyhow!(
                "Invalid email-intake.json at line {}, column {}.",
                error.line(),
                error.column()
            )
        })?;
        config.validate()?;
        Ok(Some(config))
    }

    pub(super) fn validate(&mut self) -> Result<()> {
        ensure!(self.version == 1, "email-intake.json version must be 1.");
        ensure!(
            (10..=3600).contains(&self.poll_seconds) && self.accounts.len() <= 32,
            "email-intake.json allows at most 32 accounts and a pollSeconds of 10 to 3600."
        );
        let mut ids = HashSet::new();
        let mut destinations = HashSet::new();
        for account in &mut self.accounts {
            ensure!(
                valid_component(&account.id) && ids.insert(account.id.as_str()),
                "Email intake account IDs must be unique and use 1 to 64 ASCII letters, digits, '_' or '-'."
            );
            let id = &account.id;
            ensure!(
                crate::runtime::valid_app_id(&account.app_id)
                    && valid_component(&account.source_id),
                "Email intake account {id} needs a valid appId and sourceId."
            );
            account.host.make_ascii_lowercase();
            if account.mailbox.eq_ignore_ascii_case("INBOX") {
                account.mailbox.make_ascii_uppercase();
            }
            ensure!(
                valid_host(&account.host) && account.port != 0,
                "Email intake account {id} needs an IMAP host and a valid TLS port."
            );
            ensure!(
                printable(&account.username, 320)
                    && printable(&account.password, 1024)
                    && printable(&account.mailbox, 256),
                "Email intake account {id} needs printable ASCII username, password and mailbox."
            );
            ensure!(
                (1..=MAX_MESSAGE_BYTES).contains(&account.max_message_bytes),
                "Email intake account {id} needs maxMessageBytes between 1 and {MAX_MESSAGE_BYTES}."
            );
            ensure!(
                destinations.insert((
                    account.app_id.as_str(),
                    account.source_id.as_str(),
                    account.mailbox_key()
                )),
                "Email intake account {id} repeats a mailbox binding to the same app and source."
            );
        }
        ensure!(
            self.webhooks.len() <= 32,
            "email-intake.json allows at most 32 webhooks."
        );
        let mut ids = HashSet::new();
        let mut tokens = HashSet::new();
        let mut destinations = HashSet::new();
        let mut email_addresses = HashSet::new();
        for webhook in &mut self.webhooks {
            ensure!(
                valid_component(&webhook.id) && ids.insert(webhook.id.as_str()),
                "Email webhook IDs must be unique and use 1 to 64 ASCII letters, digits, '_' or '-'."
            );
            let id = &webhook.id;
            ensure!(
                crate::runtime::valid_app_id(&webhook.app_id)
                    && valid_component(&webhook.source_id)
                    && destinations.insert((&webhook.app_id, &webhook.source_id)),
                "Email webhook {id} needs a unique appId and sourceId binding."
            );
            if let Some(address) = &mut webhook.address {
                address.make_ascii_lowercase();
                ensure!(
                    valid_address(address)
                        && email_addresses.insert((&webhook.app_id, address.as_str())),
                    "Email webhook {id} needs a unique recipient address within its app."
                );
            }
            ensure!(
                valid_token(&webhook.token) && tokens.insert(webhook.token.as_str()),
                "Email webhook {id} needs a unique token of 64 lowercase hexadecimal characters."
            );
            ensure!(
                (1..=MAX_INGRESS_BYTES).contains(&webhook.max_message_bytes)
                    && (1..=30).contains(&webhook.messages_per_minute),
                "Email webhook {id} needs maxMessageBytes between 1 and {MAX_INGRESS_BYTES} and messagesPerMinute between 1 and 30."
            );
        }
        if let Some(smtp) = &mut self.smtp {
            smtp.validate()?;
        }
        Ok(())
    }
}

impl Account {
    pub fn mailbox_key(&self) -> String {
        let mut hash = Sha256::new();
        for field in [&self.host, &self.username, &self.mailbox] {
            hash.update(field.as_bytes());
            hash.update([0]);
        }
        hash.update(self.port.to_be_bytes());
        hex::encode(hash.finalize())
    }
}

fn printable(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value.bytes().all(|byte| (b' '..=b'~').contains(&byte))
}

fn valid_host(value: &str) -> bool {
    if value.parse::<IpAddr>().is_ok() {
        return true;
    }
    value.len() <= 253
        && value.trim_end_matches('.').split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}
