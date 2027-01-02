use std::{net::IpAddr, sync::Mutex as SyncMutex, time::Duration};

use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    hkdf,
    rand::{SecureRandom, SystemRandom},
};

use rusqlite::params;
use sha2::Digest;

use crate::*;
use accounts::AccountMessage;
#[cfg(test)]
use accounts::DevelopmentMailbox;
use auth::{AuthError, ChallengeOutbox, IssuedChallenge, Purpose};

pub const MAIL_DATABASE: &str = crate::installation::database::FILE;
pub const TEST_MAIL_DATABASE: &str = "mail-test.sqlite";
const LEASE_MS: i64 = 2 * 60 * 1000;
const MAX_ATTEMPTS: i64 = 9;
const FIRST_BACKOFF_MS: i64 = 30_000;
const MAX_BACKOFF_MS: i64 = 60 * 60 * 1000;
const COMMIT_GRACE_MS: i64 = 60_000;
const PAUSED_APP_RETRY_MS: i64 = 60_000;
const BATCH: usize = 20;
const NOTICE_SYNC_BATCH: i64 = 50;
const NOTICE_SYNC_RETRY_MS: i64 = 60_000;
const WEBHOOK_TOLERANCE_SECONDS: i64 = crate::provider::SVIX_WINDOW_SECONDS as i64;
const PREFLIGHT_RETRY_MS: i64 = 10 * 60 * 1000;
const WALL_CLOCK_RECHECK: Duration = Duration::from_secs(60);
const DAY_MS: i64 = 86_400_000;

fn retry_backoff(attempts: i64) -> i64 {
    (FIRST_BACKOFF_MS << (attempts - 1).clamp(0, 20)).min(MAX_BACKOFF_MS)
}

mod transport;

use transport::transport_from_env;
#[cfg(test)]
use transport::{BoxFuture, DevelopmentTransport, webhook_key};
pub use transport::{
    LOCAL_MAILBOX, MAILBOX_FILE, OutgoingEmail, PreflightResult, ResendTransport, SendOutcome, SmtpTls, SmtpTransport,
    TEST_MAILBOX_FILE, Transport,
};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub recipient_per_minute: u32,
    pub recipient_per_day: u32,
    pub creator_per_day: u32,
    pub app_per_day: u32,
    pub installation_per_day: u32,
    pub client_per_hour: u32,
    pub notify_app_per_day: u32,
    pub notify_owner_per_day: u32,
    pub notify_recipient_per_day: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            recipient_per_minute: 3,
            recipient_per_day: 10,
            creator_per_day: 100,
            app_per_day: 100,
            installation_per_day: 1000,
            client_per_hour: 20,
            notify_app_per_day: 200,
            notify_owner_per_day: 500,
            notify_recipient_per_day: 50,
        }
    }
}

impl Limits {
    fn from_env() -> Result<Self> {
        for (old, new) in [
            ("KONAE_MAIL_LIMIT_CREATOR_PER_DAY", "KONAE_MAIL_LIMIT_OWNER_PER_DAY"),
            ("KONAE_MAIL_LIMIT_NOTIFY_CREATOR_PER_DAY", "KONAE_MAIL_LIMIT_NOTIFY_OWNER_PER_DAY"),
        ] {
            if std::env::var(old).ok().filter(|value| !value.is_empty()).is_some() {
                anyhow::bail!("{old} is now {new}. Set {new} to the same value and remove {old}.");
            }
        }
        let defaults = Self::default();
        let read = |name: &str, default: u32| -> Result<u32> {
            match std::env::var(name).as_deref() {
                Err(_) | Ok("") => Ok(default),
                Ok(value) => value
                    .parse::<u32>()
                    .ok()
                    .filter(|value| *value > 0)
                    .ok_or_else(|| anyhow::anyhow!("{name}={value} is not a positive whole number.")),
            }
        };
        Ok(Self {
            recipient_per_minute: read("KONAE_MAIL_LIMIT_RECIPIENT_PER_MINUTE", defaults.recipient_per_minute)?,
            recipient_per_day: read("KONAE_MAIL_LIMIT_RECIPIENT_PER_DAY", defaults.recipient_per_day)?,
            creator_per_day: read("KONAE_MAIL_LIMIT_OWNER_PER_DAY", defaults.creator_per_day)?,
            app_per_day: read("KONAE_MAIL_LIMIT_APP_PER_DAY", defaults.app_per_day)?,
            installation_per_day: read("KONAE_MAIL_LIMIT_INSTALLATION_PER_DAY", defaults.installation_per_day)?,
            client_per_hour: read("KONAE_MAIL_LIMIT_CLIENT_PER_HOUR", defaults.client_per_hour)?,
            notify_app_per_day: read("KONAE_MAIL_LIMIT_NOTIFY_APP_PER_DAY", defaults.notify_app_per_day)?,
            notify_owner_per_day: read("KONAE_MAIL_LIMIT_NOTIFY_OWNER_PER_DAY", defaults.notify_owner_per_day)?,
            notify_recipient_per_day: read(
                "KONAE_MAIL_LIMIT_NOTIFY_RECIPIENT_PER_DAY",
                defaults.notify_recipient_per_day,
            )?,
        })
    }
}

fn mail_secret(key: &str, development: bool) -> Result<String> {
    if let Some(secret) = std::env::var("KONAE_MAIL_SECRET").ok().filter(|value| !value.is_empty()) {
        anyhow::ensure!(secret.len() >= 32, "KONAE_MAIL_SECRET must be at least 32 characters.");
        return Ok(secret);
    }
    anyhow::ensure!(
        development || key != DEFAULT_SETUP_KEY,
        "Email needs a secret to encrypt queued links. Set KONAE_MAIL_SECRET, or set KONAE_SETUP_KEY to a secret value."
    );
    Ok(key.to_owned())
}

struct LinkKey(LessSafeKey);

impl LinkKey {
    fn derive(secret: &str) -> Self {
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, b"konae-mail-v1").extract(secret.as_bytes());
        let okm = prk.expand(&[b"account link"], &AES_256_GCM).expect("HKDF output fits AES-256");
        Self(LessSafeKey::new(UnboundKey::from(okm)))
    }

    fn seal(&self, id: &str, link: &str) -> Result<(Vec<u8>, Vec<u8>), AuthError> {
        let mut nonce = [0_u8; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).map_err(|_| AuthError::PasswordHash)?;
        let mut sealed = link.as_bytes().to_vec();
        self.0
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(nonce), Aad::from(id.as_bytes()), &mut sealed)
            .map_err(|_| AuthError::PasswordHash)?;
        Ok((nonce.to_vec(), sealed))
    }

    fn open(&self, id: &str, nonce: &[u8], sealed: &[u8]) -> Option<String> {
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let mut buffer = sealed.to_vec();
        let plain = self.0.open_in_place(nonce, Aad::from(id.as_bytes()), &mut buffer).ok()?;
        String::from_utf8(plain.to_vec()).ok()
    }
}

pub(crate) fn validate_migration_key(connection: &Connection, secret: &str) -> Result<()> {
    let key = LinkKey::derive(secret);
    let mut statement =
        connection.prepare("SELECT id, link_nonce, link_sealed FROM jobs WHERE link_sealed IS NOT NULL ORDER BY id")?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<Vec<u8>>>(1)?, row.get::<_, Option<Vec<u8>>>(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, nonce, sealed) in rows {
        let (Some(nonce), Some(sealed)) = (nonce, sealed) else {
            anyhow::bail!(
                "mail.sqlite job {id} has incomplete encrypted link data. Keep its backup and drain it with the Kernel release that created it."
            );
        };
        anyhow::ensure!(
            key.open(&id, &nonce, &sealed).is_some(),
            "The supplied installation mail key cannot decrypt a queued link in mail.sqlite (job {id}). Preserve the original key and run the release that created this queue; a new key cannot recover these bytes."
        );
    }
    Ok(())
}

pub fn render(purpose: Purpose, app_name: &str, inviter: Option<&str>, link: &str) -> (String, String, String) {
    let name = one_line(app_name, 80);
    let name = if name.is_empty() { "Konae".to_owned() } else { name };
    let inviter = inviter.map(|value| one_line(value, 254)).filter(|value| !value.is_empty());
    let (subject, lead, action, expiry, ignore) = match purpose {
        Purpose::Verification => (
            format!("Confirm your email for {name}"),
            format!("Someone asked to create an account on {name} with this email address."),
            "Choose your password and confirm the account",
            "The link works once and expires in 24 hours.",
            "If you did not ask for this, ignore this email. No account becomes active without this link.",
        ),
        Purpose::Recovery => (
            format!("Reset your password for {name}"),
            format!("Someone asked to reset the password of your account on {name}."),
            "Choose a new password",
            "The link works once and expires in 30 minutes. Your other sessions end when you confirm.",
            "If you did not ask for this, ignore this email. Your password stays the same.",
        ),
        Purpose::Invitation => (
            match &inviter {
                Some(inviter) => format!("{inviter} invited you to {name}"),
                None => format!("You are invited to {name}"),
            },
            match &inviter {
                Some(inviter) => format!("{inviter} invited you to join {name} with this email address."),
                None => format!("You are invited to join {name} with this email address."),
            },
            "Accept the invitation",
            "The link works once and expires in 7 days.",
            "If you do not expect this invitation, ignore this email.",
        ),
    };
    let text = format!("{lead}\n\n{action}:\n{link}\n\n{expiry}\n\n{ignore}\n");
    let html = format!(
        "<!doctype html><html><body style=\"font-family:system-ui,sans-serif;line-height:1.5;color:#20232a\"><p>{}</p><p><a href=\"{}\">{}</a></p><p>{}</p><p style=\"color:#586174\">{}</p></body></html>",
        escape_html(&lead),
        escape_html(link),
        escape_html(action),
        escape_html(expiry),
        escape_html(ignore),
    );
    (subject, text, html)
}

pub fn one_line(value: &str, max: usize) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

pub use crate::own_page::escape as escape_html;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Preflight {
    pub state: &'static str,
    pub reason: Option<String>,
    pub checked_at: Option<i64>,
}

impl Preflight {
    fn retry_at(&self) -> Option<i64> {
        self.checked_at.filter(|_| self.state == "refused").map(|at| at + PREFLIGHT_RETRY_MS)
    }
}

pub struct Notice<'a> {
    pub recipient: &'a str,
    pub scope: &'a str,
    pub creator: &'a str,
    pub app_name: &'a str,
    pub action: &'a str,
    pub subject: &'a str,
    pub text: &'a str,
    pub html: &'a str,
    pub account_id: Option<&'a str>,
    pub intent_id: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum NoticeOutcome {
    Queued,
    Refused(&'static str),
}

const NOTICE_TTL_MS: i64 = DAY_MS;

pub struct Admission<'a> {
    pub recipient: &'a str,
    pub client: Option<IpAddr>,
    pub scope: &'a str,
    pub creator: Option<&'a str>,
}

pub struct MailQueue {
    path: PathBuf,
    data_root: PathBuf,
    key: LinkKey,
    transport: Arc<dyn Transport>,
    from: String,
    limits: Limits,
    preflight: SyncMutex<Preflight>,
    wake: tokio::sync::Notify,
    interval: Duration,
    pub accounts: Vec<crate::installation::AccountDatabase>,
}

struct Claimed {
    id: String,
    purpose: String,
    recipient: String,
    scope: String,
    app_name: String,
    inviter: Option<String>,
    token_hash: String,
    nonce: Option<Vec<u8>>,
    sealed: Option<Vec<u8>>,
    link_expires_at: i64,
    attempts: i64,
    created_at: i64,
    action: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct MailBody {
    subject: String,
    text: String,
    html: String,
}

struct NoticeReceiptSync {
    job_id: String,
    intent_id: String,
    recipient: String,
    scope: String,
    result: String,
}

pub const NOTIFY: &str = "notify";

fn now() -> i64 {
    now_ms() as i64
}

fn purpose_named(name: &str) -> Option<Purpose> {
    match name {
        "verification" => Some(Purpose::Verification),
        "recovery" => Some(Purpose::Recovery),
        "invitation" => Some(Purpose::Invitation),
        _ => None,
    }
}

fn hashed(kind: &str, value: &str) -> String {
    hex::encode(sha2::Sha256::digest(format!("{kind}:{value}").as_bytes()))
}

impl MailQueue {
    pub fn from_env(
        data_root: &Path,
        key: &str,
        installation: &crate::installation::Installation,
        force_local: bool,
    ) -> Result<Option<Arc<Self>>> {
        let Some((transport, from)) = transport_from_env(data_root, force_local)? else {
            return Ok(None);
        };
        let secret = mail_secret(key, transport.name() == "development")?;
        let interval = std::env::var("KONAE_MAIL_WORKER_INTERVAL_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(5000);
        let queue_path = if force_local { TEST_MAIL_DATABASE } else { MAIL_DATABASE };
        let mut queue = Self::open_at(
            data_root,
            data_root.join(queue_path),
            transport,
            &from,
            &secret,
            Limits::from_env()?,
            Duration::from_millis(interval),
        )?;
        queue.accounts = installation.accounts.clone();
        Ok(Some(Arc::new(queue)))
    }

    pub fn open(
        data_root: &Path,
        transport: Arc<dyn Transport>,
        from: &str,
        secret: &str,
        limits: Limits,
        interval: Duration,
    ) -> Result<Self> {
        Self::open_at(data_root, data_root.join(MAIL_DATABASE), transport, from, secret, limits, interval)
    }

    fn open_at(
        data_root: &Path,
        path: PathBuf,
        transport: Arc<dyn Transport>,
        from: &str,
        secret: &str,
        limits: Limits,
        interval: Duration,
    ) -> Result<Self> {
        let queue = Self {
            path,
            data_root: data_root.to_path_buf(),
            key: LinkKey::derive(secret),
            transport,
            from: from.to_owned(),
            limits,
            preflight: SyncMutex::new(Preflight { state: "checking", reason: None, checked_at: None }),
            wake: tokio::sync::Notify::new(),
            interval: interval.max(Duration::from_millis(50)),
            accounts: Vec::new(),
        };
        install(&*queue.connection()?)?;
        Ok(queue)
    }

    fn connection(&self) -> rusqlite::Result<crate::installation::database::ProtectedConnection> {
        crate::installation::database::open_path(&self.path)
    }

    fn read_connection(&self) -> rusqlite::Result<crate::installation::database::ProtectedConnection> {
        crate::installation::database::open_with_flags(&self.path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    }

    pub fn preflight(&self) -> Preflight {
        self.preflight.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    pub fn local_mailbox(&self) -> Option<PathBuf> {
        (self.transport.name() == "development").then(|| {
            let name = if self.path.file_name().is_some_and(|name| name == TEST_MAIL_DATABASE) {
                TEST_MAILBOX_FILE
            } else {
                MAILBOX_FILE
            };
            self.data_root.join(name)
        })
    }

    fn local_mailbox_warning(&self) -> String {
        if self.path.file_name().is_some_and(|name| name == TEST_MAIL_DATABASE) {
            format!("Local test email is written to {}. No email leaves this Kernel.", TEST_MAILBOX_FILE)
        } else {
            LOCAL_MAILBOX.to_owned()
        }
    }

    fn database_path(&self) -> &Path {
        &self.path
    }

    fn set_preflight(&self, result: PreflightResult) {
        let next = match result {
            PreflightResult::Ready => Preflight { state: "ready", reason: None, checked_at: Some(now()) },
            PreflightResult::Refused(reason) => {
                eprintln!("Email sending is off: {reason}");
                Preflight { state: "refused", reason: Some(reason), checked_at: Some(now()) }
            }
        };
        *self.preflight.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
    }

    async fn check_sender(&self) {
        self.set_preflight(self.transport.preflight(&self.from).await);
    }

    pub async fn run_preflight(&self) -> Preflight {
        self.check_sender().await;
        self.wake();
        self.preflight()
    }

    fn wake(&self) {
        self.wake.notify_one();
    }

    fn write_and_wake<T, E>(&self, write: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        let result = write();
        // An S3 commit can reach storage even when the caller receives an error.
        self.wake();
        result
    }

    fn write_queue<T>(&self, write: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut connection = self.connection()?;
        self.write_queue_on(&mut connection, write)
    }

    fn write_queue_on<T>(
        &self,
        connection: &mut Connection,
        write: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let transaction = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let value = write(&transaction)?;
        self.write_and_wake(|| transaction.commit())?;
        Ok(value)
    }

    pub(crate) fn issue_challenge<T>(
        &self,
        delivery: &accounts::Delivery,
        issue: impl FnOnce(Option<&dyn ChallengeOutbox>) -> Result<T, AuthError>,
    ) -> Result<T, AuthError> {
        let outbox = self.outbox(
            &delivery.scope,
            delivery.creator.as_deref(),
            &delivery.app_name,
            delivery.inviter.as_deref(),
            &delivery.page,
        );
        self.write_and_wake(|| issue(Some(&outbox)))
    }

    pub fn record_notice(&self, notice: &Notice<'_>) -> Result<NoticeOutcome> {
        self.write_queue(|transaction| {
            let at = now();
            if let Some(kind) = check_notice_budget(transaction, &self.limits, notice, at)? {
                return Ok(NoticeOutcome::Refused(kind));
            }
            let error_kind = (self.preflight().state != "ready").then_some("sender-not-ready");
            let id = Uuid::new_v4().to_string();
            self.insert_notice_job(transaction, notice, &id, at, error_kind)?;
            if let Some(kind) = error_kind { Ok(NoticeOutcome::Refused(kind)) } else { Ok(NoticeOutcome::Queued) }
        })
    }

    fn insert_notice_job(
        &self,
        transaction: &rusqlite::Transaction<'_>,
        notice: &Notice<'_>,
        id: &str,
        at: i64,
        error_kind: Option<&str>,
    ) -> Result<()> {
        let sealed = serde_json::to_string(&MailBody {
            subject: notice.subject.to_owned(),
            text: notice.text.to_owned(),
            html: notice.html.to_owned(),
        })?;
        let (state, nonce, sealed) = if error_kind.is_none() {
            let (nonce, sealed) =
                self.key.seal(id, &sealed).map_err(|_| anyhow::anyhow!("The notice could not be sealed."))?;
            ("pending", Some(nonce), Some(sealed))
        } else {
            ("failed", None, None)
        };
        transaction.execute(
            "INSERT INTO jobs (id, purpose, recipient, scope, creator, app_name, token_hash, link_nonce, link_sealed,
               link_expires_at, state, attempts, next_attempt_at, error_kind, created_at, updated_at, action)
             VALUES (?1, 'notify', ?2, ?3, ?4, ?5, '', ?6, ?7, ?8, ?9, 0, ?10, ?11, ?10, ?10, ?12)",
            params![
                id,
                notice.recipient,
                notice.scope,
                notice.creator,
                notice.app_name,
                nonce,
                sealed,
                (at + NOTICE_TTL_MS) / 1000,
                state,
                at,
                error_kind,
                notice.action
            ],
        )?;
        Ok(())
    }

    pub fn record_notice_intent(&self, notice: &Notice<'_>) -> Result<NoticeOutcome> {
        let intent_id = notice.intent_id.ok_or_else(|| anyhow::anyhow!("Notify intent ID is missing."))?;
        let (outcome, new_job) = self.write_queue(|transaction| {
            let receipt: Option<String> = transaction
                .query_row(
                    "SELECT outcome FROM notice_receipts WHERE intent_id=?1 AND recipient=?2",
                    params![intent_id, notice.recipient],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(outcome) = receipt {
                return Ok((notice_outcome(&outcome), None));
            }
            let at = now();
            let job_id =
                hex::encode(sha2::Sha256::digest(format!("notify:{intent_id}:{}", notice.recipient).as_bytes()));
            let (outcome, receipt_job, receipt_kind) =
                if let Some(kind) = check_notice_budget(transaction, &self.limits, notice, at)? {
                    (NoticeOutcome::Refused(kind), None, kind)
                } else {
                    self.insert_notice_job(transaction, notice, &job_id, at, None)?;
                    (NoticeOutcome::Queued, Some(job_id.as_str()), "queued")
                };
            transaction.execute(
                "INSERT INTO notice_receipts (intent_id, recipient, job_id, account_id, outcome, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![intent_id, notice.recipient, receipt_job, notice.account_id, receipt_kind, at],
            )?;
            Ok((outcome, receipt_job.map(str::to_owned)))
        })?;
        if let Some(job_id) = new_job {
            self.sync_notice_result(&job_id, "queued")?;
        }
        Ok(outcome)
    }

    pub(crate) fn prepare_app_transfer(&self, scope: &str) -> Result<()> {
        self.sync_notice_results_for_scope(scope)?;
        let connection = self.connection()?;
        let pending: i64 = connection.query_row(
            "SELECT COUNT(*) FROM jobs WHERE scope=?1 AND purpose='notify' AND state='pending'",
            [scope],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            pending == 0,
            "App transfer is blocked while {pending} notice mail job(s) remain pending in mail.sqlite for {scope}. Keep the app on this installation until those jobs reach a terminal result, then retry."
        );
        Ok(())
    }

    pub fn admit(&self, admission: &Admission<'_>) -> Result<(), AuthError> {
        let preflight = self.preflight();
        if preflight.state != "ready" {
            return Err(AuthError::MailBlocked(
                "This installation cannot send email right now, so it cannot send account links. Try again later."
                    .into(),
            ));
        }
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let at = now();
        transaction.execute("DELETE FROM requests WHERE at <= ?1", [at - DAY_MS])?;
        let recipient = hashed("recipient", admission.recipient);
        let recipient_in_scope = hashed("recipient", &format!("{}|{}", admission.scope, admission.recipient));
        let client = admission.client.map(|client| hashed("client", &crate::limits::client_key(client)));
        let requests = |dimension: &str, key: &str, since: i64| -> Result<u32, AuthError> {
            transaction
                .query_row(
                    "SELECT COUNT(*) FROM requests WHERE dimension = ?1 AND key = ?2 AND at > ?3",
                    params![dimension, key, since],
                    |row| row.get(0),
                )
                .map_err(Into::into)
        };
        let limits = &self.limits;
        if requests("recipient", &recipient, at - 60_000)? >= limits.recipient_per_minute {
            return Err(AuthError::MailLimit("Too many emails to this address. Wait a minute and try again.".into()));
        }
        if requests("recipient-scope", &recipient_in_scope, at - DAY_MS)? >= limits.recipient_per_day {
            return Err(AuthError::MailLimit(
                "This address has received the most account emails allowed today. Try again tomorrow.".into(),
            ));
        }
        if let Some(client) = &client
            && requests("client", client, at - 3_600_000)? >= limits.client_per_hour
        {
            return Err(AuthError::MailLimit("Too many email requests from this network. Try again later.".into()));
        }
        check_job_budget(&transaction, "main", limits, admission.scope, admission.creator, at)?;
        let counted = [("recipient", &recipient), ("recipient-scope", &recipient_in_scope)];
        for (dimension, key) in counted.into_iter().chain(client.as_ref().map(|client| ("client", client))) {
            transaction
                .execute("INSERT INTO requests(dimension, key, at) VALUES (?1, ?2, ?3)", params![dimension, key, at])?;
        }
        transaction.commit().map_err(Into::into)
    }

    fn outbox<'a>(
        &'a self,
        scope: &'a str,
        creator: Option<&'a str>,
        app_name: &'a str,
        inviter: Option<&'a str>,
        page: &'a str,
    ) -> JobOutbox<'a> {
        JobOutbox { queue: self, scope, creator, app_name, inviter, page }
    }

    pub async fn run_once(&self) -> Result<usize> {
        let mut remaining = BATCH;
        self.run_scope(None, &mut remaining).await
    }

    const DEADLINES: &str = "SELECT scope, CASE
        WHEN leased_until IS NULL THEN next_attempt_at
        WHEN ?1 AND purpose='notify' THEN leased_until + 1
        ELSE max(next_attempt_at, leased_until + 1)
    END AS due FROM jobs WHERE state='pending' AND ?2
    UNION ALL
    SELECT j.scope, r.sync_after FROM notice_receipts r JOIN jobs j ON j.id=r.job_id
    WHERE r.reflected_result IS NULL";

    fn due_scopes(&self, at: i64) -> Result<Vec<String>> {
        let connection = self.read_connection()?;
        Ok(crate::query_rows(
            &connection,
            &format!("SELECT scope FROM ({}) WHERE due <= ?3 GROUP BY scope ORDER BY min(due), scope", Self::DEADLINES),
            params![self.transport.name() == "smtp", self.preflight().state == "ready", at],
            |row| row.get(0),
        )?)
    }

    async fn run_due(&self, state: &AppState, at: i64) -> Result<usize> {
        let mut remaining = BATCH;
        let mut sent = 0;
        let mut scopes = self.due_scopes(at)?;
        scopes
            .sort_by_key(|scope| scope.strip_prefix("deployment:").is_some_and(|app| state.app_recovery.protects(app)));
        for scope in scopes {
            let _handle = if let Some(app) = scope.strip_prefix("deployment:") {
                let handle = match tokio::time::timeout(Duration::from_secs(1), state.open_app(app)).await {
                    Ok(Ok(handle)) => handle,
                    Ok(Err(error)) => {
                        eprintln!("Mail worker could not open app {app}: {error:#}");
                        continue;
                    }
                    Err(_) => continue,
                };
                if state.app_recovery.allow_store_change(app, "deliver app email").is_err() {
                    continue;
                }
                handle
            } else {
                None
            };
            sent += self.run_scope(Some(&scope), &mut remaining).await?;
            if remaining == 0 {
                break;
            }
        }
        Ok(sent)
    }

    async fn run_scope(&self, scope: Option<&str>, remaining: &mut usize) -> Result<usize> {
        self.sync_notice_results(scope)?;
        if self.preflight().state != "ready" {
            return Ok(0);
        }
        let mut sent = 0;
        while *remaining > 0 {
            let Some(job) = self.claim(scope)? else { break };
            *remaining -= 1;
            if self.process(job).await? {
                sent += 1;
            }
            if self.preflight().state != "ready" {
                break;
            }
        }
        Ok(sent)
    }

    fn next_due_at(&self) -> Result<Option<i64>> {
        let connection = self.read_connection()?;
        let due: Option<i64> = connection.query_row(
            &format!("SELECT min(due) FROM ({})", Self::DEADLINES),
            params![self.transport.name() == "smtp", true],
            |row| row.get(0),
        )?;
        Ok(due.into_iter().chain(self.preflight().retry_at()).min())
    }

    fn has_due_jobs(&self, at: i64, allowed: Option<&str>) -> Result<bool> {
        let connection = self.read_connection()?;
        let smtp = self.transport.name() == "smtp";
        Ok(connection.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM (
                    SELECT scope FROM jobs
                    WHERE state='pending' AND next_attempt_at <= ?1
                      AND (leased_until IS NULL OR leased_until < ?1)
                    UNION ALL
                    SELECT scope FROM jobs
                    WHERE ?3=1 AND state='pending' AND purpose='notify' AND leased_until < ?1
                ) WHERE (?2 IS NULL OR scope=?2)
            )",
            params![at, allowed, i64::from(smtp)],
            |row| row.get(0),
        )?)
    }

