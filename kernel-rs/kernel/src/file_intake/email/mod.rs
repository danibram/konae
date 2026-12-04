mod checkpoint;
mod config;

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    time::{sleep, timeout},
};
use uuid::Uuid;

use self::config::{Account, Config};
use super::accept::{current_deployment, declared_source};
use crate::{AppState, Deployment};

const HELPER: &str = include_str!("imap.py");
const STAGE_PREFIX: &str = ".email-intake-";
const POLL_TIMEOUT: Duration = Duration::from_secs(90);

pub(crate) async fn start(state: &AppState) -> Result<()> {
    if state.execution_mode.is_test() {
        return Ok(());
    }
    let Some(config) = Config::load(&state.data_root)? else {
        return Ok(());
    };
    if config.accounts.is_empty() {
        return Ok(());
    }
    let status = timeout(
        Duration::from_secs(5),
        python().arg("import ssl, imaplib, email.parser").status(),
    )
    .await
    .context("Checking Python for email intake timed out.")?
    .context("Email intake requires python3 with the ssl and imaplib modules.")?;
    ensure!(
        status.success(),
        "Python could not load ssl and imaplib for email intake."
    );
    let staging = state.data_root.join("transfers");
    tokio::fs::create_dir_all(&staging).await?;
    clear_stale_staging(&staging).await?;
    let state = state.clone();
    tokio::spawn(async move {
        loop {
            for account in &config.accounts {
                if let Err(error) = poll_account(&state, account, &staging).await {
                    eprintln!("Email intake account {}: {error:#}", account.id);
                }
            }
            sleep(Duration::from_secs(config.poll_seconds)).await;
        }
    });
    Ok(())
}

fn python() -> Command {
    let mut command = Command::new("python3");
    command
        .args(["-I", "-B", "-c"])
        .env_remove("SSLKEYLOGFILE")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

struct Binding<'a> {
    deployment: &'a Deployment,
    source_id: &'a str,
    mailbox_key: String,
}

