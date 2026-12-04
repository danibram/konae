use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::{ErrorKind, Read},
    net::IpAddr,
    path::Path,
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
    pub accounts: Vec<Account>,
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

    fn validate(&mut self) -> Result<()> {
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