    fn claim(&self, allowed: Option<&str>) -> Result<Option<Claimed>> {
        let at = now();
        if !self.has_due_jobs(at, allowed)? {
            return Ok(None);
        }
        if self.transport.name() == "smtp" {
            let uncertain = {
                let connection = self.connection()?;
                crate::query_rows(&connection,
                    "UPDATE jobs SET state='failed', error_kind='delivery-uncertain', link_nonce=NULL, link_sealed=NULL,
                       leased_until=NULL, updated_at=?1
                    WHERE purpose='notify' AND state='pending' AND leased_until IS NOT NULL AND leased_until < ?1
                      AND (?2 IS NULL OR scope=?2)
                     RETURNING id",
                    params![at, allowed], |row| row.get::<_, String>(0),
)?
            };
            for id in uncertain {
                self.sync_notice_result(&id, "uncertain")?;
            }
        }
        let connection = self.connection()?;
        Ok(connection
            .query_row(
                "UPDATE jobs SET leased_until = ?1, attempts = attempts + 1, updated_at = ?2
             WHERE id IN (
                 SELECT id FROM jobs WHERE state = 'pending' AND next_attempt_at <= ?2
                   AND (?3 IS NULL OR scope=?3)
                 AND (leased_until IS NULL OR leased_until < ?2)
               ORDER BY next_attempt_at LIMIT 1)
             RETURNING id, purpose, recipient, scope, app_name, token_hash, link_nonce, link_sealed,
                       link_expires_at, attempts, created_at, inviter, action",
                params![at + LEASE_MS, at, allowed],
                |row| {
                    Ok(Claimed {
                        id: row.get(0)?,
                        purpose: row.get(1)?,
                        recipient: row.get(2)?,
                        scope: row.get(3)?,
                        app_name: row.get(4)?,
                        token_hash: row.get(5)?,
                        nonce: row.get(6)?,
                        sealed: row.get(7)?,
                        link_expires_at: row.get(8)?,
                        attempts: row.get(9)?,
                        created_at: row.get(10)?,
                        inviter: row.get(11)?,
                        action: row.get(12)?,
                    })
                },
            )
            .optional()?)
    }

    fn identity_path(&self, scope: &str) -> Option<PathBuf> {
        if let Some(account) = self.accounts.iter().find(|account| account.scope == scope) {
            return Some(self.data_root.join(account.file));
        }
        let id = scope.strip_prefix("deployment:")?;
        (!id.is_empty() && !id.contains(['/', '\\', '.'])).then(|| crate::layout::identity(&self.data_root, id))
    }

    fn read_identity(&self, scope: &str) -> Result<Option<crate::app_recovery::ProtectedConnection>> {
        let Some(path) = self.identity_path(scope).filter(|path| path.is_file()) else {
            return Ok(None);
        };
        let db = crate::installation::database::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(Some(db))
    }

    fn challenge_open(&self, job: &Claimed) -> Result<bool> {
        let Some(connection) = self.read_identity(&job.scope)? else {
            return Ok(false);
        };
        Ok(connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM account_challenges WHERE token_hash = ?1 AND scope = ?2
               AND consumed_at IS NULL AND expires_at > ?3)",
            params![job.token_hash, job.scope, now() / 1000],
            |row| row.get(0),
        )?)
    }

    fn refuse_delivery(&self, job: &Claimed, reason: &str) -> Result<bool> {
        self.finish_failed(&job.id, reason)?;
        Ok(false)
    }

    async fn process(&self, job: Claimed) -> Result<bool> {
        if crate::maintenance::holds_mail(&self.data_root, &job.scope) {
            self.release(&job.id, PAUSED_APP_RETRY_MS, false, None)?;
            return Ok(false);
        }
        let notice = job.purpose == NOTIFY;
        if notice && !self.notice_recipient_active(&job)? {
            return self.refuse_delivery(&job, "recipient-revoked");
        }
        if job.link_expires_at * 1000 <= now() {
            return self.refuse_delivery(&job, if notice { "notice-expired" } else { "link-expired" });
        }
        if !notice && !self.challenge_open(&job)? {
            if now() - job.created_at < COMMIT_GRACE_MS {
                self.release(&job.id, 5_000, false, None)?;
                return Ok(false);
            }
            return self.refuse_delivery(&job, "superseded");
        }
        let Some(opened) = job
            .nonce
            .as_ref()
            .zip(job.sealed.as_ref())
            .and_then(|(nonce, sealed)| self.key.open(&job.id, nonce, sealed))
        else {
            return self.refuse_delivery(&job, "secret-unavailable");
        };
        let (body, account) = if notice {
            let Ok(body) = serde_json::from_str::<MailBody>(&opened) else {
                return self.refuse_delivery(&job, "secret-unavailable");
            };
            (body, None)
        } else {
            let Some(purpose) = purpose_named(&job.purpose) else {
                return self.refuse_delivery(&job, "secret-unavailable");
            };
            let (subject, text, html) = render(purpose, &job.app_name, job.inviter.as_deref(), &opened);
            let account = AccountMessage {
                to: job.recipient.clone(),
                purpose,
                scope: job.scope.clone(),
                link: opened,
                expires_at: job.link_expires_at,
            };
            (MailBody { subject, text, html }, Some(account))
        };
        let email = OutgoingEmail {
            id: job.id.clone(),
            from: self.from.clone(),
            to: job.recipient.clone(),
            scope: job.scope.clone(),
            subject: body.subject,
            text: body.text,
            html: body.html,
            account,
            action: if notice { job.action.clone() } else { None },
        };
        self.deliver(job, email).await
    }

    fn notice_recipient_active(&self, job: &Claimed) -> Result<bool> {
        let connection = self.connection()?;
        let account_id: Option<String> = connection
            .query_row("SELECT account_id FROM notice_receipts WHERE job_id=?1", [&job.id], |row| row.get(0))
            .optional()?
            .flatten();
        drop(connection);
        let Some(account_id) = account_id else { return Ok(true) };
        let Some(identity) = self.read_identity(&job.scope)? else {
            return Ok(false);
        };
        Ok(identity.query_row(
            "SELECT EXISTS(SELECT 1 FROM app_users WHERE id=?1 AND state='active' AND verified_at IS NOT NULL AND email=?2 COLLATE NOCASE)",
            params![account_id, job.recipient], |row| row.get(0),
        )?)
    }

    async fn deliver(&self, job: Claimed, email: OutgoingEmail) -> Result<bool> {
        let pending = crate::copies::Pending::begin(
            &self.data_root,
            &job.id,
            "delivering mail and recording the provider outcome",
        )?;
        let delivered = self.send_and_record(&job, &email).await;
        pending.finish()?;
        delivered
    }

    async fn send_and_record(&self, job: &Claimed, email: &OutgoingEmail) -> Result<bool> {
        match self.transport.send(email).await {
            SendOutcome::Accepted { provider_id, delivered } => {
                self.record_accepted(&job.id, provider_id.as_deref(), delivered)?;
                Ok(true)
            }
            SendOutcome::Retry(reason) => {
                eprintln!("Email job {} will retry: {reason}", job.id);
                if job.attempts >= MAX_ATTEMPTS {
                    self.finish_failed(&job.id, "provider-unavailable")?;
                } else {
                    self.release(&job.id, retry_backoff(job.attempts), true, Some("provider-unavailable"))?;
                }
                Ok(false)
            }
            SendOutcome::Uncertain(reason) => {
                eprintln!("Email job {} has an uncertain SMTP result: {reason}", job.id);
                self.finish_failed(&job.id, "delivery-uncertain")?;
                Ok(false)
            }
            SendOutcome::Rejected(reason) => {
                eprintln!("Email job {} was rejected: {reason}", job.id);
                self.finish_failed(&job.id, "rejected")?;
                Ok(false)
            }
            SendOutcome::SenderRefused(reason) => {
                self.release(&job.id, 0, false, Some("sender-refused"))?;
                self.set_preflight(PreflightResult::Refused(reason));
                Ok(false)
            }
        }
    }

    fn release(&self, id: &str, delay_ms: i64, counted: bool, error_kind: Option<&str>) -> Result<()> {
        let at = now();
        self.connection()?.execute(
            "UPDATE jobs SET leased_until = NULL, next_attempt_at = ?1, updated_at = ?2,
               attempts = attempts - ?3, error_kind = COALESCE(?4, error_kind)
             WHERE id = ?5 AND state = 'pending'",
            params![at + delay_ms, at, if counted { 0 } else { 1 }, error_kind, id],
        )?;
        Ok(())
    }

    fn finish_failed(&self, id: &str, kind: &str) -> Result<()> {
        self.connection()?.execute(
            "UPDATE jobs SET state = 'failed', error_kind = ?1, link_nonce = NULL, link_sealed = NULL,
               leased_until = NULL, updated_at = ?2
             WHERE id = ?3 AND state = 'pending'",
            params![kind, now(), id],
        )?;
        self.sync_notice_result(id, if kind == "delivery-uncertain" { "uncertain" } else { "failed" })?;
        Ok(())
    }

    fn record_accepted(&self, id: &str, provider_id: Option<&str>, delivered: bool) -> Result<()> {
        let mut connection = self.connection()?;
        let transaction = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        transaction.execute(
            "UPDATE jobs SET state = ?1, provider_id = ?2, link_nonce = NULL, link_sealed = NULL,
               leased_until = NULL, updated_at = ?3
             WHERE id = ?4 AND state = 'pending'",
            params![if delivered { "delivered" } else { "accepted" }, provider_id, now(), id],
        )?;
        if let Some(provider_id) = provider_id {
            let events = crate::query_rows(
                &transaction,
                "SELECT type FROM provider_events WHERE email_id = ?1",
                [provider_id],
                |row| row.get::<_, String>(0),
            )?;
            for event in events {
                advance(&transaction, provider_id, &event)?;
            }
        }
        transaction.commit()?;
        drop(connection);
        self.sync_notice_result(id, if delivered { "delivered" } else { "accepted" })?;
        Ok(())
    }

    fn sync_notice_result(&self, job_id: &str, result: &str) -> Result<()> {
        let connection = self.connection()?;
        let receipt = connection
            .query_row(
                "SELECT intent_id, recipient, (SELECT scope FROM jobs WHERE id=notice_receipts.job_id)
             FROM notice_receipts WHERE job_id=?1",
                [job_id],
                |row| {
                    Ok(NoticeReceiptSync {
                        job_id: job_id.to_owned(),
                        result: result.to_owned(),
                        intent_id: row.get(0)?,
                        recipient: row.get(1)?,
                        scope: row.get(2)?,
                    })
                },
            )
            .optional()?;
        drop(connection);
        if let Some(receipt) = receipt {
            self.try_sync_notice_result(&receipt, false)?;
        }
        Ok(())
    }

    fn sync_notice_results(&self, allowed: Option<&str>) -> Result<()> {
        let receipts = self.notice_receipts_to_sync(allowed, now())?;
        for receipt in &receipts {
            self.try_sync_notice_result(receipt, true)?;
        }
        Ok(())
    }

    fn sync_notice_results_for_scope(&self, scope: &str) -> Result<()> {
        loop {
            let receipts = self.notice_receipts_to_sync(Some(scope), i64::MAX)?;
            if receipts.is_empty() {
                return Ok(());
            }
            for receipt in receipts {
                anyhow::ensure!(
                    self.reflect_notice_result(&receipt)?,
                    "Notice receipt {} cannot be confirmed because its app database is unavailable.",
                    receipt.job_id
                );
                self.confirm_notice_result(&receipt.job_id, &receipt.result)?;
            }
        }
    }

    fn notice_receipts_to_sync(&self, scope: Option<&str>, at: i64) -> Result<Vec<NoticeReceiptSync>> {
        let connection = self.read_connection()?;
        let query = "SELECT r.job_id,r.intent_id,r.recipient,j.scope,
                    CASE WHEN r.outcome <> 'queued' THEN 'refused:' || r.outcome
                         WHEN j.error_kind='delivery-uncertain' THEN 'uncertain'
                         WHEN j.state IN ('accepted','delivered','failed') THEN j.state
                         ELSE 'queued' END
             FROM notice_receipts r JOIN jobs j ON j.id=r.job_id
             WHERE r.reflected_result IS NULL AND r.sync_after<=?2 AND (?1 IS NULL OR j.scope=?1)
             ORDER BY r.created_at,r.job_id LIMIT ?3";
        Ok(crate::query_rows(&connection, query, params![scope, at, NOTICE_SYNC_BATCH], |row| {
            Ok(NoticeReceiptSync {
                job_id: row.get(0)?,
                intent_id: row.get(1)?,
                recipient: row.get(2)?,
                scope: row.get(3)?,
                result: row.get(4)?,
            })
        })?)
    }

    fn reflect_notice_result(&self, receipt: &NoticeReceiptSync) -> Result<bool> {
        Ok(crate::notify::record_delivery_result(
            &self.data_root,
            &receipt.scope,
            &receipt.intent_id,
            &receipt.recipient,
            &receipt.result,
        )?
        .is_some())
    }

    fn try_sync_notice_result(&self, receipt: &NoticeReceiptSync, batch: bool) -> Result<()> {
        match self.reflect_notice_result(receipt) {
            Ok(true) => self.confirm_notice_result(&receipt.job_id, &receipt.result),
            Ok(false) => self.defer_notice_result(&receipt.job_id),
            Err(error) => {
                self.defer_notice_result(&receipt.job_id)?;
                if batch {
                    eprintln!("Notice receipt {} for {} is not reflected yet: {error}", receipt.job_id, receipt.scope);
                } else {
                    eprintln!("Notice receipt {} is not reflected in its app yet: {error}", receipt.job_id);
                }
                Ok(())
            }
        }
    }

    fn confirm_notice_result(&self, job_id: &str, result: &str) -> Result<()> {
        self.connection()?.execute(
            "UPDATE notice_receipts SET reflected_result=?1,sync_after=0
             WHERE job_id=?2 AND EXISTS (
               SELECT 1 FROM jobs j WHERE j.id=?2 AND ?1=CASE
                 WHEN j.error_kind='delivery-uncertain' THEN 'uncertain'
                 WHEN j.state IN ('accepted','delivered','failed') THEN j.state
                 ELSE 'queued' END
             )",
            params![result, job_id],
        )?;
        Ok(())
    }

    fn defer_notice_result(&self, job_id: &str) -> Result<()> {
        self.connection()?.execute(
            "UPDATE notice_receipts SET sync_after=?1 WHERE job_id=?2 AND reflected_result IS NULL",
            params![now() + NOTICE_SYNC_RETRY_MS, job_id],
        )?;
        Ok(())
    }

    fn counts(&self) -> Result<Value> {
        let connection = self.connection()?;
        let mut counts = json!({"pending": 0, "accepted": 0, "delivered": 0, "failed": 0});
        let mut notices = counts.clone();
        let mut statement = connection
            .prepare("SELECT state, purpose = 'notify', COUNT(*) FROM jobs GROUP BY state, purpose = 'notify'")?;
        for row in statement
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?, row.get::<_, i64>(2)?)))?
        {
            let (state, notice, count) = row?;
            counts[&state] = json!(counts[&state].as_i64().unwrap_or(0) + count);
            if notice {
                notices[&state] = json!(count);
            }
        }
        let last: Option<(String, i64, String)> = connection
            .query_row(
                "SELECT error_kind, updated_at, purpose FROM jobs WHERE error_kind IS NOT NULL ORDER BY updated_at DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
).optional()?;
        Ok(json!({
            "depth": counts["pending"],
            "jobs": counts,
            "notices": notices,
            "lastFailure": last.map(|(kind, at, purpose)| json!({"kind": kind, "at": at, "purpose": purpose})),
        }))
    }

    pub fn health(&self) -> Value {
        let preflight = self.preflight();
        let queue = self.counts().unwrap_or_else(|_| json!({"depth": null}));
        let mut health = json!({
            "transport": self.transport.name(),
            "sending": preflight.state == "ready",
            "preflight": preflight.state,
            "depth": queue["depth"],
            "lastFailure": queue["lastFailure"],
        });
        if self.local_mailbox().is_some() {
            health["delivery"] = json!("local-mailbox");
            health["warning"] = json!(self.local_mailbox_warning());
        }
        health
    }

    pub fn status(&self) -> Result<Value> {
        let preflight = self.preflight();
        let queue = self.counts()?;
        let mut status = json!({
            "transport": self.transport.name(),
            "from": self.from,
            "sending": preflight.state == "ready",
            "preflight": preflight,
            "queue": queue,
            "limits": self.limits,
            "providerEvents": self.transport.webhook_secret().is_some(),
        });
        if let Some(mailbox) = self.local_mailbox() {
            status["delivery"] = json!("local-mailbox");
            status["warning"] = json!(self.local_mailbox_warning());
            status["mailbox"] = json!(mailbox.display().to_string());
        }
        Ok(status)
    }
}