impl Binding<'_> {
    fn target(&self) -> (&Deployment, &str) {
        (self.deployment, self.source_id)
    }

    async fn ensure_available(&self, state: &AppState) -> Result<()> {
        let app = &self.deployment.id;
        state.app_recovery.ensure_available(app)?;
        ensure!(
            crate::maintenance::pause(&state.data_root, app).is_none(),
            "Email intake is paused while the app is in maintenance."
        );
        declared_source(
            &current_deployment(state, self.deployment).await?,
            self.source_id,
        )?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cursor {
    epoch: u32,
    uid: u32,
}

#[derive(Deserialize)]
struct Batch {
    epoch: Option<u32>,
    messages: Vec<Message>,
    failure: Option<Failure>,
}

#[derive(Deserialize)]
struct Message {
    uid: u32,
    attachments: Vec<Attachment>,
}

#[derive(Deserialize)]
struct Attachment {
    name: String,
}

#[derive(Deserialize)]
struct Failure {
    kind: FailureKind,
    uid: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum FailureKind {
    Transport,
    Missing,
    MessageLimit,
    Mime,
    AttachmentLimit,
}

impl FailureKind {
    fn reason(&self) -> &'static str {
        match self {
            Self::Transport => "The IMAP connection, authentication or response failed.",
            Self::Missing => "The message disappeared from the mailbox during the poll.",
            Self::MessageLimit => "The message exceeds maxMessageBytes.",
            Self::Mime => "The message has invalid or unsupported MIME.",
            Self::AttachmentLimit => {
                "The attachments exceed the count or byte limits, or an attachment is empty."
            }
        }
    }
}

async fn poll_account(state: &AppState, account: &Account, staging: &Path) -> Result<()> {
    let deployment = state
        .deployments
        .read()
        .await
        .values()
        .find(|app| app.id == account.app_id)
        .cloned()
        .context("The email intake account has no published app.")?;
    let binding = Binding {
        deployment: &deployment,
        source_id: &account.source_id,
        mailbox_key: account.mailbox_key(),
    };
    let cursor = checkpoint::read(state, &binding).await?;
    let staging = Stage::create(staging)?;
    let request = json!({
        "host": account.host,
        "port": account.port,
        "username": account.username,
        "password": account.password,
        "mailbox": account.mailbox,
        "epoch": cursor.map(|cursor| cursor.epoch),
        "after": cursor.map_or(0, |cursor| cursor.uid),
        "maxFileBytes": state.files.limits.max_file_bytes,
        "maxMessageBytes": account.max_message_bytes,
    });
    let mut command = python();
    command.arg(HELPER).current_dir(&staging.0);
    let batch = run_helper(command, &serde_json::to_vec(&request)?).await?;
    accept_batch(state, &binding, &staging.0, cursor, batch).await
}

async fn run_helper(mut command: Command, input: &[u8]) -> Result<Batch> {
    let output = timeout(POLL_TIMEOUT, async {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .context("Email intake helper stdin is unavailable.")?;
        stdin.write_all(input).await?;
        drop(stdin);
        Ok::<_, anyhow::Error>(child.wait_with_output().await?)
    })
    .await
    .context("The IMAP poll timed out.")??;
    ensure!(
        output.status.success(),
        "The email intake helper stopped before returning a batch."
    );
    serde_json::from_slice(&output.stdout)
        .map_err(|_| anyhow::anyhow!("The email intake helper returned an invalid batch."))
}

async fn accept_batch(
    state: &AppState,
    binding: &Binding<'_>,
    staging: &Path,
    mut cursor: Option<Cursor>,
    batch: Batch,
) -> Result<()> {
    let epoch = batch.epoch.unwrap_or_default();
    let start = cursor
        .filter(|cursor| cursor.epoch == epoch)
        .map_or(0, |cursor| cursor.uid);
    ensure!(
        (epoch != 0 || batch.messages.is_empty())
            && batch.messages.len() <= 4
            && batch
                .messages
                .first()
                .is_none_or(|message| message.uid > start)
            && batch
                .messages
                .windows(2)
                .all(|pair| pair[0].uid < pair[1].uid),
        "The email intake helper returned out-of-order UIDs."
    );
    for message in batch.messages {
        let uid = message.uid;
        accept_message(state, binding, staging, cursor, epoch, message)
            .await
            .with_context(|| {
                format!("Could not accept attachments for IMAP UIDVALIDITY {epoch}, UID {uid}.")
            })?;
        cursor = Some(Cursor { epoch, uid });
    }
    if let Some(failure) = batch.failure {
        if let Some(uid) = failure.uid {
            anyhow::bail!(
                "IMAP UIDVALIDITY {epoch}, UID {uid}. {}",
                failure.kind.reason()
            );
        }
        anyhow::bail!("{}", failure.kind.reason());
    }
    Ok(())
}

async fn accept_message(
    state: &AppState,
    binding: &Binding<'_>,
    staging: &Path,
    expected: Option<Cursor>,
    epoch: u32,
    message: Message,
) -> Result<()> {
    let (deployment, source_id) = binding.target();
    let uid = message.uid;
    let mailbox = &binding.mailbox_key;
    ensure!(
        message.attachments.len() <= 64,
        "The email intake helper returned too many attachments."
    );
    let mut versions = Vec::with_capacity(message.attachments.len());
    for (offset, attachment) in message.attachments.iter().enumerate() {
        let part = offset + 1;
        let file = staging.join(format!("{uid}.{part}"));
        let name = &attachment.name;
        ensure!(
            !name.is_empty() && name.len() <= 180 && !name.contains(['/', '\\']),
            "The email intake helper returned an invalid attachment name."
        );
        let path = format!("email/{mailbox}/{epoch}/{uid}/{part}-{name}");
        let key = format!("imap-v1:{mailbox}:{epoch}:{uid}:{part}");
        let outcome = super::accept_declared_staged(
            state,
            deployment,
            source_id,
            &file,
            &path,
            Some(&key),
            || Ok(()),
        )
        .await?;
        versions.push(outcome.version_id);
    }
    checkpoint::advance(state, binding, expected, Cursor { epoch, uid }, versions).await
}

struct Stage(PathBuf);

impl Stage {
    fn create(root: &Path) -> Result<Self> {
        let path = root.join(format!("{STAGE_PREFIX}{}", Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("Could not clean the email intake staging directory: {error}");
        }
    }
}

async fn clear_stale_staging(root: &Path) -> Result<()> {
    let mut entries = tokio::fs::read_dir(root).await?;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name();
        if let Some(id) = name
            .to_str()
            .and_then(|name| name.strip_prefix(STAGE_PREFIX))
            && Uuid::parse_str(id).is_ok()
            && entry.file_type().await?.is_dir()
        {
            tokio::fs::remove_dir_all(entry.path()).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