pub async fn status_tool(state: &AppState, refresh: bool) -> Result<Value> {
    let Some(queue) = state.accounts.queue.clone() else {
        return Ok(json!({
            "transport": null,
            "sending": false,
            "reason": "No mail transport is configured. Set KONAE_MAIL_TRANSPORT to resend, smtp or development.",
        }));
    };
    if refresh {
        queue.run_preflight().await;
    }
    tokio::task::spawn_blocking(move || queue.status()).await?
}

const NOTICE_PAGE: i64 = 50;

pub async fn notices_tool(state: &AppState, deployment: &Deployment, a: &Value) -> Result<Value> {
    let before = crate::row_page::before(a.get("cursor").and_then(Value::as_str))?;
    let path = state
        .accounts
        .queue
        .as_ref()
        .map(|queue| queue.database_path().to_path_buf())
        .unwrap_or_else(|| state.data_root.join(MAIL_DATABASE));
    let scope = format!("deployment:{}", deployment.id);
    tokio::task::spawn_blocking(move || read_notices(&path, &scope, before)).await?
}

fn read_notices(path: &Path, scope: &str, before: i64) -> Result<Value> {
    if !path.is_file() {
        return Ok(json!({"notices": [], "nextCursor": null}));
    }
    let db = crate::installation::database::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(crate::row_page::read(
        &db,
        "SELECT rowid, id, action, state, attempts, error_kind, created_at, updated_at, next_attempt_at
         FROM jobs WHERE scope = ?2 AND purpose = 'notify' AND rowid < ?1 ORDER BY rowid DESC LIMIT ?3",
        before,
        scope,
        NOTICE_PAGE,
        "notices",
        |row| {
            let state: String = row.get(3)?;
            Ok(json!({
                "noticeId": row.get::<_, String>(1)?,
                "action": row.get::<_, Option<String>>(2)?,
                "attempts": row.get::<_, i64>(4)?,
                "errorKind": row.get::<_, Option<String>>(5)?,
                "createdAt": row.get::<_, i64>(6)?,
                "updatedAt": row.get::<_, i64>(7)?,
                "nextAttemptAt": if state == "pending" { Some(row.get::<_, i64>(8)?) } else { None },
                "state": state,
            }))
        },
    )?)
}

fn check_job_budget(
    connection: &Connection,
    schema: &str,
    limits: &Limits,
    scope: &str,
    creator: Option<&str>,
    at: i64,
) -> Result<(), AuthError> {
    let since = at - DAY_MS;
    let count = |filter: &str, value: Option<&str>| -> Result<u32, AuthError> {
        let class = if filter.is_empty() { "" } else { "AND purpose <> 'notify'" };
        let sql = format!("SELECT COUNT(*) FROM {schema}.jobs WHERE created_at > ?1 {class} {filter}");
        match value {
            Some(value) => connection.query_row(&sql, params![since, value], |row| row.get(0)),
            None => connection.query_row(&sql, params![since], |row| row.get(0)),
        }
        .map_err(Into::into)
    };
    if count("", None)? >= limits.installation_per_day {
        return Err(AuthError::MailLimit(
            "This installation has sent its daily allowance of account emails. Try again tomorrow.".into(),
        ));
    }
    if let Some(creator) = creator
        && count("AND creator = ?2", Some(creator))? >= limits.creator_per_day
    {
        return Err(AuthError::MailLimit(
            "The apps of this creator have sent their daily allowance of account emails. Try again tomorrow.".into(),
        ));
    }
    if scope.starts_with("deployment:") && count("AND scope = ?2", Some(scope))? >= limits.app_per_day {
        return Err(AuthError::MailLimit(
            "This app has sent its daily allowance of account emails. Try again tomorrow.".into(),
        ));
    }
    Ok(())
}

fn check_notice_budget(
    connection: &Connection,
    limits: &Limits,
    notice: &Notice<'_>,
    at: i64,
) -> rusqlite::Result<Option<&'static str>> {
    let since = at - DAY_MS;
    let count = |filter: &str, values: &[&str]| -> rusqlite::Result<u32> {
        let sql = format!("SELECT COUNT(*) FROM jobs WHERE created_at > ?1 {filter}");
        match values {
            [] => connection.query_row(&sql, params![since], |row| row.get(0)),
            [one] => connection.query_row(&sql, params![since, one], |row| row.get(0)),
            [one, two, ..] => connection.query_row(&sql, params![since, one, two], |row| row.get(0)),
        }
    };
    if count("", &[])? >= limits.installation_per_day {
        return Ok(Some("installation-limit"));
    }
    if count("AND purpose = 'notify' AND creator = ?2", &[notice.creator])? >= limits.notify_owner_per_day {
        return Ok(Some("creator-limit"));
    }
    if count("AND purpose = 'notify' AND scope = ?2", &[notice.scope])? >= limits.notify_app_per_day {
        return Ok(Some("app-limit"));
    }
    if count("AND purpose = 'notify' AND scope = ?2 AND recipient = ?3", &[notice.scope, notice.recipient])?
        >= limits.notify_recipient_per_day
    {
        return Ok(Some("recipient-limit"));
    }
    Ok(None)
}

fn advance(connection: &Connection, provider_id: &str, event: &str) -> rusqlite::Result<usize> {
    let (state, kind) = match event {
        "email.sent" => ("accepted", None),
        "email.delivered" => ("delivered", None),
        "email.bounced" => ("failed", Some("bounced")),
        "email.failed" => ("failed", Some("provider-failed")),
        "email.suppressed" => ("failed", Some("suppressed")),
        _ => return Ok(0),
    };
    let rank = |state: &str| match state {
        "accepted" => 1,
        _ => 2,
    };
    connection.execute(
        "UPDATE jobs SET state = ?1, error_kind = COALESCE(?2, error_kind), link_nonce = NULL, link_sealed = NULL,
           updated_at = ?3
         WHERE provider_id = ?4
           AND (CASE state WHEN 'pending' THEN 0 WHEN 'accepted' THEN 1 ELSE 2 END) < ?5",
        params![state, kind, now(), provider_id, rank(state)],
    )
}

fn jobs_table(name: &str) -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS {name} (
           id TEXT PRIMARY KEY,
           purpose TEXT NOT NULL CHECK (purpose IN ('verification', 'invitation', 'recovery', 'notify')),
           recipient TEXT NOT NULL,
           scope TEXT NOT NULL,
           creator TEXT,
           app_name TEXT NOT NULL,
           token_hash TEXT NOT NULL,
           link_nonce BLOB,
           link_sealed BLOB,
           link_expires_at INTEGER NOT NULL,
           state TEXT NOT NULL CHECK (state IN ('pending', 'accepted', 'delivered', 'failed')),
           attempts INTEGER NOT NULL DEFAULT 0,
           next_attempt_at INTEGER NOT NULL,
           leased_until INTEGER,
           provider_id TEXT UNIQUE,
           error_kind TEXT,
           created_at INTEGER NOT NULL,
           updated_at INTEGER NOT NULL,
           inviter TEXT,
           action TEXT
         );"
    )
}

const JOB_INDEXES: &str = "CREATE INDEX IF NOT EXISTS jobs_due ON jobs(state, next_attempt_at);
     CREATE INDEX IF NOT EXISTS jobs_notice_leases ON jobs(state, leased_until)
       WHERE state='pending' AND purpose='notify' AND leased_until IS NOT NULL;
     CREATE INDEX IF NOT EXISTS jobs_created ON jobs(created_at);
     CREATE INDEX IF NOT EXISTS jobs_recipient ON jobs(scope, recipient, purpose, state);";

pub fn install(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch("PRAGMA journal_mode = WAL;")?;
    connection.execute_batch(&jobs_table("jobs"))?;
    connection.execute_batch(JOB_INDEXES)?;
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS notice_receipts (
           intent_id TEXT NOT NULL,
           recipient TEXT NOT NULL,
           job_id TEXT,
           account_id TEXT,
           outcome TEXT NOT NULL,
           created_at INTEGER NOT NULL,
           reflected_result TEXT,
           sync_after INTEGER NOT NULL DEFAULT 0,
           PRIMARY KEY (intent_id, recipient)) WITHOUT ROWID;
         CREATE UNIQUE INDEX IF NOT EXISTS notice_receipts_job ON notice_receipts(job_id) WHERE job_id IS NOT NULL;",
    )?;
    for (column, definition) in [("reflected_result", "TEXT"), ("sync_after", "INTEGER NOT NULL DEFAULT 0")] {
        if !crate::table_has_column(connection, "notice_receipts", column)? {
            connection.execute(&format!("ALTER TABLE notice_receipts ADD COLUMN {column} {definition}"), [])?;
        }
    }
    connection.execute_batch(
        "CREATE INDEX IF NOT EXISTS notice_receipts_reflection
           ON notice_receipts(sync_after,created_at,job_id) WHERE reflected_result IS NULL;",
    )?;
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS requests (
           dimension TEXT NOT NULL,
           key TEXT NOT NULL,
           at INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS requests_window ON requests(dimension, key, at);
         CREATE TABLE IF NOT EXISTS provider_events (
           id TEXT PRIMARY KEY,
           type TEXT NOT NULL,
           email_id TEXT,
           received_at INTEGER NOT NULL);
         CREATE INDEX IF NOT EXISTS provider_events_email ON provider_events(email_id);",
    )?;
    if !crate::table_has_column(connection, "jobs", "inviter")? {
        connection.execute("ALTER TABLE jobs ADD COLUMN inviter TEXT", [])?;
    }
    let definition: String =
        connection
            .query_row("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'jobs'", [], |row| row.get(0))?;
    if !definition.contains("'notify'") {
        let has_action = crate::table_has_column(connection, "jobs", "action")?;
        let columns =
            "id, purpose, recipient, scope, creator, app_name, token_hash, link_nonce, link_sealed, link_expires_at,
             state, attempts, next_attempt_at, leased_until, provider_id, error_kind, created_at, updated_at, inviter";
        let transaction = connection.unchecked_transaction()?;
        transaction.execute_batch(&format!(
            "{}
             INSERT INTO jobs_next ({columns}, action) SELECT {columns}, {} FROM jobs;
             DROP TABLE jobs;
             ALTER TABLE jobs_next RENAME TO jobs;
             {JOB_INDEXES}",
            jobs_table("jobs_next"),
            if has_action { "action" } else { "NULL" },
        ))?;
        transaction.commit()?;
    }
    connection.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS notice_receipt_invalidate_reflection
           AFTER UPDATE OF state,error_kind ON jobs
           WHEN OLD.state <> NEW.state OR OLD.error_kind IS NOT NEW.error_kind
           BEGIN UPDATE notice_receipts SET reflected_result=NULL,sync_after=0 WHERE job_id=NEW.id;
           END;",
    )?;
    Ok(())
}

fn notice_outcome(value: &str) -> NoticeOutcome {
    if value == "queued" {
        return NoticeOutcome::Queued;
    }
    let kind = match value {
        "installation-limit" => "installation-limit",
        "creator-limit" => "creator-limit",
        "app-limit" => "app-limit",
        "recipient-limit" => "recipient-limit",
        "owner-has-no-email" => "owner-has-no-email",
        "no-account" => "no-account",
        "unverified-email" => "unverified-email",
        "not-a-verified-account" => "not-a-verified-account",
        "recipient-cap" => "recipient-cap",
        _ => "storage-error",
    };
    NoticeOutcome::Refused(kind)
}

struct JobOutbox<'a> {
    queue: &'a MailQueue,
    scope: &'a str,
    creator: Option<&'a str>,
    app_name: &'a str,
    inviter: Option<&'a str>,
    page: &'a str,
}

impl ChallengeOutbox for JobOutbox<'_> {
    fn database(&self) -> &Path {
        &self.queue.path
    }

    fn record(&self, transaction: &Connection, challenge: &IssuedChallenge, token_hash: &str) -> Result<(), AuthError> {
        if challenge.scope != self.scope {
            return Err(AuthError::InvalidChallenge);
        }
        let at = now();
        let attached: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_database_list WHERE name='outbox')",
            [],
            |row| row.get(0),
        )?;
        let schema = if attached { "outbox" } else { "main" };
        check_job_budget(transaction, schema, &self.queue.limits, self.scope, self.creator, at)?;
        transaction.execute(
            &format!(
                "UPDATE {schema}.jobs SET state = 'failed', error_kind = 'superseded', link_nonce = NULL,
                   link_sealed = NULL, leased_until = NULL, updated_at = ?1
                 WHERE scope = ?2 AND recipient = ?3 AND purpose = ?4 AND state = 'pending'"
            ),
            params![at, self.scope, challenge.email, challenge.purpose.as_str()],
        )?;
        let id = Uuid::new_v4().to_string();
        let link = format!("{}#{}={}", self.page, challenge.purpose.as_str(), challenge.token);
        let (nonce, sealed) = self.queue.key.seal(&id, &link)?;
        transaction.execute(
            &format!(
                "INSERT INTO {schema}.jobs (id, purpose, recipient, scope, creator, app_name, token_hash, link_nonce,
                   link_sealed, link_expires_at, state, attempts, next_attempt_at, created_at, updated_at, inviter)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 0, ?11, ?11, ?11, ?12)"
            ),
            params![
                id,
                challenge.purpose.as_str(),
                challenge.email,
                self.scope,
                self.creator,
                self.app_name,
                token_hash,
                nonce,
                sealed,
                challenge.expires_at,
                at,
                self.inviter,
            ],
        )?;
        Ok(())
    }
}

fn wait_before_next_pass(
    next_due: Option<i64>,
    pass_began_at: i64,
    at: i64,
    interval: Duration,
    other_processes_queue_mail: bool,
) -> Option<Duration> {
    let until_due = next_due.map(|due| {
        if due <= pass_began_at {
            interval
        } else {
            Duration::from_millis(due.saturating_sub(at).max(0) as u64).min(WALL_CLOCK_RECHECK)
        }
    });
    if other_processes_queue_mail { Some(until_due.map_or(interval, |wait| wait.min(interval))) } else { until_due }
}

pub fn spawn_worker(queue: Arc<MailQueue>, _copies: Arc<crate::copies::CopyStatus>, state: crate::AppState) {
    let other_processes_queue_mail = state.execution_mode.is_test();
    tokio::spawn(async move {
        queue.check_sender().await;
        loop {
            let pass_began_at = now();
            if queue.preflight().retry_at().is_some_and(|at| at <= pass_began_at) {
                queue.check_sender().await;
            }
            let pass = queue.run_due(&state, pass_began_at).await;
            let timed_wait = match pass.and_then(|_| queue.next_due_at()) {
                Ok(next_due) => {
                    wait_before_next_pass(next_due, pass_began_at, now(), queue.interval, other_processes_queue_mail)
                }
                Err(error) => {
                    eprintln!("Email worker pass failed: {error}");
                    Some(queue.interval)
                }
            };
            match timed_wait {
                Some(wait) => tokio::select! {
                    _ = queue.wake.notified() => {}
                    _ = tokio::time::sleep(wait) => {}
                },
                None => queue.wake.notified().await,
            }
        }
    });
}

pub(super) fn retire_inflight_after_recovery(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    if crate::table_exists(tx, "jobs")? {
        tx.execute(
            "UPDATE jobs SET state='failed', error_kind='delivery-uncertain', link_nonce=NULL,
                link_sealed=NULL, leased_until=NULL WHERE state='pending' AND leased_until IS NOT NULL",
            [],
        )?;
    }
    Ok(())
}

pub fn end_pending_after_restore(path: &Path) -> Result<usize> {
    end_pending(path, "restored", None)
}

pub fn end_pending_for_local_reset(path: &Path, app_id: &str) -> Result<usize> {
    if !path.exists() {
        return Ok(0);
    }
    end_pending(path, "local-reset", Some(&auth::deployment_scope(app_id)))
}

fn end_pending(path: &Path, error_kind: &str, scope: Option<&str>) -> Result<usize> {
    let connection = crate::installation::database::open_path(path)?;
    if !crate::exact_table_exists(&connection, "jobs")? {
        return Ok(0);
    }
    let selected = if scope.is_some() { "scope = ?3" } else { "?3 IS NULL" };
    Ok(connection.execute(
        &format!(
            "UPDATE jobs SET state = 'failed', error_kind = ?1, link_nonce = NULL, link_sealed = NULL,
           leased_until = NULL, updated_at = ?2
         WHERE state = 'pending' AND {selected}"
        ),
        params![error_kind, now(), scope],
    )?)
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/_konae/mail/resend-events", post(resend_events))
}

pub fn verify_svix(secret: &[u8], id: &str, timestamp: &str, signatures: &str, body: &[u8], now_seconds: i64) -> bool {
    let Ok(sent) = timestamp.parse::<i64>() else {
        return false;
    };
    now_seconds.abs_diff(sent) <= WEBHOOK_TOLERANCE_SECONDS as u64
        && !id.is_empty()
        && crate::provider::svix_matches(secret, id, timestamp, body, crate::provider::svix_tags(signatures))
}

async fn resend_events(State(state): State<AppState>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let Some(queue) = state.accounts.queue.clone() else {
        return error(StatusCode::NOT_FOUND, "This installation does not take email events.");
    };
    let Some(secret) = queue.transport.webhook_secret() else {
        return error(StatusCode::NOT_FOUND, "This installation does not take email events.");
    };
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or("");
    let id = header("svix-id").to_owned();
    if !verify_svix(secret, &id, header("svix-timestamp"), header("svix-signature"), &body, now() / 1000) {
        return error(StatusCode::UNAUTHORIZED, "Email event signature rejected.");
    }
    let event: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error(StatusCode::BAD_REQUEST, "Email event is not JSON."),
    };
    let kind = event["type"].as_str().unwrap_or("").to_owned();
    let email_id = event["data"]["email_id"].as_str().map(str::to_owned);
    let result = tokio::task::spawn_blocking(move || -> Result<bool> {
        queue.write_queue(|transaction| {
            let inserted = transaction.execute(
                "INSERT INTO provider_events(id, type, email_id, received_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(id) DO NOTHING",
                params![id, kind, email_id, now()],
            )?;
            if inserted == 1 && let Some(email_id) = &email_id {
                advance(transaction, email_id, &kind)?;
            }
            Ok(inserted == 1)
        })
    }).await;
    match result {
        Ok(Ok(fresh)) => Json(json!({"ok": true, "duplicate": !fresh})).into_response(),
        _ => error(StatusCode::INTERNAL_SERVER_ERROR, "Email event could not be stored."),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn queue_migration_checks_the_original_key_without_rewriting_ciphertext() {
        let db = Connection::open_in_memory().unwrap();
        super::install(&db).unwrap();
        let key = super::LinkKey::derive("mail-key-for-migration-checks-0123456789");
        let (nonce, sealed) = key.seal("job-old", "https://app.invalid/verify?token=private").unwrap();
        db.execute("INSERT INTO jobs(id,purpose,recipient,scope,app_name,token_hash,link_nonce,link_sealed,link_expires_at,state,next_attempt_at,created_at,updated_at)
            VALUES ('job-old','verification','user@example.invalid','deployment:app','App','hash',?1,?2,999999,'pending',1,1,1)", params![nonce,sealed]).unwrap();
        let original: (Vec<u8>, Vec<u8>) = db
            .query_row("SELECT link_nonce,link_sealed FROM jobs WHERE id='job-old'", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert!(super::validate_migration_key(&db, "different-mail-key-that-is-not-original").is_err());
        super::validate_migration_key(&db, "mail-key-for-migration-checks-0123456789").unwrap();
        let after: (Vec<u8>, Vec<u8>) = db
            .query_row("SELECT link_nonce,link_sealed FROM jobs WHERE id='job-old'", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(after, original, "preflight validates the queued ciphertext without rewriting it");
    }

    #[test]
    fn test_mode_selects_local_mail_without_reading_sender_settings() {
        let root = std::env::temp_dir().join(format!("konae-mail-test-policy-{}", uuid::Uuid::new_v4()));
        let (transport, from) = super::transport_from_env(&root, true).unwrap().unwrap();
        assert_eq!(transport.name(), "development");
        assert_eq!(from, "Konae <konae@localhost>");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn an_old_mail_limit_name_is_refused_with_the_new_one() {
        unsafe { std::env::set_var("KONAE_MAIL_LIMIT_CREATOR_PER_DAY", "5") };
        let message = super::Limits::from_env().unwrap_err().to_string();
        unsafe { std::env::remove_var("KONAE_MAIL_LIMIT_CREATOR_PER_DAY") };
        assert_eq!(
            message,
            "KONAE_MAIL_LIMIT_CREATOR_PER_DAY is now KONAE_MAIL_LIMIT_OWNER_PER_DAY. Set KONAE_MAIL_LIMIT_OWNER_PER_DAY to the same value and remove KONAE_MAIL_LIMIT_CREATOR_PER_DAY."
        );
    }

    use super::*;
    use ring::hmac;
    use std::{
        collections::VecDeque,
        net::Ipv4Addr,
        sync::atomic::{AtomicU16, Ordering},
    };

    const SECRET: &str = "a mail secret that is long enough for tests";
    const CLIENT: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7));

    struct Scripted {
        sent: SyncMutex<Vec<OutgoingEmail>>,
        outcomes: SyncMutex<VecDeque<SendOutcome>>,
        preflight: SyncMutex<PreflightResult>,
    }

    impl Scripted {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                sent: SyncMutex::new(Vec::new()),
                outcomes: SyncMutex::new(VecDeque::new()),
                preflight: SyncMutex::new(PreflightResult::Ready),
            })
        }
        fn then(&self, outcome: SendOutcome) {
            self.outcomes.lock().unwrap().push_back(outcome);
        }
        fn sent(&self) -> Vec<OutgoingEmail> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl Transport for Scripted {
        fn name(&self) -> &'static str {
            "scripted"
        }
        fn send<'a>(&'a self, email: &'a OutgoingEmail) -> BoxFuture<'a, SendOutcome> {
            Box::pin(async move {
                let outcome = self.outcomes.lock().unwrap().pop_front().unwrap_or(SendOutcome::Accepted {
                    provider_id: Some(format!("provider-{}", email.id)),
                    delivered: false,
                });
                if matches!(outcome, SendOutcome::Accepted { .. }) {
                    self.sent.lock().unwrap().push(email.clone());
                }
                outcome
            })
        }
        fn preflight<'a>(&'a self, _sender: &'a str) -> BoxFuture<'a, PreflightResult> {
            Box::pin(async move { self.preflight.lock().unwrap().clone() })
        }
        fn webhook_secret(&self) -> Option<&[u8]> {
            Some(b"webhook test secret")
        }
    }

    struct ScriptedAs {
        inner: Arc<Scripted>,
        name: &'static str,
    }

    impl Transport for ScriptedAs {
        fn name(&self) -> &'static str {
            self.name
        }
        fn send<'a>(&'a self, email: &'a OutgoingEmail) -> BoxFuture<'a, SendOutcome> {
            self.inner.send(email)
        }
        fn preflight<'a>(&'a self, sender: &'a str) -> BoxFuture<'a, PreflightResult> {
            self.inner.preflight(sender)
        }
    }

    fn scripted_as(inner: Arc<Scripted>, name: &'static str) -> Arc<dyn Transport> {
        Arc::new(ScriptedAs { inner, name })
    }

    struct Fixture {
        state: AppState,
        root: PathBuf,
        app: Deployment,
        other: Deployment,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn deployment(host: &str, project: &str) -> Deployment {
        Deployment {
            id: Uuid::new_v4().to_string(),
            project_id: project.into(),
            project_name: "Tasks <b>& co</b>".into(),
            slug: "app".into(),
            url: format!("http://{host}"),
            created_at: now_ms(),
            released_at: 0,
            source_digest: None,
            manifest: json!({"visibility": "public"}),
            hostname: host.into(),
            actions: "{}".into(),
            artifact_version: "v1".into(),
            signup_policy: SignupPolicy::default(),
            sign_in_methods: default_sign_in_methods(),
            contact_email: Some("owner@example.test".into()),
            modules: crate::modules::auth_enabled_defaults(),
            released_schema: String::new(),
            server: None,
        }
    }

    const SHORT_INTERVAL: Duration = Duration::from_millis(50);
    const LONG_INTERVAL: Duration = Duration::from_secs(3600);

    fn queue_in(root: &Path, transport: Arc<dyn Transport>, limits: Limits) -> Arc<MailQueue> {
        queue_with_interval(root, transport, limits, SHORT_INTERVAL)
    }

    fn queue_with_interval(
        root: &Path,
        transport: Arc<dyn Transport>,
        limits: Limits,
        interval: Duration,
    ) -> Arc<MailQueue> {
        Arc::new(
            MailQueue::open(root, transport, "Konae <no-reply@mail.example.test>", SECRET, limits, interval).unwrap(),
        )
    }

    async fn fixture_with(transport: Arc<dyn Transport>, limits: Limits) -> Fixture {
        let root = std::env::temp_dir().join(format!("konae-mail-{}", Uuid::new_v4()));
        let app = deployment("tasks.localhost", "project-a");
        let other = deployment("notes.localhost", "project-b");
        let mut deployments = crate::deployments::LiveDeployments::default();
        for item in [&app, &other] {
            std::fs::create_dir_all(crate::layout::data(&root, &item.id)).unwrap();
            deployments.insert(item.hostname.clone(), item.clone());
        }
        // The test installation counts both apps under one allowance.
        let queue = queue_in(&root, transport, limits);
        queue.run_preflight().await;
        let state = AppState {
            deployments: Arc::new(RwLock::new(deployments)),
            accounts: accounts::AccountSettings {
                verification: auth::Verification::Required,
                mail: None,
                queue: Some(queue),
                google: Arc::new(crate::google::Google::real()),
            },
            ..AppState::for_test(&root)
        };
        Fixture { state, root, app, other }
    }

    async fn fixture(transport: Arc<dyn Transport>) -> Fixture {
        fixture_with(transport, Limits::default()).await
    }

    type JobRow = (String, String, i64, Option<String>, Option<String>, bool);

    impl Fixture {
        fn start_worker(&mut self, transport: Arc<dyn Transport>, interval: Duration) {
            let worker = queue_with_interval(&self.root, transport, Limits::default(), interval);
            self.state.accounts.queue = Some(worker.clone());
            spawn_worker(worker, Default::default(), self.state.clone());
        }

        async fn start_idle_worker(&mut self, transport: Arc<dyn Transport>, interval: Duration) {
            self.signup(&self.app, "first@example.test").await.unwrap();
            self.start_worker(transport, interval);
            wait_until(|| self.jobs()[0].1 == "accepted").await;
        }

        fn queue(&self) -> Arc<MailQueue> {
            self.state.accounts.queue.clone().unwrap()
        }
        async fn signup(&self, app: &Deployment, email: &str) -> Result<(), AuthError> {
            accounts::signup_app(&self.state, app, email, CLIENT).await
        }
        fn db(&self) -> Connection {
            Connection::open(self.root.join(MAIL_DATABASE)).unwrap()
        }
        fn jobs(&self) -> Vec<JobRow> {
            let db = self.db();
            let mut statement = db
.prepare("SELECT id, state, attempts, provider_id, error_kind, link_sealed IS NOT NULL FROM jobs ORDER BY created_at, rowid").unwrap();
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        }
        fn challenges(&self, app: &Deployment) -> i64 {
            Connection::open(crate::layout::identity(&self.root, &app.id))
                .unwrap()
                .query_row("SELECT COUNT(*) FROM account_challenges", [], |row| row.get(0))
                .unwrap()
        }
        fn account_state(&self, app: &Deployment, email: &str) -> Option<String> {
            Connection::open(crate::layout::identity(&self.root, &app.id))
                .unwrap()
                .query_row("SELECT state FROM app_users WHERE email = ?1", [email], |row| row.get(0))
                .optional()
                .unwrap()
        }
        /// Makes every pending job due now.
        fn due_now(&self) {
            self.db().execute("UPDATE jobs SET next_attempt_at = 0 WHERE state = 'pending'", []).unwrap();
        }
    }

    fn token_of(email: &OutgoingEmail) -> String {
        email.account.as_ref().unwrap().link.split_once('=').unwrap().1.to_owned()
    }

    #[tokio::test]
    async fn a_signup_queues_one_sealed_job_and_the_worker_sends_it() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        let jobs = fixture.jobs();
        assert_eq!(jobs.len(), 1);
        assert_eq!((jobs[0].1.as_str(), jobs[0].5), ("pending", true));
        // The link is sealed at rest: no stored column holds the token.
        let raw: Vec<u8> = fixture.db().query_row("SELECT link_sealed FROM jobs", [], |row| row.get(0)).unwrap();
        assert_eq!(fixture.challenges(&fixture.app), 1);

        assert_eq!(fixture.queue().run_once().await.unwrap(), 1);
        let sent = transport.sent();
        assert_eq!(sent.len(), 1);
        let token = token_of(&sent[0]);
        assert!(!raw.windows(token.len()).any(|window| window == token.as_bytes()), "the token is not stored in clear");
        assert!(
            sent[0].account.as_ref().unwrap().link.starts_with("http://tasks.localhost/_konae/account#verification=")
        );
        assert_eq!(sent[0].id, jobs[0].0, "the job ID is the idempotency key");
        assert_eq!(sent[0].subject, "Confirm your email for Tasks <b>& co</b>");
        assert!(sent[0].html.contains("Tasks &lt;b&gt;&amp; co&lt;/b&gt;") && !sent[0].html.contains("<b>"));
        let jobs = fixture.jobs();
        assert_eq!(
            (jobs[0].1.as_str(), jobs[0].3.clone(), jobs[0].5),
            ("accepted", Some(format!("provider-{}", jobs[0].0)), false)
        );
        // The link from the email verifies the account.
        let session = accounts::complete_app(
            &fixture.state,
            &fixture.app,
            Purpose::Verification,
            &token,
            "correct horse battery",
        )
        .await;
        assert!(session.is_ok());
        assert_eq!(fixture.queue().run_once().await.unwrap(), 0, "an accepted job is not sent again");
    }

    #[tokio::test]
    async fn a_failed_delivery_record_does_not_block_later_copies() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        fixture.db().execute_batch(
            "CREATE TRIGGER refuse_accepted BEFORE UPDATE OF state ON jobs WHEN NEW.state='accepted' BEGIN SELECT RAISE(ABORT, 'storage unavailable'); END;",
        ).unwrap();

        assert!(fixture.queue().run_once().await.is_err());
        assert_eq!(transport.sent().len(), 1);
        assert_eq!(fixture.jobs()[0].1, "pending");
        crate::copies::operation::check(&fixture.root).unwrap();
    }

    #[tokio::test]
    async fn the_worker_leaves_protected_app_mail_queued() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        fixture.due_now();
        let allowed = auth::deployment_scope(&fixture.other.id);
        let mut remaining = BATCH;
        assert_eq!(fixture.queue().run_scope(Some(&allowed), &mut remaining).await.unwrap(), 0);
        assert!(transport.sent().is_empty());
        assert_eq!(fixture.jobs()[0].1, "pending");

        assert_eq!(fixture.queue().run_once().await.unwrap(), 1);
        assert_eq!(transport.sent().len(), 1);
    }

    /// Delivery J: a paused app sends no email. Its job waits uncounted and
    /// leaves once the pause ends.
    #[tokio::test]
    async fn a_paused_apps_job_waits_and_leaves_when_the_pause_ends() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        fixture.signup(&fixture.other, "person@example.test").await.unwrap();
        crate::maintenance::pause_for_test(&fixture.root, &fixture.app.id, true);
        assert_eq!(fixture.queue().run_once().await.unwrap(), 1, "only the other app's job leaves");
        assert_eq!(transport.sent()[0].scope, format!("deployment:{}", fixture.other.id));
        let attempts: i64 = fixture
            .db()
            .query_row(
                "SELECT attempts FROM jobs WHERE scope = ?1",
                [format!("deployment:{}", fixture.app.id)],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(attempts, 0, "a held job keeps its attempts");
        crate::maintenance::pause_for_test(&fixture.root, &fixture.app.id, false);
        fixture.due_now();
        assert_eq!(fixture.queue().run_once().await.unwrap(), 1);
        assert_eq!(transport.sent().len(), 2);
    }

    #[tokio::test]
    async fn a_refused_outbox_rolls_back_the_challenge() {
        let transport = Scripted::new();
        let limits = Limits { installation_per_day: 1, ..Limits::default() };
        let fixture = fixture_with(transport, limits).await;
        fixture.signup(&fixture.app, "first@example.test").await.unwrap();
        // Past the admission check, the outbox rechecks the budget inside the
        // identity transaction; its refusal leaves no account and no challenge.
        let queue = fixture.queue();
        let auth = accounts::app_store(&fixture.state, &fixture.app).unwrap();
        let scope = auth::deployment_scope(&fixture.app.id);
        let outbox = queue.outbox(&scope, Some("group-1"), "Tasks", None, "http://tasks.localhost/_konae/account");
        let refused = auth.request_signup_with("second@example.test", Some(&outbox), |_, _| Ok(()));
        assert!(matches!(refused, Err(AuthError::MailLimit(_))));
        assert_eq!(fixture.account_state(&fixture.app, "second@example.test"), None);
        assert_eq!(fixture.challenges(&fixture.app), 1);
        assert_eq!(fixture.jobs().len(), 1);
    }

    #[tokio::test]
    async fn a_resend_supersedes_the_earlier_job_and_an_expired_link_is_not_sent() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        let jobs = fixture.jobs();
        assert_eq!((jobs[0].1.as_str(), jobs[0].4.as_deref(), jobs[0].5), ("failed", Some("superseded"), false));
        assert_eq!(jobs[1].1, "pending");
        fixture.queue().run_once().await.unwrap();
        assert_eq!(transport.sent().len(), 1, "only the newest link is mailed");

        fixture.signup(&fixture.other, "late@example.test").await.unwrap();
        fixture.db().execute("UPDATE jobs SET link_expires_at = 1 WHERE state = 'pending'", []).unwrap();
        fixture.queue().run_once().await.unwrap();
        assert_eq!(transport.sent().len(), 1);
        assert_eq!(fixture.jobs()[2].4.as_deref(), Some("link-expired"));
    }

    #[tokio::test]
    async fn a_job_whose_challenge_is_gone_is_not_sent() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        accounts::app_store(&fixture.state, &fixture.app).unwrap().suspend("person@example.test").unwrap();
        fixture.db().execute("UPDATE jobs SET created_at = created_at - ?1", [COMMIT_GRACE_MS + 1]).unwrap();
        fixture.queue().run_once().await.unwrap();
        assert!(transport.sent().is_empty());
        assert_eq!(fixture.jobs()[0].4.as_deref(), Some("superseded"));
    }

    #[tokio::test]
    async fn a_provider_outage_keeps_the_job_and_retries_with_backoff() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        transport.then(SendOutcome::Retry("Resend 503 service_unavailable".into()));
        fixture.queue().run_once().await.unwrap();
        let (_, state, attempts, _, kind, sealed) = fixture.jobs()[0].clone();
        assert_eq!(
            (state.as_str(), attempts, kind.as_deref(), sealed),
            ("pending", 1, Some("provider-unavailable"), true)
        );
        let next: i64 = fixture.db().query_row("SELECT next_attempt_at FROM jobs", [], |row| row.get(0)).unwrap();
        assert!(next > now() + FIRST_BACKOFF_MS - 5_000, "the retry waits");
        assert_eq!(fixture.queue().run_once().await.unwrap(), 0, "not before its time");
        assert_eq!(
            fixture.account_state(&fixture.app, "person@example.test").as_deref(),
            Some("pending"),
            "no one is activated"
        );
        fixture.due_now();
        assert_eq!(fixture.queue().run_once().await.unwrap(), 1);
        assert_eq!(fixture.jobs()[0].1, "accepted");

        fixture.signup(&fixture.other, "second@example.test").await.unwrap();
        for _ in 0..MAX_ATTEMPTS {
            transport.then(SendOutcome::Retry("Resend 500 application_error".into()));
            fixture.due_now();
            fixture.queue().run_once().await.unwrap();
        }
        let last = fixture.jobs()[1].clone();
        assert_eq!(
            (last.1.as_str(), last.2, last.4.as_deref(), last.5),
            ("failed", MAX_ATTEMPTS, Some("provider-unavailable"), false)
        );
        let health = fixture.queue().health();
        assert_eq!(health["lastFailure"]["kind"], "provider-unavailable");
        assert!(!health.to_string().contains("example.test"), "health names no address: {health}");
    }

    #[tokio::test]
    async fn an_unverified_sender_stops_sending_and_enqueues_nothing() {
        let transport = Scripted::new();
        *transport.preflight.lock().unwrap() =
            PreflightResult::Refused("The sender domain mail.example.test is pending in Resend.".into());
        let fixture = fixture(transport.clone()).await;
        let refused = fixture.signup(&fixture.app, "person@example.test").await;
        assert!(matches!(refused, Err(AuthError::MailBlocked(_))), "{refused:?}");
        assert!(fixture.jobs().is_empty());
        assert_eq!(fixture.challenges(&fixture.app), 0);
        let recover = accounts::recover_app(&fixture.state, &fixture.app, "person@example.test", CLIENT).await;
        assert!(matches!(recover, Err(AuthError::MailBlocked(_))));
        let status = status_tool(&fixture.state, false).await.unwrap();
        assert_eq!(status["sending"], false);
        assert_eq!(status["preflight"]["state"], "refused");
        assert!(status["preflight"]["reason"].as_str().unwrap().contains("pending in Resend"));

        *transport.preflight.lock().unwrap() = PreflightResult::Ready;
        assert_eq!(status_tool(&fixture.state, true).await.unwrap()["sending"], true);
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();

        transport.then(SendOutcome::SenderRefused("Resend refused the sender".into()));
        fixture.queue().run_once().await.unwrap();
        let job = fixture.jobs()[0].clone();
        assert_eq!((job.1.as_str(), job.2, job.4.as_deref()), ("pending", 0, Some("sender-refused")));
        assert_eq!(fixture.queue().preflight().state, "refused");
        assert_eq!(fixture.queue().run_once().await.unwrap(), 0);
        assert!(matches!(fixture.signup(&fixture.other, "new@example.test").await, Err(AuthError::MailBlocked(_))));
    }

    #[tokio::test]
    async fn the_recipient_limits_refuse_visibly_and_the_same_for_unknown_addresses() {
        let transport = Scripted::new();
        let fixture = fixture(transport).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        fixture.signup(&fixture.other, "person@example.test").await.unwrap();
        accounts::recover_app(&fixture.state, &fixture.app, "person@example.test", CLIENT).await.unwrap();
        let jobs = fixture.jobs().len();
        let refused = fixture.signup(&fixture.app, "Person@Example.test").await;
        assert!(
            matches!(&refused, Err(AuthError::MailLimit(message)) if message.contains("this address")),
            "{refused:?}"
        );
        assert_eq!(fixture.jobs().len(), jobs, "a refusal enqueues nothing");
        for _ in 0..3 {
            accounts::recover_app(&fixture.state, &fixture.app, "nobody@example.test", CLIENT).await.unwrap();
        }
        let unknown = accounts::recover_app(&fixture.state, &fixture.app, "nobody@example.test", CLIENT).await;
        assert!(matches!(unknown, Err(AuthError::MailLimit(_))));
        assert_eq!(fixture.jobs().len(), jobs);
    }

    #[tokio::test]
    async fn the_daily_recipient_creator_app_installation_and_client_limits_refuse() {
        async fn refused_at(limits: Limits, emails: &[&str], on_other: bool) -> (usize, String) {
            let fixture = fixture_with(Scripted::new(), limits).await;
            for (index, email) in emails.iter().enumerate() {
                let app = if on_other && index % 2 == 1 { &fixture.other } else { &fixture.app };
                if let Err(error_value) = fixture.signup(app, email).await {
                    let jobs = fixture.jobs().len();
                    assert_eq!(jobs, index, "nothing was enqueued for the refused request");
                    return (index, error_value.to_string());
                }
                fixture.db().execute("UPDATE requests SET at = at - 61000", []).unwrap();
            }
            panic!("no limit refused");
        }
        let distinct = ["a@example.test", "b@example.test", "c@example.test", "d@example.test"];
        let base = Limits { recipient_per_minute: 100, ..Limits::default() };
        let (at, message) =
            refused_at(Limits { recipient_per_day: 2, ..base.clone() }, &["same@example.test"; 4], false).await;
        assert_eq!(at, 2);
        assert!(message.contains("today"), "{message}");
        let (at, message) = refused_at(Limits { app_per_day: 2, ..base.clone() }, &distinct, false).await;
        assert_eq!(at, 2);
        assert!(message.contains("This app"), "{message}");
        let (at, message) = refused_at(Limits { creator_per_day: 3, ..base.clone() }, &distinct, true).await;
        assert_eq!(at, 3);
        assert!(message.contains("creator"), "{message}");
        let (at, message) = refused_at(Limits { installation_per_day: 2, ..base.clone() }, &distinct, true).await;
        assert_eq!(at, 2);
        assert!(message.contains("installation"), "{message}");
        let (at, message) = refused_at(Limits { client_per_hour: 3, ..base.clone() }, &distinct, true).await;
        assert_eq!(at, 3);
        assert!(message.contains("network"), "{message}");
    }

    #[tokio::test]
    async fn requests_on_one_app_do_not_use_up_an_address_on_another_and_a_64_is_one_client() {
        let fixture = fixture_with(Scripted::new(), Limits { recipient_per_minute: 100, ..Limits::default() }).await;
        for _ in 0..10 {
            accounts::recover_app(&fixture.state, &fixture.app, "victim@example.test", CLIENT).await.unwrap();
            fixture.db().execute("UPDATE requests SET at = at - 61000", []).unwrap();
        }
        let blocked = accounts::recover_app(&fixture.state, &fixture.app, "victim@example.test", CLIENT).await;
        assert!(matches!(&blocked, Err(AuthError::MailLimit(message)) if message.contains("today")), "{blocked:?}");
        fixture.signup(&fixture.other, "victim@example.test").await.unwrap();
        assert_eq!(fixture.jobs().len(), 1);

        let limited = fixture_with(
            Scripted::new(),
            Limits { recipient_per_minute: 100, client_per_hour: 2, ..Limits::default() },
        )
        .await;
        let mut refused = None;
        for index in 0..3u16 {
            let client = IpAddr::V6(std::net::Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 0, 0, 0, index + 1));
            if let Err(error_value) =
                accounts::signup_app(&limited.state, &limited.app, &format!("p{index}@example.test"), client).await
            {
                refused = Some((index, error_value.to_string()));
                break;
            }
        }
        let (index, message) = refused.expect("the third address in the /64 is refused");
        assert_eq!(index, 2);
        assert!(message.contains("network"), "{message}");
    }

    #[tokio::test]
    async fn a_pending_job_survives_a_restart_and_a_restarted_worker_does_not_send_twice() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        let restarted = queue_in(&fixture.root, transport.clone(), Limits::default());
        restarted.run_preflight().await;
        assert_eq!(restarted.run_once().await.unwrap(), 1);
        assert_eq!(transport.sent().len(), 1);
        let again = queue_in(&fixture.root, transport.clone(), Limits::default());
        again.run_preflight().await;
        assert_eq!(again.run_once().await.unwrap(), 0);
        assert_eq!(transport.sent().len(), 1, "an accepted job is never sent again");

        fixture.signup(&fixture.other, "second@example.test").await.unwrap();
        let claimed = again.claim(None).unwrap().unwrap();
        assert_eq!(again.run_once().await.unwrap(), 0, "a leased job is not claimed twice");
        fixture.db().execute("UPDATE jobs SET leased_until = 1 WHERE state = 'pending'", []).unwrap();
        assert_eq!(again.run_once().await.unwrap(), 1);
        let sent = transport.sent();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1].id, claimed.id, "the retry carries the same idempotency key");
    }

    #[tokio::test]
    async fn the_worker_runs_on_its_own_task() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        spawn_worker(fixture.queue(), Default::default(), fixture.state.clone());
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        for _ in 0..100 {
            if !transport.sent().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(transport.sent().len(), 1);
        assert_eq!(fixture.jobs()[0].1, "accepted");
    }

    async fn wait_until(mut observed: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !observed() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the mail worker did not finish in time");
    }

    #[tokio::test]
    async fn idle_mail_waits_for_a_committed_job() -> Result<()> {
        let transport = Scripted::new();
        let mut fixture = fixture(transport.clone()).await;
        fixture.start_idle_worker(transport.clone(), SHORT_INTERVAL).await;
        pending_notices(&fixture.db(), 1, 0)?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            fixture.db().query_row("SELECT state FROM jobs WHERE id='job-1'", [], |r| r.get::<_, String>(0))?,
            "pending"
        );
        fixture.signup(&fixture.app, "second@example.test").await?;
        wait_until(|| transport.sent().iter().any(|email| email.to == "second@example.test")).await;
        Ok(())
    }

    #[tokio::test]
    async fn the_mail_worker_retries_at_the_stored_time_without_a_wake() -> Result<()> {
        let transport = Scripted::new();
        let mut fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "retry@example.test").await?;
        let retry = now() + 1_000;
        fixture.db().execute("UPDATE jobs SET next_attempt_at=?1, attempts=1", [retry])?;
        fixture.start_worker(transport.clone(), LONG_INTERVAL);
        wait_until(|| fixture.jobs()[0].1 == "accepted").await;
        assert!(fixture.db().query_row("SELECT updated_at FROM jobs", [], |row| row.get::<_, i64>(0))? >= retry);
        assert_eq!(transport.sent()[0].to, "retry@example.test");
        Ok(())
    }

    #[tokio::test]
    async fn the_mail_worker_revisits_protected_scopes_without_a_wake() -> Result<()> {
        let transport = Scripted::new();
        let mut fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "held@example.test").await?;
        fixture.signup(&fixture.other, "ready@example.test").await?;
        fixture.state.app_recovery.mark_dormant(&fixture.app.id);
        fixture.start_worker(transport.clone(), SHORT_INTERVAL);
        wait_until(|| transport.sent().iter().any(|email| email.to == "ready@example.test")).await;
        assert_eq!(fixture.jobs()[0].1, "pending");
        fixture.state.app_recovery.clear_dormant_for_test(&fixture.app.id);
        wait_until(|| transport.sent().iter().any(|email| email.to == "held@example.test")).await;
        Ok(())
    }

    #[tokio::test]
    async fn a_copy_barrier_defers_only_its_own_mail_until_the_next_pass() -> Result<()> {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "held@example.test").await?;
        fixture.signup(&fixture.other, "ready@example.test").await?;
        fixture.due_now();
        fixture.state.app_recovery.mark_dormant(&fixture.app.id);
        fixture.state.app_recovery.mark_dormant(crate::app_recovery::storage::INSTALLATION_ID);
        let barrier = fixture.state.app_lifecycle.copy_barrier(&fixture.app.id).await?;
        let queue = fixture.queue();
        let sent = tokio::time::timeout(Duration::from_secs(3), queue.run_due(&fixture.state, now())).await??;
        assert_eq!(sent, 1);
        assert_eq!(transport.sent()[0].to, "ready@example.test");
        assert_eq!(fixture.jobs()[0].1, "pending");
        assert_eq!(fixture.jobs()[0].2, 0);

        drop(barrier);
        fixture.state.app_recovery.clear_dormant_for_test(&fixture.app.id);
        assert_eq!(queue.run_due(&fixture.state, now()).await?, 1);
        assert_eq!(transport.sent()[1].to, "held@example.test");
        Ok(())
    }

    #[tokio::test]
    async fn a_test_kernel_sends_mail_that_another_process_queued() -> Result<()> {
        let transport = Scripted::new();
        let mut fixture = fixture(transport.clone()).await;
        fixture.state.execution_mode = crate::execution::ExecutionMode::Test;
        pending_notices(&fixture.db(), 1, now() + 3_600_000)?;
        let worker = queue_in(&fixture.root, transport.clone(), Limits::default());
        spawn_worker(worker, Default::default(), fixture.state.clone());
        tokio::time::sleep(Duration::from_millis(150)).await;
        fixture.signup(&fixture.app, "command@example.test").await?;
        wait_until(|| transport.sent().iter().any(|email| email.to == "command@example.test")).await;
        Ok(())
    }

    #[tokio::test]
    async fn the_mail_worker_tries_again_after_a_failed_pass() -> Result<()> {
        let transport = Scripted::new();
        let mut fixture = fixture(transport.clone()).await;
        fixture.start_idle_worker(transport.clone(), SHORT_INTERVAL).await;
        fixture.db().execute_batch("ALTER TABLE notice_receipts RENAME TO receipts_set_aside")?;
        fixture.signup(&fixture.app, "later@example.test").await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(transport.sent().iter().all(|email| email.to != "later@example.test"));
        fixture.db().execute_batch("ALTER TABLE receipts_set_aside RENAME TO notice_receipts")?;
        wait_until(|| transport.sent().iter().any(|email| email.to == "later@example.test")).await;
        Ok(())
    }

    #[test]
    fn the_mail_worker_waits_for_the_next_deadline_or_a_wake() {
        let interval = Duration::from_secs(5);
        let wait = |next_due, other_processes_queue_mail| {
            wait_before_next_pass(next_due, 1_000, 2_000, interval, other_processes_queue_mail)
        };
        assert_eq!(wait(None, false), None, "nothing is pending");
        assert_eq!(wait(Some(2_300), false), Some(Duration::from_millis(300)), "a retry is 300 ms away");
        assert_eq!(wait(Some(3_602_000), false), Some(WALL_CLOCK_RECHECK), "a far deadline is checked again sooner");
        assert_eq!(wait(Some(1_000), false), Some(interval), "the pass left work that was already due");
        assert_eq!(wait(Some(1_500), false), Some(Duration::ZERO), "work fell due while the pass ran");
        assert_eq!(wait(None, true), Some(interval), "another process may queue mail");
        assert_eq!(wait(Some(2_300), true), Some(Duration::from_millis(300)));
        assert_eq!(wait(Some(3_602_000), true), Some(interval), "a far deadline does not hide another process");
    }

    #[tokio::test]
    async fn mail_leaves_when_its_commit_lands_but_reports_an_error() -> Result<()> {
        let transport = Scripted::new();
        let mut fixture = fixture(transport.clone()).await;
        fixture.start_idle_worker(transport.clone(), LONG_INTERVAL).await;
        let queue = fixture.queue();
        let mut writer = fixture.db();
        writer.wal_hook(Some(|_, _| Err(rusqlite::Error::InvalidQuery)));
        let notice = intent_notice("owner@example.test", "intent-1", None);
        let result =
            queue.write_queue_on(&mut writer, |tx| queue.insert_notice_job(tx, &notice, "stored", now(), None));
        assert!(result.is_err());
        wait_until(|| transport.sent().iter().any(|email| email.to == "owner@example.test")).await;
        Ok(())
    }

    #[tokio::test]
    async fn a_repeated_notice_wakes_the_worker_for_mail_already_stored() -> Result<()> {
        let transport = Scripted::new();
        let mut fixture = fixture(transport.clone()).await;
        let first_attempt = fixture.queue();
        fixture.start_idle_worker(transport.clone(), LONG_INTERVAL).await;
        let notice = intent_notice("owner@example.test", "intent-1", None);
        assert_eq!(first_attempt.record_notice_intent(&notice)?, NoticeOutcome::Queued);
        assert_eq!(fixture.queue().record_notice_intent(&notice)?, NoticeOutcome::Queued);
        wait_until(|| transport.sent().iter().any(|email| email.to == "owner@example.test")).await;
        Ok(())
    }

    #[tokio::test]
    async fn mail_leaves_when_an_account_request_stores_it_and_then_fails() -> Result<()> {
        let transport = Scripted::new();
        let mut fixture = fixture(transport.clone()).await;
        let stores_the_mail = fixture.queue();
        fixture.start_idle_worker(transport.clone(), LONG_INTERVAL).await;
        let delivery = accounts::Delivery {
            email: "later@example.test".into(),
            client: Some(CLIENT),
            scope: auth::deployment_scope(&fixture.app.id),
            creator: None,
            app_name: "Tasks".into(),
            inviter: None,
            page: "http://tasks.localhost/_konae/account".into(),
        };
        let request = accounts::issue_and_send(accounts::Outbox::Queue(fixture.queue()), delivery, move |_| {
            stores_the_mail.record_notice(&intent_notice("owner@example.test", "intent-1", None)).unwrap();
            Err(AuthError::InvalidChallenge)
        });
        assert!(request.await.is_err());
        wait_until(|| transport.sent().iter().any(|email| email.to == "owner@example.test")).await;
        Ok(())
    }

    fn notice_result_in_the_app(fixture: &Fixture) -> Result<impl Fn() -> Value + use<>> {
        let app = Connection::open(crate::layout::database(&fixture.root, &fixture.app.id))?;
        app.execute_batch(
            "CREATE TABLE __konae_notify_intents(id TEXT PRIMARY KEY, payload_json TEXT NOT NULL);
             INSERT INTO __konae_notify_intents VALUES('notice','{}');",
        )?;
        fixture.queue().record_notice_intent(&Notice {
            recipient: "owner@example.test",
            scope: &auth::deployment_scope(&fixture.app.id),
            creator: "creator-a",
            app_name: "Tasks",
            action: "tasks.changed",
            subject: "Changed",
            text: "A row changed",
            html: "<p>A row changed</p>",
            account_id: None,
            intent_id: Some("notice"),
        })?;
        Ok(move || {
            let payload: String =
                app.query_row("SELECT payload_json FROM __konae_notify_intents", [], |row| row.get(0)).unwrap();
            serde_json::from_str::<Value>(&payload).unwrap()["results"]["owner@example.test"].clone()
        })
    }

    #[tokio::test]
    async fn a_delivery_webhook_wakes_the_idle_worker_to_update_the_app() -> Result<()> {
        let mut fixture = fixture(Scripted::new()).await;
        let result = notice_result_in_the_app(&fixture)?;
        fixture.start_worker(Scripted::new(), LONG_INTERVAL);
        wait_until(|| result() == "accepted").await;
        let provider = fixture.jobs()[0].3.clone().unwrap();
        assert_eq!(event(&fixture, "delivery", "email.delivered", &provider, None).await.0, StatusCode::OK);
        wait_until(|| result() == "delivered").await;
        Ok(())
    }

    #[tokio::test]
    async fn a_repeated_delivery_event_wakes_the_worker_to_update_the_app() -> Result<()> {
        let mut fixture = fixture(Scripted::new()).await;
        let result = notice_result_in_the_app(&fixture)?;
        fixture.start_worker(Scripted::new(), LONG_INTERVAL);
        wait_until(|| result() == "accepted").await;
        let provider = fixture.jobs()[0].3.clone().unwrap();
        let stored = fixture.db();
        stored.execute(
            "INSERT INTO provider_events(id, type, email_id, received_at) VALUES ('delivery', 'email.delivered', ?1, 1)",
            [&provider],
        )?;
        assert_eq!(advance(&stored, &provider, "email.delivered")?, 1);
        assert_eq!(event(&fixture, "delivery", "email.delivered", &provider, None).await.0, StatusCode::OK);
        wait_until(|| result() == "delivered").await;
        Ok(())
    }

    fn sign(secret: &[u8], id: &str, timestamp: i64, body: &str) -> String {
        use base64::Engine;
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
        let tag = hmac::sign(&key, format!("{id}.{timestamp}.{body}").as_bytes());
        format!("v1,{}", base64::engine::general_purpose::STANDARD.encode(tag.as_ref()))
    }

    async fn event(
        fixture: &Fixture,
        id: &str,
        kind: &str,
        email_id: &str,
        signature: Option<String>,
    ) -> (StatusCode, Value) {
        let body =
            json!({"type": kind, "created_at": "2026-11-06T10:00:00.000Z", "data": {"email_id": email_id}}).to_string();
        let timestamp = now() / 1000;
        let mut headers = HeaderMap::new();
        headers.insert("svix-id", HeaderValue::from_str(id).unwrap());
        headers.insert("svix-timestamp", HeaderValue::from_str(&timestamp.to_string()).unwrap());
        let signature = signature.unwrap_or_else(|| sign(b"webhook test secret", id, timestamp, &body));
        headers.insert("svix-signature", HeaderValue::from_str(&signature).unwrap());
        let response = resend_events(State(fixture.state.clone()), headers, axum::body::Bytes::from(body)).await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    #[test]
    fn svix_signatures_are_checked_over_id_timestamp_and_raw_body() {
        let secret = b"0123456789abcdef";
        let body = br#"{"type":"email.delivered"}"#;
        let good = sign(secret, "msg_1", 1_000_000, std::str::from_utf8(body).unwrap());
        assert!(verify_svix(secret, "msg_1", "1000000", &good, body, 1_000_000));
        assert!(
            verify_svix(secret, "msg_1", "1000000", &format!("v1,AAAA {good}"), body, 1_000_010),
            "any listed signature may match"
        );
        assert!(!verify_svix(b"another secret!!", "msg_1", "1000000", &good, body, 1_000_000), "wrong secret");
        assert!(!verify_svix(secret, "msg_2", "1000000", &good, body, 1_000_000), "another message ID");
        assert!(
            !verify_svix(secret, "msg_1", "1000000", &good, br#"{"type":"email.bounced"}"#, 1_000_000),
            "altered body"
        );
        assert!(
            !verify_svix(secret, "msg_1", "1000000", &good, body, 1_000_000 + WEBHOOK_TOLERANCE_SECONDS + 1),
            "too old"
        );
        assert!(
            !verify_svix(secret, "msg_1", "1000000", &good.replace("v1,", "v2,"), body, 1_000_000),
            "unknown version"
        );
        assert!(!verify_svix(secret, "msg_1", "1000000", "", body, 1_000_000), "unsigned");
        use base64::Engine;
        let decoded =
            webhook_key(&format!("whsec_{}", base64::engine::general_purpose::STANDARD.encode(secret))).unwrap();
        assert_eq!(decoded, secret);
    }

    #[tokio::test]
    async fn provider_events_are_signed_idempotent_ordered_and_never_activate_an_account() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        fixture.queue().run_once().await.unwrap();
        let provider_id = fixture.jobs()[0].3.clone().unwrap();

        let (status, _) = event(&fixture, "msg_unsigned", "email.delivered", &provider_id, Some(String::new())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let forged = sign(b"not the secret", "msg_forged", now() / 1000, "{}");
        assert_eq!(
            event(&fixture, "msg_forged", "email.delivered", &provider_id, Some(forged)).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(fixture.jobs()[0].1, "accepted", "a rejected event changes nothing");

        let (status, body) = event(&fixture, "msg_1", "email.delivered", &provider_id, None).await;
        assert_eq!((status, body["duplicate"].clone()), (StatusCode::OK, json!(false)));
        assert_eq!(fixture.jobs()[0].1, "delivered");
        let updated: i64 = fixture.db().query_row("SELECT updated_at FROM jobs", [], |row| row.get(0)).unwrap();
        let (status, body) = event(&fixture, "msg_1", "email.delivered", &provider_id, None).await;
        assert_eq!((status, body["duplicate"].clone()), (StatusCode::OK, json!(true)));
        let after: i64 = fixture.db().query_row("SELECT updated_at FROM jobs", [], |row| row.get(0)).unwrap();
        assert_eq!(updated, after);
        event(&fixture, "msg_0", "email.sent", &provider_id, None).await;
        event(&fixture, "msg_2", "email.bounced", &provider_id, None).await;
        assert_eq!(fixture.jobs()[0].1, "delivered");
        let events: i64 = fixture.db().query_row("SELECT COUNT(*) FROM provider_events", [], |row| row.get(0)).unwrap();
        assert_eq!(events, 3);
        assert_eq!(fixture.account_state(&fixture.app, "person@example.test").as_deref(), Some("pending"));

        fixture.signup(&fixture.other, "second@example.test").await.unwrap();
        let job = fixture.jobs()[1].0.clone();
        event(&fixture, "msg_early", "email.bounced", &format!("provider-{job}"), None).await;
        fixture.queue().run_once().await.unwrap();
        let second = fixture.jobs()[1].clone();
        assert_eq!((second.1.as_str(), second.4.as_deref()), ("failed", Some("bounced")));
    }

    #[tokio::test]
    async fn the_event_route_is_closed_without_a_queue() {
        let fixture = fixture(Scripted::new()).await;
        let mut state = fixture.state.clone();
        state.accounts.queue = None;
        let response = resend_events(State(state), HeaderMap::new(), axum::body::Bytes::from_static(b"{}")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[derive(Clone, Default)]
    struct FakeResend {
        requests: Arc<SyncMutex<Vec<(String, Value)>>>,
        emails: Arc<SyncMutex<HashMap<String, String>>>,
        fail: Arc<AtomicU16>,
        domain_status: Arc<SyncMutex<String>>,
        domains_auth: Arc<AtomicU16>,
    }

    async fn fake_resend() -> (FakeResend, String) {
        let fake = FakeResend::default();
        *fake.domain_status.lock().unwrap() = "verified".into();
        let emails = {
            let fake = fake.clone();
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let fake = fake.clone();
                async move {
                    assert_eq!(headers.get(header::AUTHORIZATION).unwrap(), "Bearer re_test_key");
                    let key = headers.get("idempotency-key").unwrap().to_str().unwrap().to_owned();
                    fake.requests.lock().unwrap().push((key.clone(), body));
                    let status = fake.fail.load(Ordering::SeqCst);
                    if status != 0 {
                        let name = if status == 403 { "validation_error" } else { "service_unavailable" };
                        return (
                            StatusCode::from_u16(status).unwrap(),
                            Json(
                                json!({"statusCode": status, "name": name, "message": "The mail.example.test domain is not verified."}),
                            ),
                        );
                    }
                    let mut emails = fake.emails.lock().unwrap();
                    let id = emails.entry(key).or_insert_with(|| Uuid::new_v4().to_string()).clone();
                    (StatusCode::OK, Json(json!({"id": id})))
                }
            })
        };
        let domains = {
            let fake = fake.clone();
            get(move || {
                let fake = fake.clone();
                async move {
                    let auth = fake.domains_auth.load(Ordering::SeqCst);
                    if auth != 0 {
                        return (StatusCode::from_u16(auth).unwrap(), Json(json!({"name": "restricted_api_key"})));
                    }
                    let status = fake.domain_status.lock().unwrap().clone();
                    (
                        StatusCode::OK,
                        Json(
                            json!({"object": "list", "has_more": false, "data": [{"id": "d1", "name": "mail.example.test", "status": status}]}),
                        ),
                    )
                }
            })
        };
        let router = Router::new().route("/emails", emails).route("/domains", domains);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (fake, format!("http://{address}"))
    }

    #[tokio::test]
    async fn resend_sends_with_the_job_id_as_idempotency_key_and_dedupes_a_restart() {
        let (fake, url) = fake_resend().await;
        let transport =
            Arc::new(ResendTransport::new(&url, "re_test_key", None, Some(b"webhook test secret".to_vec())).unwrap());
        let fixture = fixture(transport.clone()).await;
        assert_eq!(fixture.queue().preflight().state, "ready");
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        assert_eq!(fixture.queue().run_once().await.unwrap(), 1);
        let (id, state, _, provider_id, _, sealed) = fixture.jobs()[0].clone();
        assert_eq!((state.as_str(), sealed), ("accepted", false));
        let requests = fake.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].0, id);
        assert_eq!(requests[0].1["to"], json!(["person@example.test"]));
        assert_eq!(requests[0].1["from"], "Konae <no-reply@mail.example.test>");
        assert!(
            requests[0].1["text"].as_str().unwrap().contains("http://tasks.localhost/_konae/account#verification=")
        );
        assert_eq!(provider_id.as_deref(), fake.emails.lock().unwrap().get(&id).map(String::as_str));

        let (nonce, sealed) =
            fixture.queue().key.seal(&id, "http://tasks.localhost/_konae/account#verification=x").unwrap();
        fixture
            .db()
            .execute(
                "UPDATE jobs SET state = 'pending', provider_id = NULL, link_nonce = ?1, link_sealed = ?2",
                params![nonce, sealed],
            )
            .unwrap();
        let restarted = queue_in(&fixture.root, transport, Limits::default());
        restarted.run_preflight().await;
        assert_eq!(restarted.run_once().await.unwrap(), 1);
        let requests = fake.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].0, id, "same idempotency key");
        assert_eq!(fake.emails.lock().unwrap().len(), 1, "Resend holds one email");
        assert_eq!(fixture.jobs()[0].3, provider_id);
    }

    #[tokio::test]
    async fn resend_preflight_needs_a_verified_domain_and_a_key_that_can_read_it() {
        let (fake, url) = fake_resend().await;
        let transport = ResendTransport::new(&url, "re_test_key", None, None).unwrap();
        assert_eq!(transport.preflight("Konae <no-reply@mail.example.test>").await, PreflightResult::Ready);
        *fake.domain_status.lock().unwrap() = "pending".into();
        let pending = transport.preflight("no-reply@mail.example.test").await;
        assert!(matches!(&pending, PreflightResult::Refused(reason) if reason.contains("is pending")), "{pending:?}");
        assert!(
            matches!(transport.preflight("no-reply@other.example.test").await, PreflightResult::Refused(reason) if reason.contains("not a domain"))
        );
        *fake.domain_status.lock().unwrap() = "verified".into();
        fake.domains_auth.store(401, Ordering::SeqCst);
        assert!(
            matches!(transport.preflight("no-reply@mail.example.test").await, PreflightResult::Refused(reason) if reason.contains("KONAE_RESEND_DOMAINS_KEY"))
        );
        let unreachable = ResendTransport::new("http://127.0.0.1:9", "re_test_key", None, None).unwrap();
        assert!(matches!(unreachable.preflight("no-reply@mail.example.test").await, PreflightResult::Refused(_)));
    }

    #[tokio::test]
    async fn resend_outages_retry_and_an_unverified_sender_refuses() {
        let (fake, url) = fake_resend().await;
        let transport = ResendTransport::new(&url, "re_test_key", None, None).unwrap();
        let email = OutgoingEmail {
            id: "job-1".into(),
            from: "no-reply@mail.example.test".into(),
            subject: "s".into(),
            text: "t".into(),
            html: "h".into(),
            to: "p@example.test".into(),
            scope: "installation".into(),
            account: Some(AccountMessage {
                to: "p@example.test".into(),
                purpose: Purpose::Recovery,
                scope: "installation".into(),
                link: "l".into(),
                expires_at: 1,
            }),
            action: None,
        };
        fake.fail.store(503, Ordering::SeqCst);
        assert!(matches!(transport.send(&email).await, SendOutcome::Retry(_)));
        fake.fail.store(429, Ordering::SeqCst);
        assert!(matches!(transport.send(&email).await, SendOutcome::Retry(_)));
        fake.fail.store(403, Ordering::SeqCst);
        assert!(
            matches!(transport.send(&email).await, SendOutcome::SenderRefused(reason) if reason.contains("not verified"))
        );
        fake.fail.store(422, Ordering::SeqCst);
        assert!(matches!(transport.send(&email).await, SendOutcome::Rejected(_)));
        fake.fail.store(0, Ordering::SeqCst);
        assert!(matches!(
            transport.send(&email).await,
            SendOutcome::Accepted { provider_id: Some(_), delivered: false }
        ));
    }

    async fn fake_smtp() -> (Arc<SyncMutex<Vec<String>>>, u16) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let received = Arc::new(SyncMutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let store = received.clone();
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else { return };
                let store = store.clone();
                tokio::spawn(async move {
                    let (read, mut write) = socket.into_split();
                    let mut lines = BufReader::new(read).lines();
                    write.write_all(b"220 fake ESMTP\r\n").await.unwrap();
                    let mut data: Option<String> = None;
                    while let Ok(Some(line)) = lines.next_line().await {
                        if let Some(body) = data.as_mut() {
                            if line == "." {
                                store.lock().unwrap().push(data.take().unwrap());
                                write.write_all(b"250 2.0.0 queued as FAKE1\r\n").await.unwrap();
                            } else {
                                body.push_str(&line);
                                body.push('\n');
                            }
                            continue;
                        }
                        let upper = line.to_ascii_uppercase();
                        let reply: &[u8] = if upper.starts_with("EHLO") {
                            b"250-fake\r\n250 8BITMIME\r\n"
                        } else if upper.starts_with("DATA") {
                            data = Some(String::new());
                            b"354 go ahead\r\n"
                        } else if upper.starts_with("QUIT") {
                            write.write_all(b"221 bye\r\n").await.unwrap();
                            return;
                        } else {
                            b"250 ok\r\n"
                        };
                        write.write_all(reply).await.unwrap();
                    }
                });
            }
        });
        (received, port)
    }

    #[tokio::test]
    async fn smtp_sends_with_a_stable_message_id_and_checks_the_connection() {
        let (received, port) = fake_smtp().await;
        let transport = Arc::new(SmtpTransport::new("127.0.0.1", port, SmtpTls::None, None).unwrap());
        assert_eq!(transport.preflight("no-reply@mail.example.test").await, PreflightResult::Ready);
        let fixture = fixture(transport).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        assert_eq!(fixture.queue().run_once().await.unwrap(), 1);
        let job = fixture.jobs()[0].clone();
        assert_eq!(job.1, "accepted");
        let messages = received.lock().unwrap().clone();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains(&format!("Message-ID: <{}@mail.example.test>", job.0)), "{}", messages[0]);
        assert!(messages[0].contains("Subject: Confirm your email for"));
        assert!(SmtpTransport::new("smtp.example.test", 25, SmtpTls::None, None).is_err());
        let closed = SmtpTransport::new("127.0.0.1", 9, SmtpTls::None, None).unwrap();
        assert!(matches!(closed.preflight("no-reply@mail.example.test").await, PreflightResult::Refused(_)));
    }

    #[test]
    fn templates_escape_the_app_name_and_strip_line_breaks() {
        let (subject, text, html) = render(
            Purpose::Invitation,
            "Evil\r\nBcc: x@example.test <img src=x>",
            None,
            "http://app.localhost/_konae/account#invitation=abc",
        );
        assert_eq!(subject, "You are invited to Evil Bcc: x@example.test <img src=x>");
        assert!(!subject.contains(['\r', '\n']));
        assert!(text.contains("http://app.localhost/_konae/account#invitation=abc"));
        assert!(html.contains("&lt;img src=x&gt;") && !html.contains("<img"));
        let (subject, _, _) = render(Purpose::Recovery, "  ", None, "l");
        assert_eq!(subject, "Reset your password for Konae");
    }

    #[test]
    fn a_queue_from_before_inviters_gains_the_column() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE jobs (id TEXT PRIMARY KEY, purpose TEXT NOT NULL, recipient TEXT NOT NULL, scope TEXT NOT NULL,
               creator TEXT, app_name TEXT NOT NULL, token_hash TEXT NOT NULL, link_nonce BLOB, link_sealed BLOB,
               link_expires_at INTEGER NOT NULL, state TEXT NOT NULL, attempts INTEGER NOT NULL DEFAULT 0,
               next_attempt_at INTEGER NOT NULL, leased_until INTEGER, provider_id TEXT UNIQUE, error_kind TEXT,
               created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
             INSERT INTO jobs (id, purpose, recipient, scope, app_name, token_hash, link_expires_at, state, next_attempt_at, created_at, updated_at)
               VALUES ('old', 'invitation', 'a@example.test', 'deployment:x', 'Tasks', 'h', 1, 'pending', 1, 1, 1);",
).unwrap();
        install(&db).unwrap();
        install(&db).unwrap();
        let inviter: Option<String> =
            db.query_row("SELECT inviter FROM jobs WHERE id = 'old'", [], |row| row.get(0)).unwrap();
        assert_eq!(inviter, None, "a job queued before the column renders without an inviter");
    }

    #[test]
    fn an_invitation_names_its_inviter_escaped_and_on_one_line() {
        let link = "http://app.localhost/_konae/invitation#invitation=abc";
        let (subject, text, html) = render(Purpose::Invitation, "Tasks", Some("owner@example.test"), link);
        assert_eq!(subject, "owner@example.test invited you to Tasks");
        assert_eq!(
            text,
            format!(
                "owner@example.test invited you to join Tasks with this email address.\n\nAccept the invitation:\n{link}\n\nThe link works once and expires in 7 days.\n\nIf you do not expect this invitation, ignore this email.\n"
            )
        );
        assert!(html.contains("<p>owner@example.test invited you to join Tasks with this email address.</p>"));

        let (subject, text, html) =
            render(Purpose::Invitation, "Tasks", Some("Eve\r\nBcc: x@example.test <img src=x> & \"co\""), link);
        assert_eq!(subject, "Eve Bcc: x@example.test <img src=x> & \"co\" invited you to Tasks");
        assert!(!subject.contains(['\r', '\n']) && !text.starts_with("Eve\r"));
        assert!(html.contains("Eve Bcc: x@example.test &lt;img src=x&gt; &amp; &quot;co&quot; invited you"));
        assert!(!html.contains("<img"));

        let (subject, _, _) = render(Purpose::Invitation, "Tasks", Some(" \n "), link);
        assert_eq!(subject, "You are invited to Tasks", "a blank inviter reads as none");
        let (_, text, _) = render(Purpose::Verification, "Tasks", Some("owner@example.test"), link);
        assert!(!text.contains("owner@example.test"), "only an invitation names the inviter");
    }

    #[test]
    fn a_sealed_link_opens_only_with_its_job_and_its_secret() {
        let key = LinkKey::derive(SECRET);
        let (nonce, sealed) = key.seal("job-1", "http://app/#recovery=token").unwrap();
        assert_eq!(key.open("job-1", &nonce, &sealed).as_deref(), Some("http://app/#recovery=token"));
        assert_eq!(key.open("job-2", &nonce, &sealed), None);
        assert_eq!(LinkKey::derive("another secret that is long enough!").open("job-1", &nonce, &sealed), None);
    }

    #[test]
    fn the_mail_secret_falls_back_to_the_setup_key_but_never_the_public_default() {
        assert!(std::env::var("KONAE_MAIL_SECRET").is_err());
        assert_eq!(mail_secret("an operator setup key", false).unwrap(), "an operator setup key");
        assert!(mail_secret(DEFAULT_SETUP_KEY, false).is_err(), "a real provider needs a real secret");
        assert!(mail_secret(DEFAULT_SETUP_KEY, true).is_ok(), "the development mailbox keeps working locally");
    }

    #[test]
    fn mail_refusals_answer_429_and_503() {
        assert_eq!(auth_error(AuthError::MailLimit("limit".into())).status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(auth_error(AuthError::MailBlocked("blocked".into())).status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(auth_error(AuthError::MailUnavailable).status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn the_signup_route_answers_429_past_a_limit() {
        let fixture = fixture_with(Scripted::new(), Limits { recipient_per_minute: 1, ..Limits::default() }).await;
        let request = |email: &str| {
            Request::builder()
                .method("POST")
                .uri("/_konae/auth/signup")
                .header(header::HOST, "tasks.localhost")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"email": email, "password": "correct horse battery"}).to_string()))
                .unwrap()
        };
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("tasks.localhost"));
        let first = signup(State(fixture.state.clone()), headers.clone(), request("person@example.test")).await;
        assert_eq!(first.status(), StatusCode::ACCEPTED);
        let second = signup(State(fixture.state.clone()), headers, request("person@example.test")).await;
        assert_eq!(second.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(fixture.jobs().len(), 1);
    }

    #[tokio::test]
    async fn a_local_reset_retires_only_its_apps_pending_mail_and_preserves_history() {
        let fixture = fixture(Scripted::new()).await;
        fixture.signup(&fixture.app, "reset@example.test").await.unwrap();
        fixture.signup(&fixture.other, "keep@example.test").await.unwrap();
        fixture.signup(&fixture.app, "delivered@example.test").await.unwrap();
        fixture
            .db()
            .execute("UPDATE jobs SET state = 'delivered' WHERE recipient = 'delivered@example.test'", [])
            .unwrap();
        let database = fixture.root.join(MAIL_DATABASE);
        assert_eq!(end_pending_for_local_reset(&database, &fixture.app.id).unwrap(), 1);
        assert_eq!(end_pending_for_local_reset(&database, &fixture.app.id).unwrap(), 0);
        let entries: Vec<(String, String, Option<String>, bool)> = fixture
            .db()
            .prepare("SELECT recipient, state, error_kind, link_sealed IS NOT NULL FROM jobs ORDER BY recipient")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].1, "delivered");
        assert_eq!(entries[1].1, "pending");
        assert!(entries[1].3);
        assert_eq!(entries[2], ("reset@example.test".into(), "failed".into(), Some("local-reset".into()), false));
    }

    #[tokio::test]
    async fn a_restore_ends_pending_jobs_and_drops_their_links() {
        let fixture = fixture(Scripted::new()).await;
        fixture.signup(&fixture.app, "person@example.test").await.unwrap();
        assert_eq!(end_pending_after_restore(&fixture.root.join(MAIL_DATABASE)).unwrap(), 1);
        let job = fixture.jobs()[0].clone();
        assert_eq!((job.1.as_str(), job.4.as_deref(), job.5), ("failed", Some("restored"), false));
    }

    fn notice_accounts(fixture: &Fixture) {
        Connection::open(crate::layout::identity(&fixture.root, &fixture.app.id))
            .unwrap()
            .execute_batch(
                "CREATE TABLE app_users (id TEXT PRIMARY KEY, email TEXT NOT NULL UNIQUE COLLATE NOCASE, password_hash TEXT NOT NULL,
                   created_at INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'active', verified_at INTEGER);
                 INSERT INTO app_users (id, email, password_hash, created_at, state, verified_at)
                   VALUES ('ana', 'ana@example.test', 'x', 1, 'active', 1), ('ben', 'ben@example.test', 'x', 1, 'active', NULL),
                   ('cy', 'cy@example.test', 'x', 1, 'suspended', 1);",
).unwrap();
    }

    fn notice_program() -> ActionProgram {
        serde_json::from_value(json!({"version": 1, "actions": {
            "alerts.raise": {"kind": "mutation", "access": "anonymous", "statement": "INSERT INTO alerts (title) VALUES (?1)",
                "bindings": [{"source": "input", "key": "title", "type": "string"}],
                "notify": {"to": "owner", "subject": "Alert: {input.title}", "body": "Raised: {input.title}"}},
            "bookings.create": {"kind": "mutation", "access": "authenticated", "statement": "INSERT INTO bookings (user_id, room) VALUES (?1, ?2)",
                "bindings": [{"source": "actor", "field": "id"}, {"source": "input", "key": "room", "type": "string"}],
                "notify": {"to": "actor", "subject": "Booked {input.room}", "body": "You booked {input.room} as {actor.id}."}}
        }}))
        .unwrap()
    }

    async fn notify(fixture: &Fixture, name: &str, input: Value, account: Option<&str>) {
        let program = notice_program();
        let caller = crate::notify::Caller { account, actor_id: account };
        let changed = crate::notify::Changed { count: 1, rows: &[], now: 0 };
        crate::notify::record(&fixture.state, &fixture.app, name, &program.actions[name], &input, caller, changed)
            .await;
    }

    fn notice_usage(fixture: &Fixture) -> Vec<(String, i64)> {
        crate::usage::flush();
        let db = Connection::open(crate::layout::usage(&fixture.root, &fixture.app.id)).unwrap();
        let mut statement = db
            .prepare("SELECT name, SUM(count) FROM usage_daily WHERE kind = 'notify' GROUP BY name ORDER BY name")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    }

    #[tokio::test]
    async fn a_notice_goes_to_the_owner_or_the_verified_actor_sealed_until_sent() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        notice_accounts(&fixture);
        notify(&fixture, "alerts.raise", json!({"title": "Disk <full>\r\nBcc: x@example.test"}), None).await;
        notify(&fixture, "bookings.create", json!({"room": "Oak"}), Some("ana")).await;
        let jobs = fixture.jobs();
        assert_eq!(jobs.len(), 2);
        assert!(jobs.iter().all(|job| job.1 == "pending" && job.5), "a queued notice keeps its text sealed");
        let sealed: Vec<u8> =
            fixture.db().query_row("SELECT link_sealed FROM jobs LIMIT 1", [], |row| row.get(0)).unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains("Disk"), "the text is not stored in clear");
        fixture.queue().run_once().await.unwrap();
        let sent = transport.sent();
        assert_eq!(sent.len(), 2);
        let owner = sent.iter().find(|email| email.to == "owner@example.test").unwrap();
        assert_eq!(owner.subject, "Alert: Disk <full> Bcc: x@example.test");
        assert!(owner.account.is_none() && owner.action.as_deref() == Some("alerts.raise"));
        assert!(owner.html.contains("Raised: Disk &lt;full&gt; Bcc: x@example.test"));
        let actor = sent.iter().find(|email| email.to == "ana@example.test").unwrap();
        assert!(actor.text.starts_with("You booked Oak as ana."));
        assert_eq!(actor.scope, format!("deployment:{}", fixture.app.id));
        assert!(
            fixture.jobs().iter().all(|job| job.1 == "accepted" && !job.5),
            "the text is dropped once the provider takes it"
        );
        let status = fixture.queue().status().unwrap();
        assert_eq!(status["queue"]["notices"]["accepted"], 2);
        assert_eq!(
            notice_usage(&fixture),
            vec![("alerts.raise: queued".into(), 1), ("bookings.create: queued".into(), 1)]
        );
    }

    fn intent_notice<'a>(recipient: &'a str, intent_id: &'a str, account_id: Option<&'a str>) -> Notice<'a> {
        Notice {
            recipient,
            scope: "deployment:portable-app",
            creator: "creator-a",
            app_name: "Tasks",
            action: "tasks.changed",
            subject: "Changed",
            text: "A row changed",
            html: "<p>A row changed</p>",
            account_id,
            intent_id: Some(intent_id),
        }
    }

    #[tokio::test]
    async fn retrying_the_same_intent_and_recipient_reuses_its_receipt_and_budget() {
        let fixture = fixture_with(Scripted::new(), Limits { notify_app_per_day: 1, ..Limits::default() }).await;
        let queue = fixture.queue();
        let first = intent_notice("owner@example.test", "intent-1", None);
        assert_eq!(queue.record_notice_intent(&first).unwrap(), NoticeOutcome::Queued);
        assert_eq!(queue.record_notice_intent(&first).unwrap(), NoticeOutcome::Queued);
        let other = intent_notice("owner@example.test", "intent-2", None);
        assert_eq!(queue.record_notice_intent(&other).unwrap(), NoticeOutcome::Refused("app-limit"));
        assert_eq!(queue.record_notice_intent(&other).unwrap(), NoticeOutcome::Refused("app-limit"));
        assert_eq!(
            fixture
                .db()
                .query_row("SELECT COUNT(*) FROM jobs WHERE purpose='notify'", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            fixture.db().query_row("SELECT COUNT(*) FROM notice_receipts", [], |row| row.get::<_, i64>(0)).unwrap(),
            2
        );
    }

    #[tokio::test]
    async fn manual_schedule_hands_off_its_notice_without_a_worker_or_restart() {
        let transport = Scripted::new();
        let mut fixture = fixture(transport.clone()).await;
        fixture.state.execution_mode = crate::execution::ExecutionMode::Test;
        fixture.app.actions = json!({"version": 1, "actions": {
            "tasks.remind": {
                "kind": "mutation", "access": "authenticated", "schedule": {"daily": "07:00"},
                "statement": "UPDATE tasks SET reminded = 1 WHERE reminded = 0", "bindings": [],
                "notify": {"to": "owner", "subject": "Tasks due", "body": "Check the task list."}
            }
        }})
        .to_string();
        fixture.state.deployments.write().await.insert(fixture.app.hostname.clone(), fixture.app.clone());
        Connection::open(crate::layout::database(&fixture.root, &fixture.app.id))
            .unwrap()
            .execute_batch("CREATE TABLE tasks(reminded INTEGER); INSERT INTO tasks VALUES (0);")
            .unwrap();

        for changes in [1, 0] {
            let run = crate::schedule::run_manually(&fixture.state, &fixture.app, "tasks.remind").await.unwrap();
            assert_eq!(run["changes"], changes);
            assert!(run.get("notice").is_none());
            fixture.queue().run_once().await.unwrap();
            assert_eq!(transport.sent().len(), 1);
            assert_eq!(transport.sent()[0].to, "owner@example.test");
        }
    }

    #[tokio::test]
    async fn startup_recovery_transfers_a_committed_intent_once() {
        let transport = Scripted::new();
        let mut fixture = fixture(transport.clone()).await;
        fixture.app.actions = json!({"version":1,"actions":{
            "alerts.raise":{"kind":"mutation","access":"anonymous","statement":"INSERT INTO alerts (title, detail) VALUES (?1, ?2)",
                "bindings":[{"source":"input","key":"title","type":"string"},{"source":"input","key":"detail","type":"string","nullable":true}],
                "notify":{"to":"owner","subject":"Alert: {input.title}","body":"Raised: {input.title}{input.detail}"}}
        }}).to_string();
        fixture.state.deployments.write().await.insert(fixture.app.hostname.clone(), fixture.app.clone());
        let database = crate::layout::database(&fixture.root, &fixture.app.id);
        let app_db = Connection::open(&database).unwrap();
        app_db
            .execute_batch(
                "CREATE TABLE __konae_notify_intents (id TEXT PRIMARY KEY, payload_json TEXT NOT NULL,
               state TEXT NOT NULL CHECK(state IN ('pending','handed_off')), created_at INTEGER NOT NULL);",
            )
            .unwrap();
        let payload = json!({"app": fixture.app.id, "release":"v1", "action":"alerts.raise",
            "declaration": json!({"to":"owner","subject":"Alert: {input.title}","body":"Raised: {input.title}{input.detail}"}), "input":{"title":"Recovered"},
            "account":null, "actor_id":null, "count":1, "rows":[], "at":1});
        app_db
            .execute(
                "INSERT INTO __konae_notify_intents VALUES ('intent-recovery', ?1, 'pending', 1)",
                [payload.to_string()],
            )
            .unwrap();
        drop(app_db);
        crate::notify::wake_pending(&fixture.state).await;
        assert_eq!(fixture.state.dispatcher.next(crate::execution::WorkResource::Notices).await, fixture.app.id);
        let newer_release = crate::Deployment { artifact_version: "release-b".into(), ..fixture.app.clone() };
        fixture.state.deployments.write().await.insert(newer_release.hostname.clone(), newer_release.clone());
        assert!(fixture.state.accounts.queue.is_some());
        crate::maintenance::set(&fixture.root, &fixture.app.id, true).unwrap();
        crate::notify::handle_intent(&fixture.state, &newer_release.id, "intent-recovery").await.unwrap_err();
        assert_eq!(
            Connection::open(&database)
                .unwrap()
                .query_row("SELECT state FROM __konae_notify_intents WHERE id='intent-recovery'", [], |row| row
                    .get::<_, String>(0),)
                .unwrap(),
            "pending"
        );
        assert_eq!(
            fixture
                .db()
                .query_row("SELECT COUNT(*) FROM jobs WHERE purpose='notify'", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        crate::maintenance::set(&fixture.root, &fixture.app.id, false).unwrap();
        let publication = crate::AppLock::Publication.acquire(&fixture.state, &fixture.app.id, true).await;
        let delivery = crate::notify::handle_intent(&fixture.state, &newer_release.id, "intent-recovery");
        tokio::pin!(delivery);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(25), &mut delivery).await.is_err());
        crate::notify::set_contact_email(&fixture.state, &newer_release, Some("updated@example.test")).await.unwrap();
        drop(publication);
        delivery.await.unwrap();
        crate::notify::handle_intent(&fixture.state, &newer_release.id, "intent-recovery").await.unwrap();
        assert_eq!(
            fixture
                .db()
                .query_row("SELECT COUNT(*) FROM jobs WHERE purpose='notify'", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            Connection::open(&database)
                .unwrap()
                .query_row("SELECT state FROM __konae_notify_intents WHERE id='intent-recovery'", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "handed_off"
        );
        fixture.queue().run_once().await.unwrap();
        assert_eq!(transport.sent().len(), 1);
        assert_eq!(transport.sent()[0].to, "updated@example.test");
        assert!(transport.sent()[0].subject.contains("Recovered"));
        assert!(transport.sent()[0].text.starts_with("Raised: Recovered\n"));
    }

    #[tokio::test]
    async fn a_busy_publication_leaves_the_notice_turn_available_to_another_app() {
        let transport = Scripted::new();
        let fixture = fixture(transport).await;
        let resource = crate::execution::WorkResource::Notices;
        for app in [&fixture.app, &fixture.other] {
            let path = crate::layout::database(&fixture.root, &app.id);
            let db = Connection::open(path).unwrap();
            db.execute_batch(
                "CREATE TABLE __konae_notify_intents (id TEXT PRIMARY KEY, payload_json TEXT NOT NULL,
                  state TEXT NOT NULL, created_at INTEGER NOT NULL);",
            )
            .unwrap();
            let payload = json!({"app":app.id,"release":"v1","action":"alerts.raise",
                "declaration":{"to":"owner","subject":"Notice","body":"A row changed."},
                "input":{},"account":null,"actor_id":null,"count":1,"rows":[],"at":1});
            db.execute(
                "INSERT INTO __konae_notify_intents VALUES (?1, ?2, 'pending', 1)",
                params![app.id, payload.to_string()],
            )
            .unwrap();
            fixture.state.dispatcher.wake(resource, app.id.clone());
        }
        let blocked = crate::AppLock::Publication.acquire(&fixture.state, &fixture.app.id, true).await;
        crate::notify::spawn_worker(fixture.state.clone());
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let expected = crate::auth::deployment_scope(&fixture.other.id);
            loop {
                let ready: bool = fixture
                    .db()
                    .query_row("SELECT EXISTS(SELECT 1 FROM jobs WHERE scope=?1)", [&expected], |row| row.get(0))
                    .unwrap();
                if ready {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(fixture.jobs().len(), 1);
        drop(blocked);
    }

    #[tokio::test]
    async fn a_notice_retries_an_unreadable_identity_store_without_refusing_its_recipient() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        notice_accounts(&fixture);
        let identity = crate::layout::identity(&fixture.root, &fixture.app.id);
        let saved_identity = identity.with_extension("saved");
        std::fs::rename(&identity, &saved_identity).unwrap();
        std::fs::write(&identity, b"unreadable identity fixture").unwrap();
        let path = crate::layout::database(&fixture.root, &fixture.app.id);
        let app_db = Connection::open(&path).unwrap();
        app_db
            .execute_batch(
                "CREATE TABLE __konae_notify_intents (id TEXT PRIMARY KEY, payload_json TEXT NOT NULL,
              state TEXT NOT NULL CHECK(state IN ('pending','handed_off')), created_at INTEGER NOT NULL);",
            )
            .unwrap();
        let payload = json!({"app":fixture.app.id,"release":"v1","action":"bookings.create",
            "declaration":{"to":"actor","subject":"Booking confirmed","body":"Your booking is ready."},
            "input":{},"account":"ana","actor_id":"ana","count":1,"rows":[],"at":1});
        app_db
            .execute(
                "INSERT INTO __konae_notify_intents VALUES ('retry-identity', ?1, 'pending', 1)",
                [payload.to_string()],
            )
            .unwrap();
        crate::notify::handle_intent(&fixture.state, &fixture.app.id, "retry-identity").await.unwrap_err();
        let saved: (String, String) = app_db
            .query_row("SELECT state,payload_json FROM __konae_notify_intents WHERE id='retry-identity'", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(saved, ("pending".to_owned(), payload.to_string()));
        assert!(fixture.jobs().is_empty());

        std::fs::rename(saved_identity, identity).unwrap();
        crate::notify::handle_intent(&fixture.state, &fixture.app.id, "retry-identity").await.unwrap();
        crate::notify::handle_intent(&fixture.state, &fixture.app.id, "retry-identity").await.unwrap();
        assert_eq!(fixture.jobs().len(), 1);
        fixture.queue().run_once().await.unwrap();
        assert_eq!(transport.sent().len(), 1);
        assert_eq!(transport.sent()[0].to, "ana@example.test");
    }

    #[tokio::test]
    async fn an_idempotent_notice_is_suppressed_when_its_account_was_revoked() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        notice_accounts(&fixture);
        let scope = format!("deployment:{}", fixture.app.id);
        let notice = Notice {
            recipient: "ana@example.test",
            scope: &scope,
            creator: "creator-a",
            app_name: "Tasks",
            action: "tasks.changed",
            subject: "Changed",
            text: "A row changed",
            html: "<p>A row changed</p>",
            account_id: Some("ana"),
            intent_id: Some("intent-revoke"),
        };
        fixture.queue().record_notice_intent(&notice).unwrap();
        Connection::open(crate::layout::identity(&fixture.root, &fixture.app.id))
            .unwrap()
            .execute("UPDATE app_users SET state='suspended' WHERE id='ana'", [])
            .unwrap();
        fixture.queue().run_once().await.unwrap();
        assert!(transport.sent().is_empty());
        assert_eq!(fixture.jobs()[0].1, "failed");
        assert_eq!(
            fixture
                .db()
                .query_row("SELECT error_kind FROM jobs WHERE purpose='notify'", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "recipient-revoked"
        );
    }

    #[tokio::test]
    async fn an_unacknowledged_smtp_result_is_recorded_as_uncertain_in_the_app_intent() {
        let transport = Scripted::new();
        transport.then(SendOutcome::Uncertain("connection ended after DATA".into()));
        let fixture = fixture(transport).await;
        let database = crate::layout::database(&fixture.root, &fixture.app.id);
        let app_db = Connection::open(&database).unwrap();
        app_db.execute_batch("CREATE TABLE __konae_notify_intents (id TEXT PRIMARY KEY, payload_json TEXT NOT NULL, state TEXT NOT NULL, created_at INTEGER NOT NULL);")
            .unwrap();
        app_db
            .execute(
                "INSERT INTO __konae_notify_intents VALUES ('intent-uncertain', '{\"results\":{}}', 'handed_off', 1)",
                [],
            )
            .unwrap();
        let scope = format!("deployment:{}", fixture.app.id);
        let notice = Notice {
            recipient: "owner@example.test",
            scope: &scope,
            creator: "creator-a",
            app_name: "Tasks",
            action: "tasks.changed",
            subject: "Changed",
            text: "A row changed",
            html: "<p>A row changed</p>",
            account_id: None,
            intent_id: Some("intent-uncertain"),
        };
        fixture.queue().record_notice_intent(&notice).unwrap();
        fixture.queue().run_once().await.unwrap();
        let payload: String = Connection::open(&database)
            .unwrap()
            .query_row("SELECT payload_json FROM __konae_notify_intents WHERE id='intent-uncertain'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&payload).unwrap()["results"]["owner@example.test"], "uncertain");
        assert_eq!(
            fixture
                .db()
                .query_row("SELECT error_kind FROM jobs WHERE purpose='notify'", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "delivery-uncertain"
        );
    }

    #[tokio::test]
    async fn app_transfer_waits_for_pending_mail_and_restores_uncertain_smtp_without_retry() {
        let transport = Scripted::new();
        transport.then(SendOutcome::Uncertain("connection ended after DATA".into()));
        let fixture = fixture(transport.clone()).await;
        let scope = format!("deployment:{}", fixture.app.id);
        let live = crate::layout::data(&fixture.root, &fixture.app.id);
        let hold = crate::notify::TransferHold::begin(&fixture.root, &fixture.app.id).unwrap();
        assert_eq!(crate::maintenance::read(&fixture.root, &fixture.app.id)["maintenance"], true);
        drop(hold);
        assert_eq!(crate::maintenance::read(&fixture.root, &fixture.app.id)["maintenance"], false);
        crate::maintenance::set(&fixture.root, &fixture.app.id, true).unwrap();
        let hold = crate::notify::TransferHold::begin(&fixture.root, &fixture.app.id).unwrap();
        drop(hold);
        assert_eq!(crate::maintenance::read(&fixture.root, &fixture.app.id)["maintenance"], true);
        crate::maintenance::set(&fixture.root, &fixture.app.id, false).unwrap();
        let database = live.join("database.sqlite");
        let app_db = Connection::open(&database).unwrap();
        app_db
            .execute_batch(
                "CREATE TABLE __konae_notify_intents (id TEXT PRIMARY KEY, payload_json TEXT NOT NULL,
               state TEXT NOT NULL CHECK(state IN ('pending','handed_off','paused')), created_at INTEGER NOT NULL);",
            )
            .unwrap();
        app_db
            .execute(
                "INSERT INTO __konae_notify_intents VALUES ('intent-transfer', ?1, 'handed_off', 1)",
                [json!({"results":{}}).to_string()],
            )
            .unwrap();
        drop(app_db);

        let notice = Notice {
            recipient: "owner@example.test",
            scope: &scope,
            creator: "creator-a",
            app_name: "Tasks",
            action: "tasks.changed",
            subject: "Changed",
            text: "A row changed",
            html: "<p>A row changed</p>",
            account_id: None,
            intent_id: Some("intent-transfer"),
        };
        fixture.queue().record_notice_intent(&notice).unwrap();
        let blocked = crate::notify::prepare_transfer(&fixture.state, &fixture.app.id).unwrap_err();
        assert!(blocked.to_string().contains("remain pending in mail.sqlite"), "{blocked}");
        let stale_package = fixture.root.join("stale-package.sqlite");
        std::fs::copy(&database, &stale_package).unwrap();
        let stale = crate::notify::validate_imported_intents(&stale_package, &fixture.app.id).unwrap_err();
        assert!(stale.to_string().contains("unconfirmed mail receipt"), "{stale}");
        let stale = crate::notify::resume_imported_intents(&stale_package, &fixture.app.id).unwrap_err();
        assert!(stale.to_string().contains("unconfirmed mail receipt"), "{stale}");

        fixture.queue().run_once().await.unwrap();
        assert_eq!(fixture.jobs()[0].1, "failed");
        assert_eq!(fixture.jobs()[0].4.as_deref(), Some("delivery-uncertain"));
        let reflected: Option<String> = fixture
            .db()
            .query_row("SELECT reflected_result FROM notice_receipts WHERE intent_id='intent-transfer'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(reflected.as_deref(), Some("uncertain"));
        let observed_app_db = Connection::open(&database).unwrap();
        let before_idle_tick: i64 = observed_app_db.query_row("PRAGMA data_version", [], |row| row.get(0)).unwrap();
        fixture.queue().run_once().await.unwrap();
        let after_idle_tick: i64 = observed_app_db.query_row("PRAGMA data_version", [], |row| row.get(0)).unwrap();
        assert_eq!(after_idle_tick, before_idle_tick, "an idle tick must not rewrite reflected app intents");
        crate::notify::prepare_transfer(&fixture.state, &fixture.app.id).unwrap();

        let snapshot = fixture.root.join("transfer-snapshot");
        let blobs = crate::file_store::BlockingFiles::new(
            Arc::new(crate::file_store::LocalFolder::new(&fixture.root)),
            &fixture.app.id,
        );
        crate::app_folders::package::snapshot(&live, &snapshot, &blobs, &fixture.app.modules).unwrap();
        crate::notify::validate_imported_intents(&snapshot.join("database.sqlite"), &fixture.app.id).unwrap();
        let restored = fixture.root.join("restored-app").join("database.sqlite");
        std::fs::create_dir_all(restored.parent().unwrap()).unwrap();
        std::fs::copy(snapshot.join("database.sqlite"), &restored).unwrap();
        crate::notify::resume_imported_intents(&restored, &fixture.app.id).unwrap();

        let restored_db = Connection::open(&restored).unwrap();
        let (state, payload): (String, String) = restored_db
            .query_row("SELECT state,payload_json FROM __konae_notify_intents WHERE id='intent-transfer'", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(state, "handed_off");
        assert_eq!(serde_json::from_str::<Value>(&payload).unwrap()["results"]["owner@example.test"], "uncertain");
        fixture.queue().run_once().await.unwrap();
        assert!(transport.sent().is_empty(), "an uncertain SMTP result must never be retried automatically");
        assert_eq!(fixture.jobs()[0].1, "failed");
        assert_eq!(fixture.jobs()[0].4.as_deref(), Some("delivery-uncertain"));
    }

    #[tokio::test]
    async fn a_broken_app_receipt_does_not_stop_other_apps_from_sending() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        let make_app_db = |app: &Deployment, intent: Option<&str>| {
            let path = crate::layout::database(&fixture.root, &app.id);
            let db = Connection::open(path).unwrap();
            db.execute_batch(
                "CREATE TABLE __konae_notify_intents (id TEXT PRIMARY KEY, payload_json TEXT NOT NULL,
                   state TEXT NOT NULL CHECK(state IN ('pending','handed_off','paused')), created_at INTEGER NOT NULL);",
            ).unwrap();
            if let Some(intent) = intent {
                db.execute(
                    "INSERT INTO __konae_notify_intents VALUES (?1, '{\"results\":{}}', 'handed_off', 1)",
                    [intent],
                )
                .unwrap();
            }
        };
        make_app_db(&fixture.app, None);
        make_app_db(&fixture.other, Some("healthy-intent"));

        let broken_scope = format!("deployment:{}", fixture.app.id);
        let broken = Notice {
            recipient: "owner@example.test",
            scope: &broken_scope,
            creator: "creator-a",
            app_name: "Tasks",
            action: "tasks.changed",
            subject: "Broken app",
            text: "Still send",
            html: "<p>Still send</p>",
            account_id: None,
            intent_id: Some("missing-intent"),
        };
        fixture.queue().record_notice_intent(&broken).unwrap();
        let healthy_scope = format!("deployment:{}", fixture.other.id);
        let healthy = Notice {
            recipient: "other@example.test",
            scope: &healthy_scope,
            creator: "creator-a",
            app_name: "Notes",
            action: "notes.changed",
            subject: "Healthy app",
            text: "Send too",
            html: "<p>Send too</p>",
            account_id: None,
            intent_id: Some("healthy-intent"),
        };
        fixture.queue().record_notice_intent(&healthy).unwrap();

        assert_eq!(fixture.queue().run_once().await.unwrap(), 2);
        assert_eq!(transport.sent().len(), 2, "receipt failure for one app must not halt the queue");
        let reflected: Option<String> = fixture
            .db()
            .query_row("SELECT reflected_result FROM notice_receipts WHERE intent_id='healthy-intent'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(reflected.as_deref(), Some("accepted"));
        let missing_reflection: Option<String> = fixture
            .db()
            .query_row("SELECT reflected_result FROM notice_receipts WHERE intent_id='missing-intent'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(missing_reflection, None, "a failed app mirror must remain recoverable");
    }

    fn pending_notices(db: &Connection, count: usize, next_attempt_at: i64) -> Result<()> {
        db.execute(
            "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i < ?1)
             INSERT INTO jobs(id, purpose, recipient, scope, app_name, token_hash, link_expires_at,
                              state, next_attempt_at, created_at, updated_at)
             SELECT 'job-' || i, 'notify', 'owner@example.test', 'deployment:a', 'Tasks', '', 0,
                    'pending', ?2, 1, 1 FROM n",
            params![count, next_attempt_at],
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn due_mail_respects_protected_scopes_and_expired_smtp_leases() -> Result<()> {
        let fixture = fixture(Scripted::new()).await;
        let db = fixture.db();
        let other = fixture.queue();
        let smtp = queue_in(&fixture.root, scripted_as(Scripted::new(), "smtp"), Limits::default());
        let protected = Some("deployment:other");
        pending_notices(&db, 1, 100)?;
        assert!(!other.has_due_jobs(99, None)?);
        assert!(other.has_due_jobs(100, None)?);
        assert!(!other.has_due_jobs(100, protected)?);
        db.execute("UPDATE jobs SET leased_until=120", [])?;
        assert!(!smtp.has_due_jobs(120, None)?);
        assert!(other.has_due_jobs(121, None)?);
        db.execute("UPDATE jobs SET next_attempt_at=200", [])?;
        assert!(!other.has_due_jobs(121, None)?);
        assert!(smtp.has_due_jobs(121, None)?);
        assert!(!smtp.has_due_jobs(121, protected)?);
        db.execute("UPDATE jobs SET purpose='invitation'", [])?;
        assert!(!smtp.has_due_jobs(121, None)?);
        db.execute("UPDATE jobs SET purpose='notify', state='failed'", [])?;
        assert!(!smtp.has_due_jobs(201, None)?);
        Ok(())
    }

    #[tokio::test]
    async fn mail_deadlines_match_job_and_receipt_eligibility() -> Result<()> {
        let fixture = fixture(Scripted::new()).await;
        let db = fixture.db();
        let queue = fixture.queue();
        let smtp = queue_in(&fixture.root, scripted_as(Scripted::new(), "smtp"), Limits::default());
        let protected = Some("deployment:other");
        smtp.run_preflight().await;
        let check_job = |worker: &MailQueue, expected: i64| -> Result<()> {
            let at = worker.next_due_at()?.unwrap();
            assert_eq!(at, expected);
            assert!(worker.due_scopes(at - 1)?.is_empty());
            assert_eq!(worker.due_scopes(at)?, ["deployment:a"]);
            assert!(!worker.has_due_jobs(at - 1, None)?);
            assert!(worker.has_due_jobs(at, None)?);
            assert!(!worker.has_due_jobs(at, protected)?);
            Ok(())
        };
        pending_notices(&db, 1, 100)?;
        check_job(&queue, 100)?;
        db.execute("UPDATE jobs SET leased_until=120", [])?;
        check_job(&queue, 121)?;
        db.execute("UPDATE jobs SET next_attempt_at=200", [])?;
        check_job(&queue, 200)?;
        check_job(&smtp, 121)?;
        db.execute("UPDATE jobs SET purpose='invitation'", [])?;
        check_job(&smtp, 200)?;
        db.execute("UPDATE jobs SET purpose='notify',state='accepted'", [])?;
        db.execute(
            "INSERT INTO notice_receipts(intent_id,recipient,job_id,outcome,created_at,sync_after)
                    VALUES('intent','owner@example.test','job-1','queued',1,150)",
            [],
        )?;
        let at = queue.next_due_at()?.unwrap();
        assert_eq!(at, 150);
        assert!(queue.due_scopes(at - 1)?.is_empty());
        assert_eq!(queue.due_scopes(at)?, ["deployment:a"]);
        assert!(queue.notice_receipts_to_sync(None, at - 1)?.is_empty());
        assert!(queue.notice_receipts_to_sync(protected, at)?.is_empty());
        assert_eq!(queue.notice_receipts_to_sync(None, at)?[0].job_id, "job-1");
        Ok(())
    }

    #[tokio::test]
    async fn empty_and_finished_mail_have_no_deadline() -> Result<()> {
        let fixture = fixture(Scripted::new()).await;
        let queue = fixture.queue();
        assert_eq!(queue.next_due_at()?, None);
        let db = fixture.db();
        pending_notices(&db, 3, 100)?;
        db.execute_batch(
            "UPDATE jobs SET state=CASE id WHEN 'job-1' THEN 'accepted' WHEN 'job-2' THEN 'delivered' ELSE 'failed' END;
             INSERT INTO notice_receipts(intent_id,recipient,job_id,outcome,created_at,reflected_result)
             SELECT id,recipient,id,'queued',1,state FROM jobs;
             INSERT INTO notice_receipts(intent_id,recipient,outcome,created_at) VALUES('refused','owner','app-limit',1);"
        )?;
        assert_eq!(queue.next_due_at()?, None);
        Ok(())
    }

    #[tokio::test]
    async fn a_refused_sender_adds_a_deadline_even_without_mail() -> Result<()> {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        let queue = fixture.queue();
        *transport.preflight.lock().unwrap() = PreflightResult::Refused("pending".into());
        let checked = queue.run_preflight().await.checked_at.unwrap();
        assert_eq!(queue.next_due_at()?, Some(checked + PREFLIGHT_RETRY_MS));
        pending_notices(&fixture.db(), 1, checked)?;
        assert_eq!(queue.next_due_at()?, Some(checked));
        Ok(())
    }

    #[tokio::test]
    async fn an_smtp_sender_refusal_leaves_the_other_due_notices_pending() -> Result<()> {
        let transport = Scripted::new();
        let fixture = fixture(scripted_as(transport.clone(), "smtp")).await;
        for intent in ["first", "second"] {
            fixture.queue().record_notice_intent(&Notice {
                recipient: "owner@example.test",
                scope: &format!("deployment:{}", fixture.app.id),
                creator: "creator-a",
                app_name: "Tasks",
                action: "tasks.changed",
                subject: "Changed",
                text: "A row changed",
                html: "<p>A row changed</p>",
                account_id: None,
                intent_id: Some(intent),
            })?;
        }
        transport.then(SendOutcome::SenderRefused("the sender is not verified".into()));

        fixture.queue().run_once().await?;
        fixture.queue().run_preflight().await;
        fixture.db().execute("UPDATE jobs SET leased_until=1 WHERE leased_until IS NOT NULL", [])?;
        fixture.due_now();
        fixture.queue().run_once().await?;

        let states: Vec<_> = fixture.jobs().into_iter().map(|job| (job.1, job.4)).collect();
        assert_eq!(transport.sent().len(), 2, "{states:?}");
        Ok(())
    }

    #[tokio::test]
    async fn an_smtp_server_that_repeats_its_reply_accepts_every_message() {
        let (received, port) = fake_smtp().await;
        let fixture = fixture(Arc::new(SmtpTransport::new("127.0.0.1", port, SmtpTls::None, None).unwrap())).await;
        for email in ["first@example.test", "second@example.test"] {
            fixture.signup(&fixture.app, email).await.unwrap();
        }

        assert_eq!(fixture.queue().run_once().await.unwrap(), 2);

        assert!(fixture.jobs().iter().all(|job| job.1 == "accepted"), "{:?}", fixture.jobs());
        assert_eq!(received.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    #[ignore = "measures mail queue polling and lease writes"]
    async fn bench_round5_maildue() -> Result<()> {
        let allowed = Some("deployment:a");
        for (case, transport, count, due) in [
            ("small", "scripted", 8, false),
            ("future_10000", "scripted", 10_000, false),
            ("smtp_future_10000", "smtp", 10_000, false),
            ("smtp_due_10000", "smtp", 10_000, true),
        ] {
            let fixture = fixture(scripted_as(Scripted::new(), transport)).await;
            let queue = fixture.queue();
            let at = now();
            pending_notices(&fixture.db(), count, at + DAY_MS)?;
            if due {
                fixture.db().execute("UPDATE jobs SET next_attempt_at=?1 WHERE id='job-1'", [at])?;
            }
            let mut samples = Vec::new();
            for run in 0..36 {
                let start = std::time::Instant::now();
                let ready = queue.has_due_jobs(at, allowed)?;
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(ready, due);
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("maildue case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }

        let fixture = fixture(Scripted::new()).await;
        let queue = fixture.queue();
        pending_notices(&fixture.db(), BATCH, 0)?;
        let mut samples = Vec::new();
        for run in 0..36 {
            fixture.db().execute("UPDATE jobs SET leased_until=NULL, attempts=0", [])?;
            let start = std::time::Instant::now();
            for _ in 0..BATCH {
                assert!(queue.claim(allowed)?.is_some());
            }
            let elapsed = start.elapsed().as_nanos();
            if run >= 5 {
                samples.push(elapsed);
            }
        }
        samples.sort_unstable();
        eprintln!("maildue case=claim_20 n=31 p50={} p95={} ns", samples[15], samples[29]);
        Ok(())
    }

    #[tokio::test]
    async fn a_restarted_smtp_worker_keeps_an_expired_inflight_notice_uncertain() {
        let transport = Scripted::new();
        let fixture = fixture_with(scripted_as(transport.clone(), "smtp"), Limits::default()).await;
        let scope = format!("deployment:{}", fixture.app.id);
        let notice = Notice {
            recipient: "owner@example.test",
            scope: &scope,
            creator: "creator-a",
            app_name: "Tasks",
            action: "tasks.changed",
            subject: "Changed",
            text: "A row changed",
            html: "<p>A row changed</p>",
            account_id: None,
            intent_id: Some("intent-crashed-send"),
        };
        fixture.queue().record_notice_intent(&notice).unwrap();
        assert!(fixture.queue().claim(None).unwrap().is_some(), "the first worker acquired the job before stopping");
        fixture.db().execute("UPDATE jobs SET leased_until=1 WHERE purpose='notify'", []).unwrap();
        assert_eq!(fixture.queue().run_once().await.unwrap(), 0);
        assert!(transport.sent().is_empty(), "the restarted SMTP worker must not resend an unacknowledged message");
        let result: (String, String) = fixture
            .db()
            .query_row("SELECT state,error_kind FROM jobs WHERE purpose='notify'", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(result, ("failed".into(), "delivery-uncertain".into()));
    }

    #[tokio::test]
    async fn intent_delivery_uses_the_local_testbox_transport() {
        let root = std::env::temp_dir().join(format!("konae-notify-testbox-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let mailbox = root.join(TEST_MAILBOX_FILE);
        let transport: Arc<dyn Transport> = Arc::new(DevelopmentTransport(DevelopmentMailbox::new(mailbox.clone())));
        let queue = Arc::new(
            MailQueue::open(
                &root,
                transport,
                "Konae <konae@localhost>",
                SECRET,
                Limits::default(),
                Duration::from_millis(50),
            )
            .unwrap(),
        );
        queue.run_preflight().await;
        let notice = intent_notice("owner@example.test", "intent-testbox", None);
        queue.record_notice_intent(&notice).unwrap();
        queue.run_once().await.unwrap();
        let lines = std::fs::read_to_string(&mailbox).unwrap();
        assert!(lines.contains("owner@example.test") && lines.contains("A row changed"));
        let _ = std::fs::remove_dir_all(root);
    }

    async fn notify_rows(fixture: &Fixture, rows: &[Value]) {
        let program: ActionProgram = serde_json::from_value(json!({"version": 1, "actions": {
            "tasks.remind": {"kind": "mutation", "access": "authenticated", "schedule": {"daily": "07:00"},
                "statement": "UPDATE tasks SET reminded_at = ?1 WHERE reminded_at IS NULL",
                "bindings": [{"source": "kernel", "field": "now"}],
                "notify": {"to": {"column": "assignee"}, "changes": ["title"],
                    "subject": "{changes.count} due", "body": "Due at {kernel.now}:\n{changes}"}}
        }}))
        .unwrap();
        let rows: Vec<serde_json::Map<String, Value>> =
            rows.iter().map(|row| row.as_object().unwrap().clone()).collect();
        let caller = crate::notify::Caller { account: None, actor_id: None };
        let changed = crate::notify::Changed { count: rows.len() as u64, rows: &rows, now: 1_793_948_400_000 };
        crate::notify::record(
            &fixture.state,
            &fixture.app,
            "tasks.remind",
            &program.actions["tasks.remind"],
            &json!({}),
            caller,
            changed,
        )
        .await;
    }

    #[tokio::test]
    async fn a_column_notice_reaches_each_verified_account_with_only_its_rows() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        notice_accounts(&fixture);
        notify_rows(
            &fixture,
            &[
                json!({"title": "Water plants", "assignee": "ana"}),
                json!({"title": "File taxes", "assignee": "ben"}),
                json!({"title": "Call mum", "assignee": "ana"}),
                json!({"title": "Fix bike", "assignee": "cy"}),
                json!({"title": "Pay rent", "assignee": "eve@example.test"}),
                json!({"title": "Nobody's", "assignee": null}),
            ],
        )
        .await;
        fixture.queue().run_once().await.unwrap();
        let sent = transport.sent();
        assert_eq!(sent.iter().map(|email| email.to.as_str()).collect::<Vec<_>>(), vec!["ana@example.test"]);
        assert_eq!(sent[0].subject, "2 due");
        assert!(
            sent[0].text.starts_with("Due at 2026-11-06 07:00 UTC:\n- Water plants\n- Call mum\n"),
            "{}",
            sent[0].text
        );
        assert!(!sent[0].text.contains("File taxes") && !sent[0].text.contains("Pay rent"));
        assert_eq!(
            notice_usage(&fixture),
            vec![("tasks.remind: not-a-verified-account".into(), 3), ("tasks.remind: queued".into(), 1),]
        );
    }

    #[tokio::test]
    async fn a_run_writes_to_at_most_fifty_accounts_and_counts_the_rest() {
        let fixture = fixture(Scripted::new()).await;
        notice_accounts(&fixture);
        let rows: Vec<Value> =
            (0..52).map(|index| json!({"title": "t", "assignee": format!("member-{index:02}")})).collect();
        notify_rows(&fixture, &rows).await;
        assert_eq!(
            notice_usage(&fixture),
            vec![("tasks.remind: not-a-verified-account".into(), 50), ("tasks.remind: recipient-cap".into(), 2),]
        );
    }

    #[tokio::test]
    async fn notices_read_lists_one_apps_notices_newest_first_without_the_recipient() {
        let fixture = fixture(Scripted::new()).await;
        notice_accounts(&fixture);
        notify(&fixture, "alerts.raise", json!({"title": "First"}), None).await;
        notify(&fixture, "bookings.create", json!({"room": "Oak"}), Some("ana")).await;
        let read = |deployment: &Deployment, cursor: Option<&str>| {
            let a = match cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let (state, deployment) = (&fixture.state, deployment.clone());
            async move { notices_tool(state, &deployment, &a).await }
        };
        let page = read(&fixture.app, None).await.unwrap();
        let notices = page["notices"].as_array().unwrap();
        assert_eq!(
            notices.iter().map(|n| n["action"].as_str().unwrap()).collect::<Vec<_>>(),
            ["bookings.create", "alerts.raise"]
        );
        assert!(notices.iter().all(|n| n["state"] == "pending"
            && n["attempts"] == 0
            && n["errorKind"].is_null()
            && n["nextAttemptAt"].is_i64()));
        assert!(!page.to_string().contains("@example.test"), "the read names no recipient");
        assert!(page["nextCursor"].is_null());
        assert_eq!(read(&fixture.other, None).await.unwrap()["notices"], json!([]), "another app's notices stay out");
        assert_eq!(
            read(&fixture.app, Some("x")).await.unwrap_err().to_string(),
            "Invalid cursor. Pass back the nextCursor of an earlier page."
        );
        fixture.queue().run_once().await.unwrap();
        let sent = read(&fixture.app, None).await.unwrap();
        assert!(
            sent["notices"]
                .as_array()
                .unwrap()
                .iter()
                .all(|n| n["state"] == "accepted" && n["nextAttemptAt"].is_null())
        );
    }

    #[tokio::test]
    async fn a_notice_without_a_proven_address_stores_nothing_and_says_why() {
        let fixture = fixture(Scripted::new()).await;
        let program = notice_program();
        let without = Deployment { contact_email: None, ..fixture.app.clone() };
        let changed = crate::notify::Changed { count: 1, rows: &[], now: 0 };
        let caller = crate::notify::Caller { account: None, actor_id: None };
        crate::notify::record(
            &fixture.state,
            &without,
            "alerts.raise",
            &program.actions["alerts.raise"],
            &json!({"title": "No owner email yet"}),
            caller,
            changed,
        )
        .await;
        notice_accounts(&fixture);
        notify(&fixture, "bookings.create", json!({"room": "Oak"}), Some("ben")).await;
        notify(&fixture, "bookings.create", json!({"room": "Oak"}), Some("cy")).await;
        notify(&fixture, "bookings.create", json!({"room": "Oak"}), None).await;
        assert!(fixture.jobs().is_empty());
        assert_eq!(
            notice_usage(&fixture),
            vec![
                ("alerts.raise: owner-has-no-email".into(), 1),
                ("bookings.create: no-account".into(), 1),
                ("bookings.create: unverified-email".into(), 2),
            ]
        );
    }

    #[tokio::test]
    async fn a_notice_while_the_sender_is_refused_is_recorded_failed_and_never_sent() {
        let transport = Scripted::new();
        *transport.preflight.lock().unwrap() = PreflightResult::Refused("The sender domain is not verified.".into());
        let fixture = fixture(transport.clone()).await;
        notice_accounts(&fixture);
        notify(&fixture, "alerts.raise", json!({"title": "Down"}), None).await;
        let jobs = fixture.jobs();
        assert_eq!(jobs.len(), 1);
        assert_eq!((jobs[0].1.as_str(), jobs[0].4.as_deref(), jobs[0].5), ("failed", Some("sender-not-ready"), false));
        *transport.preflight.lock().unwrap() = PreflightResult::Ready;
        fixture.queue().run_preflight().await;
        fixture.queue().run_once().await.unwrap();
        assert!(transport.sent().is_empty(), "a notice refused while the sender was down is not sent later");
        let status = fixture.queue().status().unwrap();
        assert_eq!(status["queue"]["lastFailure"]["kind"], "sender-not-ready");
        assert_eq!(status["queue"]["lastFailure"]["purpose"], "notify");
        assert_eq!(notice_usage(&fixture), vec![("alerts.raise: sender-not-ready".into(), 1)]);
    }

    #[tokio::test]
    async fn notices_have_their_own_budgets_and_never_use_up_account_email() {
        let limits = Limits {
            recipient_per_minute: 100,
            app_per_day: 2,
            notify_app_per_day: 3,
            notify_recipient_per_day: 2,
            ..Limits::default()
        };
        let fixture = fixture_with(Scripted::new(), limits).await;
        notice_accounts(&fixture);
        for _ in 0..3 {
            notify(&fixture, "bookings.create", json!({"room": "Oak"}), Some("ana")).await;
        }
        for _ in 0..2 {
            notify(&fixture, "alerts.raise", json!({"title": "x"}), None).await;
        }
        assert_eq!(fixture.jobs().len(), 3);
        fixture.signup(&fixture.app, "one@example.test").await.unwrap();
        fixture.signup(&fixture.app, "two@example.test").await.unwrap();
        assert!(matches!(fixture.signup(&fixture.app, "three@example.test").await, Err(AuthError::MailLimit(_))));
        assert_eq!(
            notice_usage(&fixture),
            vec![
                ("alerts.raise: app-limit".into(), 1),
                ("alerts.raise: queued".into(), 1),
                ("bookings.create: queued".into(), 2),
                ("bookings.create: recipient-limit".into(), 1),
            ]
        );

        let creator = fixture_with(Scripted::new(), Limits { notify_owner_per_day: 1, ..Limits::default() }).await;
        notice_accounts(&creator);
        notify(&creator, "alerts.raise", json!({"title": "x"}), None).await;
        notify(&creator, "alerts.raise", json!({"title": "y"}), None).await;
        let installation = fixture_with(Scripted::new(), Limits { installation_per_day: 1, ..Limits::default() }).await;
        notice_accounts(&installation);
        installation.signup(&installation.other, "someone@example.test").await.unwrap();
        notify(&installation, "alerts.raise", json!({"title": "x"}), None).await;
        assert_eq!(
            notice_usage(&creator),
            vec![("alerts.raise: creator-limit".into(), 1), ("alerts.raise: queued".into(), 1)]
        );
        assert_eq!(notice_usage(&installation), vec![("alerts.raise: installation-limit".into(), 1)]);
    }

    #[tokio::test]
    async fn a_notice_older_than_a_day_fails_instead_of_arriving_late() {
        let transport = Scripted::new();
        let fixture = fixture(transport.clone()).await;
        notice_accounts(&fixture);
        notify(&fixture, "alerts.raise", json!({"title": "Late"}), None).await;
        fixture.db().execute("UPDATE jobs SET link_expires_at = 1", []).unwrap();
        fixture.queue().run_once().await.unwrap();
        assert!(transport.sent().is_empty());
        let job = fixture.jobs()[0].clone();
        assert_eq!((job.1.as_str(), job.4.as_deref(), job.5), ("failed", Some("notice-expired"), false));
    }

    #[tokio::test]
    async fn a_queue_without_a_transport_records_no_transport() {
        let mut fixture = fixture(Scripted::new()).await;
        fixture.state.accounts.queue = None;
        notice_accounts(&fixture);
        notify(&fixture, "alerts.raise", json!({"title": "x"}), None).await;
        assert_eq!(notice_usage(&fixture), vec![("alerts.raise: no-transport".into(), 1)]);
    }

    #[test]
    fn a_queue_from_before_notices_is_rebuilt_with_its_jobs() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE jobs (id TEXT PRIMARY KEY,
               purpose TEXT NOT NULL CHECK (purpose IN ('verification', 'invitation', 'recovery')),
               recipient TEXT NOT NULL, scope TEXT NOT NULL, creator TEXT, app_name TEXT NOT NULL, token_hash TEXT NOT NULL,
               link_nonce BLOB, link_sealed BLOB, link_expires_at INTEGER NOT NULL,
               state TEXT NOT NULL CHECK (state IN ('pending', 'accepted', 'delivered', 'failed')),
               attempts INTEGER NOT NULL DEFAULT 0, next_attempt_at INTEGER NOT NULL, leased_until INTEGER,
               provider_id TEXT UNIQUE, error_kind TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, inviter TEXT);
             INSERT INTO jobs (id, purpose, recipient, scope, app_name, token_hash, link_expires_at, state, next_attempt_at, created_at, updated_at, inviter, provider_id)
               VALUES ('old', 'invitation', 'a@example.test', 'deployment:x', 'Tasks', 'h', 1, 'accepted', 1, 1, 1, 'o@example.test', 'p-1');",
).unwrap();
        assert!(db.execute("INSERT INTO jobs (id, purpose, recipient, scope, app_name, token_hash, link_expires_at, state, next_attempt_at, created_at, updated_at) VALUES ('n', 'notify', 'a', 's', 'T', '', 1, 'pending', 1, 1, 1)", []).is_err());
        install(&db).unwrap();
        install(&db).unwrap();
        let kept: (String, String, String) = db
            .query_row("SELECT purpose, inviter, provider_id FROM jobs WHERE id = 'old'", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
        assert_eq!(kept, ("invitation".into(), "o@example.test".into(), "p-1".into()));
        db.execute("INSERT INTO jobs (id, purpose, recipient, scope, app_name, token_hash, link_expires_at, state, next_attempt_at, created_at, updated_at, action) VALUES ('n', 'notify', 'a', 's', 'T', '', 1, 'pending', 1, 1, 1, 'alerts.raise')", []).unwrap();
        assert!(db.execute("INSERT INTO jobs (id, purpose, recipient, scope, app_name, token_hash, link_expires_at, state, next_attempt_at, created_at, updated_at) VALUES ('x', 'marketing', 'a', 's', 'T', '', 1, 'pending', 1, 1, 1)", []).is_err());
        let indexes: i64 = db
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name LIKE 'jobs_%'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(indexes, 4);
    }
}
