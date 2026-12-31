use std::{
    error::Error,
    fmt,
    path::{Path, PathBuf},
};

#[cfg(test)]
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use uuid::Uuid;

mod password;

pub(super) use password::check_password;
#[cfg(test)]
use password::{
    DUMMY_PASSWORD_HASH, PASSWORD_HASH_BYTES, PASSWORD_SALT_BYTES, hash_password, parse_password_hash, verify_password,
};
pub use password::{NO_PASSWORD, NewAccount, NewPassword, is_stored_password_hash, validate_password};
use password::{StoredLogin, VerifiedPassword, unusable_password_hash};

/// How long a session lasts without use.
pub(super) const SESSION_TTL_SECONDS: i64 = 7 * 24 * 60 * 60;
/// Renewing on every request would write to the identity database on every request.
const SESSION_RENEWAL_SECONDS: i64 = 24 * 60 * 60;
/// The longest a browser keeps a cookie. The Kernel's record ends the session, not the cookie.
pub(super) const SESSION_COOKIE_SECONDS: i64 = 400 * 24 * 60 * 60;
const MAX_SESSIONS_PER_ACCOUNT: i64 = 20;
pub const VERIFICATION_TTL_SECONDS: i64 = 24 * 60 * 60;
pub const INVITATION_TTL_SECONDS: i64 = 7 * 24 * 60 * 60;
pub const RECOVERY_TTL_SECONDS: i64 = 30 * 60;
const MAX_EMAIL_BYTES: usize = 254;
pub const MAX_IDENTITY_DATABASE_BYTES: u64 = 64 * 1024 * 1024;

pub fn deployment_scope(deployment_id: &str) -> String {
    format!("deployment:{deployment_id}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verification {
    Local,
    Required,
}

impl Verification {
    pub fn from_env() -> Result<Self, String> {
        match std::env::var("KONAE_ACCOUNT_VERIFICATION").as_deref() {
            Err(_) | Ok("") | Ok("local") => Ok(Self::Local),
            Ok("required") => Ok(Self::Required),
            Ok(other) => Err(format!("KONAE_ACCOUNT_VERIFICATION={other} is not valid. Use required or local.")),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Required => "required",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Purpose {
    Verification,
    Invitation,
    Recovery,
}

impl Purpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verification => "verification",
            Self::Invitation => "invitation",
            Self::Recovery => "recovery",
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IssuedChallenge {
    #[serde(skip)]
    pub user_id: String,
    pub token: String,
    pub email: String,
    pub purpose: Purpose,
    pub scope: String,
    pub expires_at: i64,
}

pub fn is_suspended(db: &Connection, user: &str) -> anyhow::Result<bool> {
    Ok(db.query_row("SELECT state='suspended' FROM app_users WHERE id=?1", [user], |row| row.get(0))?)
}

pub fn restore_suspension(db: &Connection, user: &str) -> anyhow::Result<usize> {
    let mut changed =
        db.execute("UPDATE app_users SET state='suspended' WHERE id=?1 AND state<>'suspended'", [user])?;
    changed += delete_user_sessions(db, user)?;
    if crate::table_exists(db, "account_challenges")? {
        changed += delete_pending_challenges(db, user)?;
    }
    Ok(changed)
}

fn delete_user_sessions(db: &Connection, user: &str) -> rusqlite::Result<usize> {
    db.execute("DELETE FROM app_sessions WHERE user_id = ?1", [user])
}

fn delete_pending_challenges(db: &Connection, user: &str) -> rusqlite::Result<usize> {
    db.execute("DELETE FROM account_challenges WHERE user_id = ?1 AND consumed_at IS NULL", [user])
}

struct PendingChallenge {
    user_id: String,
    email: String,
    state: String,
}

pub trait ChallengeOutbox {
    fn database(&self) -> &Path;
    fn record(&self, transaction: &Connection, challenge: &IssuedChallenge, token_hash: &str) -> Result<(), AuthError>;
}

pub struct AuthService {
    path: PathBuf,
    scope: String,
    verification: Verification,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthUser {
    pub user_id: String,
    pub name: String,
    pub entered_by: Option<String>,
}

impl Serialize for AuthUser {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut user = serializer.serialize_struct("AuthUser", 3)?;
        user.serialize_field("userId", &self.user_id)?;
        user.serialize_field("name", &self.name)?;
        user.serialize_field("role", "member")?;
        user.end()
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuthSession {
    pub token: String,
    pub user: AuthUser,
    pub expires_at: i64,
}

#[derive(Debug)]
pub enum AuthError {
    InvalidEmail,
    InvalidCursor,
    WeakPassword,
    InvalidCredentials,
    EmailTaken,
    AccountPending,
    AccountSuspended,
    AccountExists,
    InvalidChallenge,
    SignupClosed,
    MailUnavailable,
    MailLimit(String),
    MailBlocked(String),
    VerificationRequired,
    AdmissionRefused(&'static str),
    InvitedEmailDiffers,
    Storage(rusqlite::Error),
    PasswordHash,
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEmail => write!(f, "Enter a valid email address."),
            Self::InvalidCursor => write!(f, "Invalid cursor. Pass back the nextCursor of an earlier page."),
            Self::WeakPassword => write!(f, "Password must contain 8 to 1024 bytes."),
            Self::InvalidCredentials => write!(f, "Email or password is incorrect."),
            Self::EmailTaken => write!(f, "An account with that email already exists."),
            Self::AccountPending => {
                write!(f, "Confirm your email before signing in. Use the link we sent, or ask for a new one.")
            }
            Self::AccountSuspended => write!(f, "This account is suspended."),
            Self::AccountExists => {
                write!(f, "This email already has an account on this app. Sign in with its password instead.")
            }
            Self::InvalidChallenge => write!(f, "This link is invalid, expired or already used."),
            Self::MailUnavailable => {
                write!(f, "Email is not configured on this installation, so it cannot send account links.")
            }
            Self::MailLimit(message) | Self::MailBlocked(message) => write!(f, "{message}"),
            Self::SignupClosed => {
                write!(f, "This app is not accepting new accounts for this email address.")
            }
            Self::VerificationRequired => {
                write!(f, "New accounts on this installation must confirm their email.")
            }
            Self::AdmissionRefused(message) => write!(f, "{message}"),
            Self::InvitedEmailDiffers => write!(
                f,
                "This invitation is for another email. Continue with the Google account of the invited email."
            ),
            Self::Storage(_) | Self::PasswordHash => write!(f, "Authentication storage failed."),
        }
    }
}

impl Error for AuthError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for AuthError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error)
    }
}

pub(super) fn account_state(db: &Connection, email: &str) -> rusqlite::Result<Option<(String, String)>> {
    db.query_row("SELECT id, state FROM app_users WHERE email = ?1 COLLATE NOCASE", [email], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })
    .optional()
}

pub(super) fn insert_pending_account(db: &Connection, email: &str) -> rusqlite::Result<String> {
    let id = Uuid::new_v4().to_string();
    db.execute(
        "INSERT INTO app_users (id, email, password_hash, created_at, state) VALUES (?1, ?2, ?3, ?4, 'pending')",
        params![id, email, NO_PASSWORD, now_seconds()],
    )?;
    Ok(id)
}

impl AuthService {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, AuthError> {
        Self::install(path, "", Verification::Local, false)
    }

    pub fn open_in(path: impl AsRef<Path>, scope: &str, verification: Verification) -> Result<Self, AuthError> {
        Self::install(path, scope, verification, true)
    }

    fn install(
        path: impl AsRef<Path>,
        scope: &str,
        verification: Verification,
        apply_mode: bool,
    ) -> Result<Self, AuthError> {
        let service = Self { path: path.as_ref().to_path_buf(), scope: scope.to_owned(), verification };
        let mut connection = service.connection()?;
        connection.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS app_users (
               id TEXT PRIMARY KEY,
               email TEXT NOT NULL UNIQUE COLLATE NOCASE,
               password_hash TEXT NOT NULL,
               created_at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS app_sessions (
               token_hash TEXT PRIMARY KEY,
               user_id TEXT NOT NULL REFERENCES app_users(id) ON DELETE CASCADE,
               expires_at INTEGER NOT NULL,
               entered_by TEXT);
             CREATE INDEX IF NOT EXISTS app_sessions_expiry ON app_sessions(expires_at);
             CREATE TABLE IF NOT EXISTS entry_links (
               token_hash TEXT PRIMARY KEY,
               user_id TEXT NOT NULL REFERENCES app_users(id) ON DELETE CASCADE,
               entered_by TEXT NOT NULL,
               expires_at INTEGER NOT NULL
             );",
        )?;
        migrate(
            &mut connection,
            apply_mode.then_some(verification),
            scope.starts_with("deployment:")
                || (!apply_mode
                    && service.path.file_name().is_none_or(|name| name != crate::installation::database::FILE)),
        )?;
        Ok(service)
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn signup(&self, email: &str, password: &str) -> Result<AuthSession, AuthError> {
        let account = NewAccount::prepare(email, password)?;
        self.create_account(account)
    }

    pub fn login(&self, email: &str, password: &str) -> Result<AuthSession, AuthError> {
        let stored = self.find_login(email, password)?;
        let verified = check_password(password, stored)?;
        self.start_password_session(verified)
    }

    pub fn create_account(&self, account: NewAccount) -> Result<AuthSession, AuthError> {
        self.create_account_admitted(account, |_, _| Ok(()))
    }

    pub fn create_account_admitted(
        &self,
        account: NewAccount,
        admit: impl FnOnce(&Connection, Option<&str>) -> Result<(), AuthError>,
    ) -> Result<AuthSession, AuthError> {
        if self.verification == Verification::Required {
            return Err(AuthError::VerificationRequired);
        }
        let user = AuthUser { user_id: Uuid::new_v4().to_string(), name: account.email.clone(), entered_by: None };
        let mut connection = self.connection()?;
        let transaction = connection.transaction()?;
        let inserted = transaction.execute(
            "INSERT OR IGNORE INTO app_users (id, email, password_hash, created_at, state)
             VALUES (?1, ?2, ?3, ?4, 'active')",
            params![user.user_id, account.email, account.password_hash, now_seconds()],
        )?;
        if inserted == 0 {
            admit(&transaction, None)?;
            return Err(AuthError::EmailTaken);
        }
        admit(&transaction, Some(&user.user_id))?;
        let session = issue_session(&transaction, user)?;
        transaction.commit()?;
        Ok(session)
    }

    pub fn confirm_password(&self, user: &str, password: &str) -> Result<(), AuthError> {
        let email: String = self.connection()?.query_row(
            "SELECT email FROM app_users WHERE state='active' AND id=?1",
            [user],
            |row| row.get(0),
        )?;
        let verified = check_password(password, self.find_login(&email, password)?)?;
        if verified.0.user_id != user {
            return Err(AuthError::InvalidCredentials);
        }
        Ok(())
    }

    pub(super) fn find_login(&self, email: &str, password: &str) -> Result<Option<StoredLogin>, AuthError> {
        let email = normalize_email(email).map_err(|_| AuthError::InvalidCredentials)?;
        validate_password(password).map_err(|_| AuthError::InvalidCredentials)?;
        let connection = self.connection()?;
        let record = connection
            .query_row("SELECT id, password_hash FROM app_users WHERE email = ?1 COLLATE NOCASE", [&email], |row| {
                Ok(StoredLogin { user_id: row.get(0)?, password_hash: row.get(1)? })
            })
            .optional()?;
        Ok(record)
    }

    pub(super) fn start_password_session(&self, verified: VerifiedPassword) -> Result<AuthSession, AuthError> {
        let StoredLogin { user_id, password_hash } = verified.0;
        self.transaction(|tx| {
            let (name, state) = tx
                .query_row(
                    "SELECT email, state FROM app_users WHERE id=?1 AND email IS NOT NULL AND password_hash=?2",
                    params![user_id, password_hash],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?
                .ok_or(AuthError::InvalidCredentials)?;
            require_active(&state)?;
            issue_session(tx, AuthUser { user_id, name, entered_by: None })
        })
    }

    pub(super) fn redeem_entry(&self, token: &str) -> Result<AuthSession, AuthError> {
        self.transaction(|tx| {
            let Some((user_id, entered_by, expires_at)) = tx
                .query_row(
                    "DELETE FROM entry_links WHERE token_hash=?1 RETURNING user_id, entered_by, expires_at",
                    [hash_token(token)],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?)),
                )
                .optional()?
            else {
                return Ok(Err(AuthError::InvalidChallenge));
            };
            if expires_at <= now_seconds() {
                return Ok(Err(AuthError::InvalidChallenge));
            }
            let Some((name, state)) = tx
                .query_row("SELECT email, state FROM app_users WHERE id=?1 AND email IS NOT NULL", [&user_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .optional()?
            else {
                return Ok(Err(AuthError::InvalidChallenge));
            };
            if let Err(refusal) = require_active(&state) {
                return Ok(Err(refusal));
            }
            issue_session(tx, AuthUser { user_id, name, entered_by: Some(entered_by) }).map(Ok)
        })?
    }

    pub fn authenticate(&self, token: Option<&str>) -> Result<Option<AuthUser>, AuthError> {
        let Some(token) = token.filter(|value| value.len() <= 128 && !value.is_empty()) else {
            return Ok(None);
        };
        let token_hash = hash_token(token);
        let connection = self.connection()?;
        let record = connection
            .query_row(
                "SELECT u.id, coalesce(u.email,u.display_name), s.expires_at, s.entered_by
             FROM app_sessions s JOIN app_users u ON u.id = s.user_id
             WHERE s.token_hash = ?1 AND u.state = 'active'",
                [&token_hash],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((user_id, email, expires_at, entered_by)) = record else {
            return Ok(None);
        };
        if expires_at <= now_seconds() {
            connection.execute("DELETE FROM app_sessions WHERE token_hash = ?1", [&token_hash])?;
            return Ok(None);
        }
        Ok(Some(AuthUser { user_id, name: email, entered_by }))
    }

    pub fn logout(&self, token: Option<&str>) -> Result<(), AuthError> {
        let Some(token) = token.filter(|value| value.len() <= 128 && !value.is_empty()) else {
            return Ok(());
        };
        self.connection()?.execute("DELETE FROM app_sessions WHERE token_hash = ?1", [hash_token(token)])?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn request_signup(&self, email: &str) -> Result<Option<IssuedChallenge>, AuthError> {
        self.request_signup_with(email, None, |_, _| Ok(()))
    }

    #[allow(dead_code)]
    pub fn request_signup_admitted(
        &self,
        email: &str,
        admit: impl FnOnce(&Connection, Option<&str>) -> Result<(), AuthError>,
    ) -> Result<Option<IssuedChallenge>, AuthError> {
        self.request_signup_with(email, None, admit)
    }

    pub fn request_signup_with(
        &self,
        email: &str,
        outbox: Option<&dyn ChallengeOutbox>,
        admit: impl FnOnce(&Connection, Option<&str>) -> Result<(), AuthError>,
    ) -> Result<Option<IssuedChallenge>, AuthError> {
        let email = normalize_email(email)?;
        let mut connection = self.connection_with(outbox)?;
        let transaction = immediate(&mut connection)?;
        let existing = account_state(&transaction, &email)?;
        let user_id = match existing {
            Some((user_id, state)) if state == "pending" => user_id,
            Some(_) => {
                admit(&transaction, None)?;
                transaction.commit()?;
                return Ok(None);
            }
            None => insert_pending_account(&transaction, &email)?,
        };
        admit(&transaction, Some(&user_id))?;
        self.commit_challenge(transaction, &user_id, &email, Purpose::Verification, outbox).map(Some)
    }

    #[allow(dead_code)]
    pub fn request_recovery(&self, email: &str) -> Result<Option<IssuedChallenge>, AuthError> {
        self.request_recovery_with(email, None)
    }

    pub fn record_issued(&self, outbox: &dyn ChallengeOutbox, challenge: &IssuedChallenge) -> Result<(), AuthError> {
        let mut connection = self.connection_with(Some(outbox))?;
        let transaction = immediate(&mut connection)?;
        outbox.record(&transaction, challenge, &hash_token(&challenge.token))?;
        transaction.commit().map_err(AuthError::Storage)
    }

    pub fn request_recovery_with(
        &self,
        email: &str,
        outbox: Option<&dyn ChallengeOutbox>,
    ) -> Result<Option<IssuedChallenge>, AuthError> {
        let Ok(email) = normalize_email(email) else {
            return Ok(None);
        };
        let mut connection = self.connection_with(outbox)?;
        let transaction = immediate(&mut connection)?;
        let existing = account_state(&transaction, &email)?;
        let purpose = match existing.as_ref().map(|(_, state)| state.as_str()) {
            Some("active") => Purpose::Recovery,
            Some("pending") => Purpose::Verification,
            _ => return Ok(None),
        };
        let (user_id, _) = existing.unwrap();
        self.commit_challenge(transaction, &user_id, &email, purpose, outbox).map(Some)
    }

    pub(super) fn verify_by_owner(
        &self,
        user_id: &str,
        email: &str,
        policy: &super::SignupPolicy,
        replace_link: bool,
    ) -> anyhow::Result<Option<IssuedChallenge>> {
        use anyhow::ensure;
        ensure!(self.scope.starts_with("deployment:"), "Choose an app account.");
        self.change(|db| {
            let (state, verified, approved, unset): (String, bool, bool, bool) = db
                .query_row(
                    "SELECT state, verified_at IS NOT NULL, owner_verified_at IS NOT NULL, password_hash = ?3
                 FROM app_users WHERE id = ?1 AND email = ?2",
                    params![user_id, email, NO_PASSWORD],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?
                .ok_or_else(|| anyhow::anyhow!("Check the account ID and email in this app."))?;
            ensure!(state != "suspended", AuthError::AccountSuspended);
            ensure!(!verified, "This email is already verified.");
            if state == "pending" || (replace_link && unset) {
                ensure!(
                    !db.prepare("SELECT 1 FROM passkeys WHERE user_id=?1")?.exists([user_id])?,
                    "This account had a passkey. Send email verification instead."
                );
            }
            if replace_link {
                ensure!(
                    approved && unset && state == "active",
                    "Only an approved account without a password needs a setup link."
                );
            } else {
                ensure!(!approved, "The owner already verified this account.");
                let pending = state == "pending";
                if pending {
                    let invited: bool = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM app_invitations WHERE email=?1 AND state='pending')",
                        [email],
                        |row| row.get(0),
                    )?;
                    ensure!(
                        policy.allows(email) || (invited && policy.allows_invitation(email)),
                        AuthError::SignupClosed
                    );
                    db.execute(
                        "UPDATE app_invitations SET state='revoked', revoked_at=?2, token_hash=NULL
                         WHERE email=?1 AND state='pending'",
                        params![email, now_seconds()],
                    )?;
                    delete_user_sessions(db, user_id)?;
                }
                delete_pending_challenges(db, user_id)?;
                db.execute(
                    "UPDATE app_users SET state='active', owner_verified_at=?2,
                     password_hash=CASE WHEN state='pending' THEN ?3 ELSE password_hash END WHERE id=?1",
                    params![user_id, now_seconds(), NO_PASSWORD],
                )?;
                if !pending && !unset {
                    return Ok(None);
                }
            }
            Ok(Some(Self::issue_in(
                db,
                user_id,
                email,
                Purpose::Verification,
                &format!("setup:{}", self.scope),
                RECOVERY_TTL_SECONDS,
            )?))
        })
    }

    pub(super) fn set_initial_password(&self, token: &str, password: NewPassword) -> Result<AuthSession, AuthError> {
        let hash = hash_token(token);
        let now = now_seconds();
        self.transaction(|tx| {
            let (id, email): (String, String) = tx
                .query_row(
                    "SELECT u.id, u.email FROM account_challenges c JOIN app_users u ON u.id=c.user_id
                 WHERE c.token_hash=?1 AND c.scope=?2 AND c.purpose='verification'
                   AND c.consumed_at IS NULL AND c.expires_at>?3 AND u.email=c.email
                   AND u.state='active' AND u.owner_verified_at IS NOT NULL AND u.password_hash=?4
                   AND NOT EXISTS(SELECT 1 FROM passkeys k WHERE k.user_id=u.id)",
                    params![hash, format!("setup:{}", self.scope), now, NO_PASSWORD],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
                .ok_or(AuthError::InvalidChallenge)?;
            consume_challenge(tx, &hash, now)?;
            tx.execute("UPDATE app_users SET password_hash=?2 WHERE id=?1", params![id, password.hash])?;
            issue_session_after_challenge(tx, id, email)
        })
    }

    pub(super) fn request_app_verification(
        &self,
        user_id: &str,
        email: &str,
        policy: &super::SignupPolicy,
        outbox: Option<&dyn ChallengeOutbox>,
    ) -> Result<IssuedChallenge, AuthError> {
        let mut connection = self.connection_with(outbox)?;
        let tx = immediate(&mut connection)?;
        let state: Option<String> = tx
            .query_row(
                "SELECT state FROM app_users WHERE id = ?1 AND email = ?2 AND verified_at IS NULL",
                params![user_id, email],
                |row| row.get(0),
            )
            .optional()?;
        let purpose = match state.as_deref() {
            Some("pending") => {
                let invited: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM app_invitations WHERE email = ?1 AND state = 'pending')",
                    [email],
                    |row| row.get(0),
                )?;
                if invited {
                    return Err(AuthError::AdmissionRefused("Resend the pending invitation to verify this address."));
                }
                if !policy.allows(email) {
                    return Err(AuthError::SignupClosed);
                }
                Purpose::Verification
            }
            Some("active") => Purpose::Recovery,
            Some("suspended") => return Err(AuthError::AccountSuspended),
            _ => return Err(AuthError::AdmissionRefused("Choose an app account with an unverified email address.")),
        };
        self.commit_challenge(tx, user_id, email, purpose, outbox)
    }

    fn commit_challenge(
        &self,
        transaction: rusqlite::Transaction<'_>,
        user_id: &str,
        email: &str,
        purpose: Purpose,
        outbox: Option<&dyn ChallengeOutbox>,
    ) -> Result<IssuedChallenge, AuthError> {
        let challenge = self.issue_challenge(&transaction, user_id, email, purpose)?;
        if let Some(outbox) = outbox {
            outbox.record(&transaction, &challenge, &hash_token(&challenge.token))?;
        }
        transaction.commit()?;
        Ok(challenge)
    }

    pub fn complete_challenge(
        &self,
        purpose: Purpose,
        token: &str,
        password: NewPassword,
        admits: impl FnOnce(&str) -> bool,
    ) -> Result<AuthSession, AuthError> {
        if purpose == Purpose::Invitation {
            return Err(AuthError::InvalidChallenge);
        }
        self.complete_challenge_with(purpose, token, password, admits, |_, _, _| Ok(()))
    }

    pub fn complete_challenge_with(
        &self,
        purpose: Purpose,
        token: &str,
        password: NewPassword,
        admits: impl FnOnce(&str) -> bool,
        on_consumed: impl FnOnce(&Connection, &str, &str) -> Result<(), AuthError>,
    ) -> Result<AuthSession, AuthError> {
        if self.scope.is_empty() {
            return Err(AuthError::InvalidChallenge);
        }
        let token_hash = hash_token(token);
        let now = now_seconds();
        self.transaction(|transaction| {
            let PendingChallenge { user_id, email, state } =
                pending_challenge(transaction, &self.scope, purpose, &token_hash, now)?;
            match (purpose, state.as_str()) {
                (_, "suspended") => return Err(AuthError::AccountSuspended),
                (Purpose::Invitation, "active") => return Err(AuthError::AccountExists),
                (Purpose::Verification | Purpose::Invitation, "pending") | (Purpose::Recovery, "active") => {}
                _ => return Err(AuthError::InvalidChallenge),
            }
            if purpose != Purpose::Recovery && !admits(&email) {
                return Err(AuthError::SignupClosed);
            }
            consume_challenge(transaction, &token_hash, now)?;
            on_consumed(transaction, &user_id, &token_hash)?;
            retire_unverified_keys(transaction, &user_id)?;
            transaction.execute(
                "UPDATE app_users SET password_hash = ?1, state = 'active',
                       verified_at = COALESCE(verified_at, ?2)
                     WHERE id = ?3",
                params![password.hash, now, user_id],
            )?;
            issue_session_after_challenge(transaction, user_id, email)
        })
    }

    pub fn is_active(&self, user_id: &str) -> Result<bool, AuthError> {
        let connection = self.connection()?;
        Self::is_active_in(&connection, user_id)
    }

    pub fn is_active_in(connection: &Connection, user_id: &str) -> Result<bool, AuthError> {
        connection
            .query_row("SELECT EXISTS(SELECT 1 FROM app_users WHERE id = ?1 AND state = 'active')", [user_id], |row| {
                row.get(0)
            })
            .map_err(AuthError::Storage)
    }

    pub fn suspend(&self, email: &str) -> Result<String, AuthError> {
        self.suspend_with(email, |_, _| Ok(()))
    }

    pub fn suspend_with(
        &self,
        email: &str,
        record: impl FnOnce(&rusqlite::Transaction<'_>, &str) -> rusqlite::Result<()>,
    ) -> Result<String, AuthError> {
        let email = normalize_email(email)?;
        self.transaction(|transaction| {
            let user_id: String = transaction
                .query_row("SELECT id FROM app_users WHERE email = ?1 COLLATE NOCASE", [&email], |row| row.get(0))
                .optional()?
                .ok_or(AuthError::InvalidCredentials)?;
            transaction.execute("UPDATE app_users SET state = 'suspended' WHERE id = ?1", [&user_id])?;
            delete_user_sessions(transaction, &user_id)?;
            delete_pending_challenges(transaction, &user_id)?;
            record(transaction, &user_id)?;
            Ok(user_id)
        })
    }

    pub fn resume(&self, email: &str) -> Result<(String, String), AuthError> {
        let email = normalize_email(email)?;
        self.transaction(|transaction| {
            let user_id: String = transaction
                .query_row(
                    "SELECT id FROM app_users WHERE email = ?1 COLLATE NOCASE AND state = 'suspended'",
                    [&email],
                    |row| row.get(0),
).optional()?.ok_or(AuthError::InvalidCredentials)?;
            let app = self.scope.starts_with("deployment:");
            let approved = app && transaction.query_row(
                "SELECT owner_verified_at IS NOT NULL FROM app_users WHERE id=?1", [&user_id], |r| r.get::<_, bool>(0),
            )?;
            let waiting_for_passkey = app && transaction.query_row(
                "SELECT password_hash=?2
                    AND EXISTS(SELECT 1 FROM passkey_audit WHERE user_id=?1 AND operation IN ('enroll','restart','reset'))
                    AND NOT EXISTS(SELECT 1 FROM passkeys WHERE user_id=?1 AND revoked IS NULL)
                 FROM app_users WHERE id=?1",
                params![user_id, NO_PASSWORD], |r| r.get::<_, bool>(0),
            )?;
            transaction.execute(
                    "UPDATE app_users SET state = CASE
                       WHEN ?5 THEN 'pending'
                       WHEN verified_at IS NOT NULL OR ?4 OR (?2 AND password_hash <> ?3) THEN 'active' ELSE 'pending' END
                     WHERE id = ?1",
                    params![user_id, self.verification == Verification::Local, NO_PASSWORD, approved, waiting_for_passkey],
                )?;
            let state: String = transaction
                .query_row("SELECT state FROM app_users WHERE id = ?1", [&user_id], |row| row.get(0))?;
            Ok((user_id, state))
        })
    }

    pub fn sign_in_with_identity(
        &self,
        identity: &VerifiedIdentity,
        intent: &IdentityIntent,
        admits_new: impl FnOnce(&str) -> bool,
        admits_invited: impl FnOnce(&str) -> bool,
        on_invitation: impl FnOnce(&Connection, &str, &str) -> Result<(), AuthError>,
    ) -> Result<IdentitySignIn, AuthError> {
        let email = normalize_email(&identity.email)?;
        let now = now_seconds();
        self.transaction(|transaction| {
            let outcome = match intent {
                IdentityIntent::Invitation { token_hash } => {
                    let PendingChallenge { user_id, email: invited, state } =
                        pending_challenge(transaction, &self.scope, Purpose::Invitation, token_hash, now)?;
                    match state.as_str() {
                        "suspended" => return Err(AuthError::AccountSuspended),
                        "active" => return Err(AuthError::AccountExists),
                        _ => {}
                    }
                    if !invited.eq_ignore_ascii_case(&email) {
                        return Err(AuthError::InvitedEmailDiffers);
                    }
                    if !admits_invited(&invited) {
                        return Err(AuthError::SignupClosed);
                    }
                    consume_challenge(transaction, token_hash, now)?;
                    on_invitation(transaction, &user_id, token_hash)?;
                    retire_unverified_keys(transaction, &user_id)?;
                    transaction.execute(
                        "UPDATE app_users SET password_hash = CASE
                               WHEN verified_at IS NULL OR password_hash = ?1 THEN ?2 ELSE password_hash END,
                               state = 'active', verified_at = COALESCE(verified_at, ?3)
                             WHERE id = ?4",
                        params![NO_PASSWORD, unusable_password_hash()?, now, user_id],
                    )?;
                    let session = issue_session_after_challenge(transaction, user_id, invited)?;
                    IdentitySignIn { session, outcome: IdentityOutcome::Created }
                }
                IdentityIntent::SignIn => {
                    let existing: Option<(String, String, String, Option<i64>)> = transaction
                        .query_row(
                            "SELECT id, email, state, verified_at FROM app_users WHERE email = ?1 COLLATE NOCASE",
                            [&email],
                            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                        )
                        .optional()?;
                    match existing {
                        Some((user_id, account_email, state, verified_at)) => {
                            match state.as_str() {
                                "active" => {}
                                "suspended" => return Err(AuthError::AccountSuspended),
                                _ => return Err(AuthError::AccountPending),
                            }
                            if verified_at.is_none() {
                                retire_unverified_keys(transaction, &user_id)?;
                                transaction.execute(
                                    "UPDATE app_users SET password_hash = ?1, verified_at = ?2 WHERE id = ?3",
                                    params![unusable_password_hash()?, now, user_id],
                                )?;
                                delete_user_sessions(transaction, &user_id)?;
                                delete_pending_challenges(transaction, &user_id)?;
                            }
                            let session = issue_session(
                                transaction,
                                AuthUser { user_id, name: account_email, entered_by: None },
                            )?;
                            IdentitySignIn { session, outcome: IdentityOutcome::SignedIn }
                        }
                        None => {
                            if !admits_new(&email) {
                                return Err(AuthError::SignupClosed);
                            }
                            let user_id = Uuid::new_v4().to_string();
                            transaction.execute(
                                "INSERT INTO app_users (id, email, password_hash, created_at, state, verified_at)
                                     VALUES (?1, ?2, ?3, ?4, 'active', ?4)",
                                params![user_id, email, unusable_password_hash()?, now],
                            )?;
                            let session = issue_session(
                                transaction,
                                AuthUser { user_id, name: email.clone(), entered_by: None },
                            )?;
                            IdentitySignIn { session, outcome: IdentityOutcome::Created }
                        }
                    }
                }
            };
            if self.scope.starts_with("deployment:") {
                super::passkeys::confirm(transaction, &outcome.session.token)?;
            }
            Ok(outcome)
        })
    }

    pub(super) fn change<T>(&self, work: impl FnOnce(&Connection) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let mut connection = self.connection()?;
        let transaction = immediate(&mut connection)?;
        let value = work(&transaction)?;
        transaction.commit()?;
        Ok(value)
    }

    pub fn transaction<T>(
        &self,
        work: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, AuthError>,
    ) -> Result<T, AuthError> {
        let mut connection = self.connection()?;
        let transaction = immediate(&mut connection)?;
        let value = work(&transaction)?;
        transaction.commit()?;
        Ok(value)
    }

    pub fn read<T>(&self, work: impl FnOnce(&Connection) -> Result<T, AuthError>) -> Result<T, AuthError> {
        work(&*self.connection()?)
    }

    pub fn issue_challenge(
        &self,
        transaction: &Connection,
        user_id: &str,
        email: &str,
        purpose: Purpose,
    ) -> Result<IssuedChallenge, AuthError> {
        if self.scope.is_empty() {
            return Err(AuthError::InvalidChallenge);
        }
        let ttl = match purpose {
            Purpose::Verification => VERIFICATION_TTL_SECONDS,
            Purpose::Invitation => INVITATION_TTL_SECONDS,
            Purpose::Recovery => RECOVERY_TTL_SECONDS,
        };
        Self::issue_in(transaction, user_id, email, purpose, &self.scope, ttl)
    }

    fn issue_in(
        transaction: &Connection,
        user_id: &str,
        email: &str,
        purpose: Purpose,
        scope: &str,
        ttl: i64,
    ) -> Result<IssuedChallenge, AuthError> {
        let now = now_seconds();
        transaction.execute(
            "DELETE FROM account_challenges
                 WHERE expires_at <= ?1 OR (user_id = ?2 AND purpose = ?3 AND consumed_at IS NULL)",
            params![now, user_id, purpose.as_str()],
        )?;
        let token = random_token()?;
        let expires_at = now + ttl;
        transaction.execute(
            "INSERT INTO account_challenges (token_hash, user_id, email, purpose, scope, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![hash_token(&token), user_id, email, purpose.as_str(), scope, now, expires_at],
        )?;
        Ok(IssuedChallenge {
            user_id: user_id.to_owned(),
            token,
            email: email.to_owned(),
            purpose,
            scope: scope.to_owned(),
            expires_at,
        })
    }

    fn connection_with(
        &self,
        outbox: Option<&dyn ChallengeOutbox>,
    ) -> Result<crate::installation::database::ProtectedConnection, AuthError> {
        let mut connection = self.connection()?;
        if let Some(outbox) = outbox.filter(|outbox| {
            outbox.database() != self.path
                && !std::fs::canonicalize(outbox.database())
                    .ok()
                    .zip(std::fs::canonicalize(&self.path).ok())
                    .is_some_and(|(left, right)| left == right)
        }) {
            connection.attach_protected(outbox.database(), "outbox").map_err(|error| {
                AuthError::Storage(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
                    Some(format!("{error:#}")),
                ))
            })?;
        }
        Ok(connection)
    }

    fn connection(&self) -> Result<crate::installation::database::ProtectedConnection, AuthError> {
        let connection = crate::installation::database::open_path(&self.path)?;
        connection.execute_batch("PRAGMA foreign_keys = ON;")?;
        if self.path.file_name().is_some_and(|name| name == crate::installation::database::FILE) {
            return Ok(connection);
        }
        crate::limit_database_size(&connection, MAX_IDENTITY_DATABASE_BYTES)?;
        Ok(connection)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedIdentity {
    pub email: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentityIntent {
    SignIn,
    Invitation { token_hash: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityOutcome {
    SignedIn,
    Created,
}

#[derive(Debug)]
pub struct IdentitySignIn {
    pub session: AuthSession,
    pub outcome: IdentityOutcome,
}

fn require_active(state: &str) -> Result<(), AuthError> {
    match state {
        "active" => Ok(()),
        "suspended" => Err(AuthError::AccountSuspended),
        _ => Err(AuthError::AccountPending),
    }
}

fn pending_challenge(
    db: &Connection,
    scope: &str,
    purpose: Purpose,
    token_hash: &str,
    now: i64,
) -> Result<PendingChallenge, AuthError> {
    db.query_row(
        "SELECT u.id, u.email, u.state FROM account_challenges c JOIN app_users u ON u.id = c.user_id
         WHERE c.token_hash = ?1 AND c.purpose = ?2 AND c.scope = ?3
           AND c.consumed_at IS NULL AND c.expires_at > ?4",
        params![token_hash, purpose.as_str(), scope, now],
        |row| Ok(PendingChallenge { user_id: row.get(0)?, email: row.get(1)?, state: row.get(2)? }),
    )
    .optional()?
    .ok_or(AuthError::InvalidChallenge)
}

/// The account an unused invitation is for, while the policy still admits its email.
pub(super) fn invited_account(
    db: &Connection,
    scope: &str,
    policy: &super::policy::SignupPolicy,
    token_hash: &str,
) -> Result<String, AuthError> {
    let PendingChallenge { user_id, email, state } =
        pending_challenge(db, scope, Purpose::Invitation, token_hash, now_seconds())?;
    match state.as_str() {
        "pending" if policy.allows_invitation(&email) => Ok(user_id),
        "pending" => Err(AuthError::SignupClosed),
        "active" => Err(AuthError::AccountExists),
        _ => Err(AuthError::AccountSuspended),
    }
}

/// Activates an invited account that keeps a passkey and no password.
pub(super) fn accept_without_password(db: &Connection, user: &str, token_hash: &str) -> Result<(), AuthError> {
    let now = now_seconds();
    consume_challenge(db, token_hash, now)?;
    super::invitations::mark_accepted(db, user, token_hash)?;
    retire_unverified_keys(db, user)?;
    db.execute(
        "UPDATE app_users SET password_hash = ?1, state = 'active', verified_at = COALESCE(verified_at, ?2) WHERE id = ?3",
        params![NO_PASSWORD, now, user],
    )?;
    delete_pending_challenges(db, user)?;
    delete_user_sessions(db, user)?;
    Ok(())
}

fn consume_challenge(db: &Connection, token_hash: &str, now: i64) -> Result<(), AuthError> {
    let consumed = db.execute(
        "UPDATE account_challenges SET consumed_at = ?1 WHERE token_hash = ?2 AND consumed_at IS NULL",
        params![now, token_hash],
    )?;
    if consumed != 1 {
        return Err(AuthError::InvalidChallenge);
    }
    Ok(())
}

fn retire_unverified_keys(db: &Connection, user: &str) -> rusqlite::Result<()> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='passkeys')
         AND EXISTS(SELECT 1 FROM app_users WHERE id=?1 AND email IS NOT NULL AND verified_at IS NULL)",
        [user],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute(
            "UPDATE passkeys SET revoked=?2 WHERE user_id=?1 AND revoked IS NULL",
            params![user, now_seconds()],
        )?;
        super::passkeys::invalidate(db, user)?;
    }
    Ok(())
}

fn issue_session_after_challenge(db: &Connection, user_id: String, email: String) -> Result<AuthSession, AuthError> {
    delete_pending_challenges(db, &user_id)?;
    delete_user_sessions(db, &user_id)?;
    issue_session(db, AuthUser { user_id, name: email, entered_by: None })
}

pub fn issue_verified_session(connection: &Connection, user_id: String) -> Result<AuthSession, AuthError> {
    let name = connection
        .query_row("SELECT email FROM app_users WHERE id=?1 AND state='active'", [&user_id], |row| row.get(0))
        .optional()?
        .ok_or(AuthError::InvalidCredentials)?;
    issue_session(connection, AuthUser { user_id, name, entered_by: None })
}

fn issue_session(connection: &Connection, user: AuthUser) -> Result<AuthSession, AuthError> {
    issue_session_at(connection, user, None)
}

pub(super) fn issue_session_at(
    connection: &Connection,
    user: AuthUser,
    origin: Option<&str>,
) -> Result<AuthSession, AuthError> {
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let token = if origin.is_some() { format!("pk_{token}") } else { token };
    let scoped = origin.map(|address| super::passkeys::session_key(address, &token));
    let now = now_seconds();
    connection.execute("DELETE FROM app_sessions WHERE expires_at <= ?1", [now])?;
    let expires_at = now + SESSION_TTL_SECONDS;
    connection.execute(
        "INSERT INTO app_sessions (token_hash, user_id, expires_at, entered_by) VALUES (?1, ?2, ?3, ?4)",
        params![hash_token(scoped.as_ref().unwrap_or(&token)), user.user_id, expires_at, user.entered_by],
    )?;
    connection.execute(
        "DELETE FROM app_sessions WHERE user_id = ?1 AND rowid NOT IN
               (SELECT rowid FROM app_sessions WHERE user_id = ?1 ORDER BY expires_at DESC, rowid DESC LIMIT ?2)",
        params![user.user_id, MAX_SESSIONS_PER_ACCOUNT],
    )?;
    Ok(AuthSession { token, user, expires_at })
}

fn migrate(connection: &mut Connection, verification: Option<Verification>, app: bool) -> Result<(), AuthError> {
    let current: bool = connection
        .query_row(
            "SELECT (SELECT COUNT(*) FROM pragma_table_info('app_users') WHERE name IN ('state', 'verified_at', 'display_name')) = 3
               AND (?2 = 0 OR (EXISTS(SELECT 1 FROM pragma_table_info('app_users') WHERE name='owner_verified_at')
                   AND EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='passkeys')
                   AND EXISTS(SELECT 1 FROM pragma_table_info('app_sessions') WHERE name='confirmed_at')))
               AND EXISTS(SELECT 1 FROM pragma_table_info('app_sessions') WHERE name = 'entered_by')
               AND EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'account_meta')
               AND (?1 IS NULL OR EXISTS(SELECT 1 FROM account_meta WHERE key = 'verification' AND value = ?1))",
            params![verification.map(Verification::as_str), app],
            |row| row.get(0),
        )
        .or_else(|error_value| match error_value {
            rusqlite::Error::SqliteFailure(_, _) => Ok(false),
            other => Err(other),
        })?;
    if current {
        return Ok(());
    }
    if app {
        connection.execute_batch("PRAGMA foreign_keys=OFF")?;
    }
    let transaction = immediate(connection)?;
    crate::ensure_table_columns(&transaction, "app_sessions", &[("entered_by", "TEXT")])?;
    crate::ensure_table_columns(
        &transaction,
        "app_users",
        &[
            (
                "state",
                "TEXT NOT NULL DEFAULT 'active'
                 CHECK (state IN ('pending', 'active', 'suspended'))",
            ),
            ("verified_at", "INTEGER"),
            ("display_name", "TEXT"),
        ],
    )?;
    if app {
        crate::ensure_table_columns(&transaction, "app_sessions", &[("confirmed_at", "INTEGER")])?;
        super::passkeys::migrate(&transaction)?;
        crate::ensure_table_columns(&transaction, "app_users", &[("owner_verified_at", "INTEGER")])?;
    }
    transaction.execute_batch(
        "CREATE TABLE IF NOT EXISTS account_challenges (
               token_hash TEXT PRIMARY KEY,
               user_id TEXT REFERENCES app_users(id) ON DELETE CASCADE,
               email TEXT NOT NULL COLLATE NOCASE,
               purpose TEXT NOT NULL CHECK (purpose IN ('verification', 'invitation', 'recovery')),
               scope TEXT NOT NULL,
               created_at INTEGER NOT NULL,
               expires_at INTEGER NOT NULL,
               consumed_at INTEGER);
             CREATE INDEX IF NOT EXISTS account_challenges_user ON account_challenges(user_id, purpose);
             CREATE INDEX IF NOT EXISTS account_challenges_expiry ON account_challenges(expires_at);
             CREATE TABLE IF NOT EXISTS account_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )?;
    let Some(verification) = verification else {
        return transaction.commit().map_err(AuthError::Storage);
    };
    let recorded: Option<String> = transaction
        .query_row("SELECT value FROM account_meta WHERE key = 'verification'", [], |row| row.get(0))
        .optional()?;
    if recorded.as_deref() != Some(verification.as_str()) {
        if verification == Verification::Required {
            transaction.execute(if app {
                "UPDATE app_users SET state='pending' WHERE state='active' AND verified_at IS NULL AND owner_verified_at IS NULL AND email IS NOT NULL"
            } else {
                "UPDATE app_users SET state='pending' WHERE state='active' AND verified_at IS NULL AND email IS NOT NULL"
            }, [])?;
            transaction.execute(
                "DELETE FROM app_sessions WHERE user_id IN (SELECT id FROM app_users WHERE state <> 'active')",
                [],
            )?;
        }
        transaction.execute(
            "INSERT INTO account_meta (key, value) VALUES ('verification', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [verification.as_str()],
        )?;
    }
    transaction.commit().map_err(AuthError::Storage)
}

/// Whether a session has gone a day without a new week. An owner's visit as someone else never renews.
fn renewal_due(expires_at: i64, entered_by: Option<&str>) -> bool {
    entered_by.is_none() && expires_at < now_seconds() + SESSION_TTL_SECONDS - SESSION_RENEWAL_SECONDS
}

pub(super) fn renew_session(db: &Connection, token: &str) -> rusqlite::Result<usize> {
    let now = now_seconds();
    db.execute(
        "UPDATE app_sessions SET expires_at = ?1
         WHERE token_hash = ?2 AND entered_by IS NULL AND expires_at > ?3 AND expires_at < ?1",
        params![now + SESSION_TTL_SECONDS, hash_token(token), now],
    )
}

/// A signed-in person, and whether their session should get another week.
pub(crate) struct LiveSession {
    pub user: AuthUser,
    pub renewal_due: bool,
}

pub(crate) fn runtime_session(
    path: &Path,
    scope: &str,
    verification: Verification,
    token: &str,
) -> Result<Option<LiveSession>, AuthError> {
    if let Ok(Some(session)) = current_session(path, verification, token) {
        return Ok(session);
    }
    Ok(AuthService::open_in(path, scope, verification)?
        .authenticate(Some(token))?
        .map(|user| LiveSession { user, renewal_due: false }))
}

pub(crate) fn active_user(path: &Path, user_id: &str) -> Result<Option<AuthUser>, AuthError> {
    let connection = crate::app_db::identity_reader(path)?;
    let sql = if connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('app_users') WHERE name='display_name')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        "SELECT id, coalesce(email,display_name) FROM app_users WHERE id = ?1 AND state = 'active'"
    } else {
        "SELECT id, email FROM app_users WHERE id = ?1 AND state = 'active'"
    };
    connection
        .query_row(sql, [user_id], |row| Ok(AuthUser { user_id: row.get(0)?, name: row.get(1)?, entered_by: None }))
        .optional()
        .map_err(AuthError::Storage)
}

fn current_session(
    path: &Path,
    verification: Verification,
    token: &str,
) -> rusqlite::Result<Option<Option<LiveSession>>> {
    crate::app_db::read_current_identity(path, |connection| {
        let mut query = connection.prepare_cached(
            "SELECT u.id, coalesce(u.email,u.display_name), s.entered_by, s.expires_at
               FROM account_meta m
               LEFT JOIN app_sessions s ON s.token_hash = ?1
               LEFT JOIN app_users u ON u.id = s.user_id AND u.state = 'active'
              WHERE m.key = 'verification' AND m.value = ?2",
        )?;
        query
            .query_row(params![hash_token(token), verification.as_str()], |row| {
                let Some(user_id) = row.get::<_, Option<String>>(0)? else {
                    return Ok(None);
                };
                let expires_at = row.get::<_, i64>(3)?;
                if expires_at <= now_seconds() {
                    return Ok(None);
                }
                let user = AuthUser { user_id, name: row.get(1)?, entered_by: row.get(2)? };
                let renewal_due = renewal_due(expires_at, user.entered_by.as_deref());
                Ok(Some(LiveSession { user, renewal_due }))
            })
            .optional()
    })
}

fn immediate(connection: &mut Connection) -> Result<rusqlite::Transaction<'_>, AuthError> {
    connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(AuthError::Storage)
}

fn random_token() -> Result<String, AuthError> {
    let mut bytes = [0_u8; 32];
    SystemRandom::new().fill(&mut bytes).map_err(|_| AuthError::PasswordHash)?;
    Ok(hex::encode(bytes))
}

pub fn normalize_email(email: &str) -> Result<String, AuthError> {
    let email = email.trim();
    let Some((local, domain)) = email.split_once('@') else {
        return Err(AuthError::InvalidEmail);
    };
    if email.len() > MAX_EMAIL_BYTES
        || local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || !domain.contains('.')
        || email.chars().any(char::is_whitespace)
        || email.chars().any(|c| c.is_control() || "<>()[],;:\\\"".contains(c))
    {
        return Err(AuthError::InvalidEmail);
    }
    Ok(email.to_lowercase())
}

pub fn hash_token(token: &str) -> String {
    crate::digest(token.as_bytes())
}

pub fn now_seconds() -> i64 {
    crate::duration_since_unix_epoch().as_secs() as i64
}
#[cfg(test)]
mod tests {
    use super::*;

    struct TempDb(PathBuf);

    #[test]
    fn an_email_with_address_syntax_is_refused() {
        assert_eq!(normalize_email(" Ana.B+club@Example.COM ").unwrap(), "ana.b+club@example.com");
        for email in [
            "x<victim@example.com>",
            "victim@example.com>",
            "(c)victim@example.com",
            "victim@example.com,b",
            "\"a b\"@example.com",
            "a;b@example.com",
            "a:b@example.com",
            "a\\b@example.com",
            "[a]@example.com",
            "a\u{7}@example.com",
        ] {
            assert!(matches!(normalize_email(email), Err(AuthError::InvalidEmail)), "{email}");
        }
    }

    impl TempDb {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("konae-auth-{}.sqlite", Uuid::new_v4()));
            Self(path)
        }
        fn service(&self) -> AuthService {
            AuthService::open(&self.0).unwrap()
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_file(self.0.with_extension("sqlite-wal"));
            let _ = std::fs::remove_file(self.0.with_extension("sqlite-shm"));
        }
    }

    #[test]
    fn a_sign_in_past_the_cap_ends_the_oldest_session_of_that_account_only() {
        let app = TempDb::new();
        let service = app.service();
        let first = service.signup("one@example.test", "correct horse battery").unwrap();
        let other = service.signup("two@example.test", "another correct password").unwrap();
        let mut sessions = vec![first.token.clone()];
        for _ in 1..MAX_SESSIONS_PER_ACCOUNT {
            sessions.push(service.login("one@example.test", "correct horse battery").unwrap().token);
        }
        assert!(service.authenticate(Some(&first.token)).unwrap().is_some(), "the cap holds every session up to it");
        service.login("one@example.test", "correct horse battery").unwrap();
        assert!(service.authenticate(Some(&first.token)).unwrap().is_none(), "the oldest session ended");
        assert!(service.authenticate(Some(&sessions[1])).unwrap().is_some());
        assert!(service.authenticate(Some(&other.token)).unwrap().is_some(), "another account keeps its session");
        let count: i64 = Connection::open(&app.0)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM app_sessions WHERE user_id = ?1", [&first.user.user_id], |row| row.get(0))
            .unwrap();
        assert_eq!(count, MAX_SESSIONS_PER_ACCOUNT);
    }

    #[test]
    fn two_apps_isolate_users_and_sessions() {
        let app_one = TempDb::new();
        let app_two = TempDb::new();
        let one = app_one.service();
        let two = app_two.service();
        let session = one.signup("one@example.test", "correct horse battery").unwrap();
        let other_user = one.signup("two@example.test", "another correct password").unwrap();
        assert_ne!(session.user.user_id, other_user.user.user_id);
        assert!(one.authenticate(Some(&session.token)).unwrap().is_some());
        assert_eq!(one.authenticate(Some(&other_user.token)).unwrap().unwrap().user_id, other_user.user.user_id);
        assert!(two.authenticate(Some(&session.token)).unwrap().is_none());
        assert!(two.login("one@example.test", "correct horse battery").is_err());
    }

    #[test]
    fn users_get_stable_ids_across_logout_and_login() {
        let app = TempDb::new();
        let auth = app.service();
        let first = auth.signup("Person@Example.test", "correct horse battery").unwrap();
        auth.logout(Some(&first.token)).unwrap();
        assert!(auth.authenticate(Some(&first.token)).unwrap().is_none());
        let second = auth.login("person@example.test", "correct horse battery").unwrap();
        assert_eq!(first.user.user_id, second.user.user_id);
        assert_ne!(first.token, second.token);
    }

    #[test]
    fn a_session_in_use_gets_another_week_and_an_idle_one_ends() {
        let app = TempDb::new();
        let scope = deployment_scope("renewal");
        let auth = app.scoped(&scope, Verification::Local);
        let session = auth.signup("used@example.test", PASSWORD).unwrap();
        let read = || runtime_session(&app.0, &scope, Verification::Local, &session.token).unwrap();
        let age = |days: i64, entered_by: Option<&str>| {
            auth.transaction(|db| {
                db.execute(
                    "UPDATE app_sessions SET expires_at=?1, entered_by=?2",
                    params![now_seconds() + SESSION_TTL_SECONDS - days * 24 * 60 * 60, entered_by],
                )?;
                Ok(())
            })
            .unwrap()
        };
        let renew = || auth.transaction(|db| Ok(renew_session(db, &session.token)?)).unwrap();
        assert!(!read().unwrap().renewal_due, "a new session needs no write");
        age(6, None);
        assert!(read().unwrap().renewal_due);
        assert_eq!(renew(), 1);
        assert!(!read().unwrap().renewal_due, "the session has a full week again");
        age(8, None);
        assert!(read().is_none(), "a week without use ends it");
        assert_eq!(renew(), 0, "an ended session cannot come back");
        age(6, Some("owner:olga"));
        assert!(!read().unwrap().renewal_due, "the owner's visit as this person keeps its end");
        assert_eq!(renew(), 0);
    }

    #[test]
    fn runtime_session_observes_revocation_and_identity_replacement() {
        let app = TempDb::new();
        let next = TempDb::new();
        let scope = deployment_scope("reader-cache");
        let auth = app.scoped(&scope, Verification::Local);
        let first = auth.signup("first@example.test", PASSWORD).unwrap();
        let check = |token| runtime_session(&app.0, &scope, Verification::Local, token).unwrap();

        assert!(check(&first.token).is_some());
        auth.logout(Some(&first.token)).unwrap();
        assert!(check(&first.token).is_none());
        let second = auth.login("first@example.test", PASSWORD).unwrap();
        assert!(check(&second.token).is_some());

        let replacement = next.scoped(&scope, Verification::Local);
        let restored = replacement.signup("restored@example.test", PASSWORD).unwrap();
        crate::replace_database_file(&next.0, &app.0).unwrap();
        assert!(check(&second.token).is_none());
        assert_eq!(check(&restored.token).unwrap().user.user_id, restored.user.user_id);
        crate::app_db::forget(&app.0);
    }

    #[test]
    fn signup_bounds_inputs_and_does_not_store_plaintext_passwords() {
        let app = TempDb::new();
        let auth = app.service();
        assert!(matches!(auth.signup("invalid", "correct horse battery"), Err(AuthError::InvalidEmail)));
        assert!(matches!(auth.signup("person@example.test", "short"), Err(AuthError::WeakPassword)));
        let session = auth.signup("person@example.test", "correct horse battery").unwrap();
        let connection = Connection::open(&app.0).unwrap();
        let stored: String = connection
            .query_row("SELECT password_hash FROM app_users WHERE id = ?1", [&session.user.user_id], |row| row.get(0))
            .unwrap();
        assert!(stored.starts_with("pbkdf2-sha256$600000$"));
        assert!(!stored.contains("correct horse battery"));
        assert!(matches!(auth.signup("PERSON@example.test", "another correct password"), Err(AuthError::EmailTaken)));
    }

    #[test]
    fn installation_accounts_do_not_cap_projects_and_conversations() {
        let root = std::env::temp_dir().join(format!("konae-auth-shared-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let auth = AuthService::open(root.join(crate::installation::database::FILE)).unwrap();
        let connection = auth.connection().unwrap();
        let page_size: u64 = connection.query_row("PRAGMA page_size", [], |row| row.get(0)).unwrap();
        let pages: u64 = connection.query_row("PRAGMA max_page_count", [], |row| row.get(0)).unwrap();
        assert!(pages * page_size > MAX_IDENTITY_DATABASE_BYTES);
        drop(connection);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn identity_databases_are_capped() {
        let app = TempDb::new();
        let auth = app.service();
        let connection = auth.connection().unwrap();
        let page_size: u64 = connection.query_row("PRAGMA page_size", [], |row| row.get(0)).unwrap();
        let pages: u64 = connection.query_row("PRAGMA max_page_count", [], |row| row.get(0)).unwrap();
        assert_eq!(pages * page_size, MAX_IDENTITY_DATABASE_BYTES);
    }

    #[test]
    fn a_session_is_refused_for_a_user_deleted_after_the_password_check() {
        let app = TempDb::new();
        let auth = app.service();
        auth.signup("gone@example.test", "correct horse battery").unwrap();
        let stored = auth.find_login("gone@example.test", "correct horse battery").unwrap();
        let user = check_password("correct horse battery", stored).unwrap();
        auth.connection().unwrap().execute("DELETE FROM app_users", []).unwrap();
        assert!(matches!(auth.start_password_session(user), Err(AuthError::InvalidCredentials)));
        assert!(matches!(check_password("correct horse battery", None), Err(AuthError::InvalidCredentials)));
    }

    #[test]
    fn a_password_session_requires_the_credential_that_was_checked() {
        let app = TempDb::new();
        let auth = app.scoped("deployment:app-one", Verification::Local);
        let email = "changed@example.test";
        auth.signup(email, PASSWORD).unwrap();
        let old = check_password(PASSWORD, auth.find_login(email, PASSWORD).unwrap()).unwrap();

        let recovery = auth.request_recovery(email).unwrap().unwrap();
        let replacement = password("a new password");
        let session = auth.complete_challenge(Purpose::Recovery, &recovery.token, replacement, |_| true).unwrap();

        assert!(matches!(auth.start_password_session(old), Err(AuthError::InvalidCredentials)));
        assert!(auth.authenticate(Some(&session.token)).unwrap().is_some());
        assert!(auth.login(email, "a new password").is_ok());
    }

    const PASSWORD: &str = "correct horse battery";

    impl TempDb {
        fn scoped(&self, scope: &str, verification: Verification) -> AuthService {
            AuthService::open_in(&self.0, scope, verification).unwrap()
        }
        fn required(&self) -> AuthService {
            self.scoped(&deployment_scope("app-one"), Verification::Required)
        }
    }

    fn password(value: &str) -> NewPassword {
        NewPassword::prepare(value).unwrap()
    }

    fn state_of(db: &TempDb, email: &str) -> (String, String, Option<i64>) {
        Connection::open(&db.0)
            .unwrap()
            .query_row("SELECT id, state, verified_at FROM app_users WHERE email = ?1", [email], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap()
    }

    fn sign_in(auth: &AuthService, email: &str, password: &str) -> Result<AuthSession, AuthError> {
        auth.login(email, password)
    }

    #[test]
    fn a_pending_account_gets_no_session_until_it_verifies() {
        let app = TempDb::new();
        let auth = app.required();
        assert!(matches!(
            auth.create_account(NewAccount::prepare("new@example.test", PASSWORD).unwrap()),
            Err(AuthError::VerificationRequired)
        ));
        let challenge = auth.request_signup("New@Example.test").unwrap().unwrap();
        assert_eq!(challenge.purpose, Purpose::Verification);
        assert_eq!(challenge.email, "new@example.test");
        assert_eq!(state_of(&app, "new@example.test").1, "pending");
        // No password was stored at signup, so none signs in.
        assert!(matches!(sign_in(&auth, "new@example.test", PASSWORD), Err(AuthError::InvalidCredentials)));
        let session =
            auth.complete_challenge(Purpose::Verification, &challenge.token, password(PASSWORD), |_| true).unwrap();
        assert_eq!(auth.authenticate(Some(&session.token)).unwrap().unwrap().user_id, session.user.user_id);
        let (_, state, verified_at) = state_of(&app, "new@example.test");
        assert_eq!(state, "active");
        assert!(verified_at.is_some());
        assert!(sign_in(&auth, "new@example.test", PASSWORD).is_ok());
        // The database keeps only the token's hash.
        let stored: i64 = Connection::open(&app.0)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM account_challenges WHERE token_hash = ?1", [&challenge.token], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(stored, 0);
    }

    #[test]
    fn signup_answers_nothing_for_existing_accounts_and_reissues_for_pending_ones() {
        let app = TempDb::new();
        let auth = app.required();
        let first = auth.request_signup("person@example.test").unwrap().unwrap();
        let id = state_of(&app, "person@example.test").0;
        let second = auth.request_signup("person@example.test").unwrap().unwrap();
        assert_eq!(state_of(&app, "person@example.test").0, id, "a repeated signup keeps the account ID");
        assert!(
            matches!(
                auth.complete_challenge(Purpose::Verification, &first.token, password(PASSWORD), |_| true),
                Err(AuthError::InvalidChallenge)
            ),
            "a new link replaces the earlier one"
        );
        auth.complete_challenge(Purpose::Verification, &second.token, password(PASSWORD), |_| true).unwrap();
        assert!(auth.request_signup("person@example.test").unwrap().is_none());
        auth.suspend("person@example.test").unwrap();
        assert!(auth.request_signup("person@example.test").unwrap().is_none());
        assert_eq!(state_of(&app, "person@example.test").1, "suspended");
    }

    #[test]
    fn a_challenge_is_refused_twice_after_expiry_on_another_scope_or_for_another_purpose() {
        let app = TempDb::new();
        let other_app = TempDb::new();
        let auth = app.required();
        let challenge = auth.request_signup("person@example.test").unwrap().unwrap();
        let refused = |service: &AuthService, purpose: Purpose| {
            matches!(
                service.complete_challenge(purpose, &challenge.token, password(PASSWORD), |_| true),
                Err(AuthError::InvalidChallenge)
            )
        };
        assert!(refused(&app.scoped(&deployment_scope("app-two"), Verification::Required), Purpose::Verification));
        assert!(refused(&app.scoped("installation", Verification::Required), Purpose::Verification));
        assert!(refused(&AuthService::open(&app.0).unwrap(), Purpose::Verification));
        assert!(refused(&other_app.required(), Purpose::Verification));
        assert!(refused(&auth, Purpose::Recovery));
        assert!(refused(&auth, Purpose::Invitation));
        assert!(matches!(
            auth.complete_challenge(Purpose::Verification, &challenge.token, password(PASSWORD), |_| false),
            Err(AuthError::SignupClosed)
        ));
        auth.complete_challenge(Purpose::Verification, &challenge.token, password(PASSWORD), |_| true).unwrap();
        assert!(refused(&auth, Purpose::Verification), "a challenge is single use");

        let late = auth.request_recovery("person@example.test").unwrap().unwrap();
        Connection::open(&app.0)
            .unwrap()
            .execute("UPDATE account_challenges SET expires_at = ?1", [now_seconds() - 1])
            .unwrap();
        assert!(matches!(
            auth.complete_challenge(Purpose::Recovery, &late.token, password("a new password"), |_| true),
            Err(AuthError::InvalidChallenge)
        ));
        assert!(sign_in(&auth, "person@example.test", PASSWORD).is_ok());
    }

    #[test]
    fn challenges_expire_after_their_purpose_window() {
        let app = TempDb::new();
        let auth = app.required();
        let verification = auth.request_signup("person@example.test").unwrap().unwrap();
        let now = now_seconds();
        assert!((verification.expires_at - now - VERIFICATION_TTL_SECONDS).abs() <= 2);
        auth.complete_challenge(Purpose::Verification, &verification.token, password(PASSWORD), |_| true).unwrap();
        let now = now_seconds();
        let recovery = auth.request_recovery("person@example.test").unwrap().unwrap();
        assert_eq!(recovery.purpose, Purpose::Recovery);
        assert!((recovery.expires_at - now - RECOVERY_TTL_SECONDS).abs() <= 2);
    }

    #[test]
    fn a_third_partys_password_does_not_survive_verification() {
        let app = TempDb::new();
        let local = app.scoped(&deployment_scope("app-one"), Verification::Local);
        let squatter = local.signup("victim@example.test", "squatter password").unwrap();
        let id = squatter.user.user_id.clone();
        let auth = app.required();
        assert!(auth.authenticate(Some(&squatter.token)).unwrap().is_none());
        assert!(matches!(sign_in(&auth, "victim@example.test", "squatter password"), Err(AuthError::AccountPending)));
        let challenge = auth.request_recovery("victim@example.test").unwrap().unwrap();
        assert_eq!(challenge.purpose, Purpose::Verification);
        let session = auth
            .complete_challenge(Purpose::Verification, &challenge.token, password("the real password"), |_| true)
            .unwrap();
        assert_eq!(session.user.user_id, id);
        assert!(matches!(
            sign_in(&auth, "victim@example.test", "squatter password"),
            Err(AuthError::InvalidCredentials)
        ));
        assert!(sign_in(&auth, "victim@example.test", "the real password").is_ok());

        let fresh = TempDb::new();
        let auth = fresh.required();
        auth.request_signup("victim@example.test").unwrap().unwrap();
        let mine = auth.request_signup("victim@example.test").unwrap().unwrap();
        auth.complete_challenge(Purpose::Verification, &mine.token, password("the real password"), |_| true).unwrap();
        assert!(sign_in(&auth, "victim@example.test", "the real password").is_ok());
    }

    #[test]
    fn two_concurrent_verifications_activate_once() {
        let app = TempDb::new();
        let challenge = app.required().request_signup("person@example.test").unwrap().unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(6));
        let handles: Vec<_> = (0..6)
            .map(|index| {
                let (path, token, barrier) = (app.0.clone(), challenge.token.clone(), barrier.clone());
                std::thread::spawn(move || {
                    let auth =
                        AuthService::open_in(&path, &deployment_scope("app-one"), Verification::Required).unwrap();
                    let chosen = password(&format!("password number {index}"));
                    barrier.wait();
                    auth.complete_challenge(Purpose::Verification, &token, chosen, |_| true)
                })
            })
            .collect();
        let results: Vec<_> = handles.into_iter().map(|handle| handle.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert!(results.iter().all(|result| matches!(result, Ok(_) | Err(AuthError::InvalidChallenge))));
        let sessions: i64 = Connection::open(&app.0)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM app_sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(sessions, 1);
    }

    #[test]
    fn recovery_reveals_nothing_and_revokes_earlier_sessions() {
        let app = TempDb::new();
        let auth = app.required();
        let verification = auth.request_signup("person@example.test").unwrap().unwrap();
        let first =
            auth.complete_challenge(Purpose::Verification, &verification.token, password(PASSWORD), |_| true).unwrap();
        let second = sign_in(&auth, "person@example.test", PASSWORD).unwrap();
        assert!(auth.request_recovery("nobody@example.test").unwrap().is_none());
        assert!(auth.request_recovery("not an email").unwrap().is_none());
        let recovery = auth.request_recovery("person@example.test").unwrap().unwrap();
        assert!(
            matches!(
                auth.complete_challenge(Purpose::Verification, &recovery.token, password("a new password"), |_| true),
                Err(AuthError::InvalidChallenge)
            ),
            "a recovery token does not verify"
        );
        let fresh =
            auth.complete_challenge(Purpose::Recovery, &recovery.token, password("a new password"), |_| false).unwrap();
        assert!(auth.authenticate(Some(&first.token)).unwrap().is_none());
        assert!(auth.authenticate(Some(&second.token)).unwrap().is_none());
        assert!(auth.authenticate(Some(&fresh.token)).unwrap().is_some());
        assert!(matches!(sign_in(&auth, "person@example.test", PASSWORD), Err(AuthError::InvalidCredentials)));
        assert!(sign_in(&auth, "person@example.test", "a new password").is_ok());
    }

    fn google(email: &str) -> VerifiedIdentity {
        VerifiedIdentity { email: email.into() }
    }

    #[test]
    fn a_google_account_has_no_usable_password_until_recovery_sets_one() {
        let app = TempDb::new();
        let auth = app.required();
        let signed = auth
            .sign_in_with_identity(
                &google("Person@Example.test"),
                &IdentityIntent::SignIn,
                |_| true,
                |_| true,
                |_, _, _| Ok(()),
            )
            .unwrap();
        assert_eq!(signed.outcome, IdentityOutcome::Created);
        let user = signed.session.user;
        assert_eq!(user.name, "person@example.test");
        assert!(matches!(
            sign_in(&auth, "person@example.test", "any password at all"),
            Err(AuthError::InvalidCredentials)
        ));
        assert!(app.required().is_active(&user.user_id).unwrap());
        let recovery = auth.request_recovery("person@example.test").unwrap().unwrap();
        auth.complete_challenge(Purpose::Recovery, &recovery.token, password(PASSWORD), |_| true).unwrap();
        assert!(sign_in(&auth, "person@example.test", PASSWORD).is_ok());
        let again = auth
            .sign_in_with_identity(
                &google("person@example.test"),
                &IdentityIntent::SignIn,
                |_| false,
                |_| false,
                |_, _, _| Ok(()),
            )
            .unwrap();
        assert_eq!(again.session.user.user_id, user.user_id);
    }

    #[test]
    fn a_verified_email_signs_in_the_account_that_holds_it() {
        let app = TempDb::new();
        let auth = app.required();
        let verification = auth.request_signup("person@example.test").unwrap().unwrap();
        let session =
            auth.complete_challenge(Purpose::Verification, &verification.token, password(PASSWORD), |_| true).unwrap();
        let signed = auth
            .sign_in_with_identity(
                &google("PERSON@example.test"),
                &IdentityIntent::SignIn,
                |_| false,
                |_| false,
                |_, _, _| Ok(()),
            )
            .unwrap();
        assert_eq!(
            (signed.outcome, signed.session.user.user_id.as_str()),
            (IdentityOutcome::SignedIn, session.user.user_id.as_str())
        );
        assert!(sign_in(&auth, "person@example.test", PASSWORD).is_ok(), "the password keeps working");
        assert!(auth.authenticate(Some(&session.token)).unwrap().is_some());
        let closed = auth.sign_in_with_identity(
            &google("stranger@example.test"),
            &IdentityIntent::SignIn,
            |_| false,
            |_| true,
            |_, _, _| Ok(()),
        );
        assert!(matches!(closed, Err(AuthError::SignupClosed)));
        assert!(auth.find_login("stranger@example.test", PASSWORD).unwrap().is_none());
        auth.request_signup("waiting@example.test").unwrap().unwrap();
        let pending = auth.sign_in_with_identity(
            &google("waiting@example.test"),
            &IdentityIntent::SignIn,
            |_| true,
            |_| true,
            |_, _, _| Ok(()),
        );
        assert!(matches!(pending, Err(AuthError::AccountPending)));
        auth.suspend("person@example.test").unwrap();
        let suspended = auth.sign_in_with_identity(
            &google("person@example.test"),
            &IdentityIntent::SignIn,
            |_| true,
            |_| true,
            |_, _, _| Ok(()),
        );
        assert!(matches!(suspended, Err(AuthError::AccountSuspended)));
    }

    #[test]
    fn a_google_sign_in_takes_an_unproven_password_account_back_from_whoever_typed_the_email() {
        let app = TempDb::new();
        let auth = app.scoped(&deployment_scope("app-one"), Verification::Local);
        let squatter = auth.create_account(NewAccount::prepare("victim@gmail.com", PASSWORD).unwrap()).unwrap();
        let signed = auth
            .sign_in_with_identity(
                &google("victim@gmail.com"),
                &IdentityIntent::SignIn,
                |_| false,
                |_| false,
                |_, _, _| Ok(()),
            )
            .unwrap();
        assert_eq!(signed.session.user.user_id, squatter.user.user_id, "the address keeps its account");
        assert!(auth.authenticate(Some(&squatter.token)).unwrap().is_none(), "the typist's session ends");
        assert!(
            matches!(sign_in(&auth, "victim@gmail.com", PASSWORD), Err(AuthError::InvalidCredentials)),
            "and the typist's password"
        );
        assert!(auth.authenticate(Some(&signed.session.token)).unwrap().is_some());
        let again = auth
            .sign_in_with_identity(
                &google("victim@gmail.com"),
                &IdentityIntent::SignIn,
                |_| false,
                |_| false,
                |_, _, _| Ok(()),
            )
            .unwrap();
        assert!(auth.authenticate(Some(&signed.session.token)).unwrap().is_some());
        assert_eq!(again.outcome, IdentityOutcome::SignedIn);
    }

    #[test]
    fn a_suspended_account_gets_no_session_and_no_challenge() {
        let app = TempDb::new();
        let auth = app.required();
        let verification = auth.request_signup("person@example.test").unwrap().unwrap();
        let session =
            auth.complete_challenge(Purpose::Verification, &verification.token, password(PASSWORD), |_| true).unwrap();
        let recovery = auth.request_recovery("person@example.test").unwrap().unwrap();
        let id = auth.suspend("person@example.test").unwrap();
        assert_eq!(id, session.user.user_id);
        assert!(auth.authenticate(Some(&session.token)).unwrap().is_none());
        assert!(matches!(sign_in(&auth, "person@example.test", PASSWORD), Err(AuthError::AccountSuspended)));
        assert!(matches!(
            auth.complete_challenge(Purpose::Recovery, &recovery.token, password("a new password"), |_| true),
            Err(AuthError::InvalidChallenge)
        ));
        assert!(auth.request_recovery("person@example.test").unwrap().is_none());
        Connection::open(&app.0)
            .unwrap()
            .execute(
                "INSERT INTO app_sessions (token_hash, user_id, expires_at) VALUES (?1, ?2, ?3)",
                params![hash_token("leftover"), id, now_seconds() + 60],
            )
            .unwrap();
        assert!(auth.authenticate(Some("leftover")).unwrap().is_none());
        assert_eq!(auth.resume("person@example.test").unwrap(), (id.clone(), "active".to_owned()));
        assert!(sign_in(&auth, "person@example.test", PASSWORD).is_ok());
        auth.request_signup("unverified@example.test").unwrap();
        auth.suspend("unverified@example.test").unwrap();
        assert_eq!(auth.resume("unverified@example.test").unwrap().1, "pending");
        let local = app.scoped(&deployment_scope("app-one"), Verification::Local);
        local.suspend("unverified@example.test").unwrap();
        assert_eq!(
            local.resume("unverified@example.test").unwrap().1,
            "pending",
            "an invited person without a password has not joined"
        );
    }

    #[test]
    fn legacy_accounts_need_verification_and_keep_their_ids_and_rows() {
        let app = TempDb::new();
        let local = app.scoped(&deployment_scope("app-one"), Verification::Local);
        let old = local.signup("old@example.test", PASSWORD).unwrap();
        let connection = Connection::open(&app.0).unwrap();
        connection.execute_batch("CREATE TABLE notes (owner TEXT NOT NULL, body TEXT NOT NULL)").unwrap();
        connection.execute("INSERT INTO notes VALUES (?1, 'kept')", [&old.user.user_id]).unwrap();
        assert!(local.authenticate(Some(&old.token)).unwrap().is_some());

        let auth = app.required();
        let (id, state, verified_at) = state_of(&app, "old@example.test");
        assert_eq!((id.as_str(), state.as_str(), verified_at), (old.user.user_id.as_str(), "pending", None));
        assert!(auth.authenticate(Some(&old.token)).unwrap().is_none());
        let owner: String = connection.query_row("SELECT owner FROM notes", [], |row| row.get(0)).unwrap();
        assert_eq!(owner, id);

        let challenge = auth.request_recovery("old@example.test").unwrap().unwrap();
        auth.complete_challenge(Purpose::Verification, &challenge.token, password("a new password"), |_| true).unwrap();
        app.required();
        assert_eq!(state_of(&app, "old@example.test").1, "active");

        let local = app.scoped(&deployment_scope("app-one"), Verification::Local);
        local.signup("later@example.test", PASSWORD).unwrap();
        app.required();
        assert_eq!(state_of(&app, "later@example.test").1, "pending");
        assert_eq!(state_of(&app, "old@example.test").1, "active");
    }

    #[test]
    fn an_identity_database_from_before_operator_sessions_keeps_accounts_and_sessions() {
        let app = TempDb::new();
        let local = app.scoped(&deployment_scope("app-one"), Verification::Local);
        let old = local.signup("legacy@example.test", PASSWORD).unwrap();
        Connection::open(&app.0).unwrap().execute_batch("ALTER TABLE app_sessions DROP COLUMN entered_by").unwrap();

        let reopened = app.scoped(&deployment_scope("app-one"), Verification::Local);
        let session = sign_in(&reopened, "legacy@example.test", PASSWORD).unwrap();
        assert_eq!(session.user.user_id, old.user.user_id);
        assert_eq!(session.user.entered_by, None);
        assert_eq!(reopened.authenticate(Some(&old.token)).unwrap().unwrap().user_id, old.user.user_id);
    }

    #[test]
    fn an_identity_database_from_before_states_migrates_in_place() {
        let app = TempDb::new();
        let connection = Connection::open(&app.0).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE app_users (id TEXT PRIMARY KEY, email TEXT NOT NULL UNIQUE COLLATE NOCASE,
               password_hash TEXT NOT NULL,
               created_at INTEGER NOT NULL);
             CREATE TABLE app_sessions (token_hash TEXT PRIMARY KEY,
               user_id TEXT NOT NULL REFERENCES app_users(id) ON DELETE CASCADE, expires_at INTEGER NOT NULL);",
            )
            .unwrap();
        connection.execute(
            "INSERT INTO app_users (id, email, password_hash, created_at) VALUES ('legacy-id', 'legacy@example.test', ?1, 1)",
            [hash_password(PASSWORD).unwrap()],
        ).unwrap();
        let local = app.scoped(&deployment_scope("app-one"), Verification::Local);
        assert_eq!(state_of(&app, "legacy@example.test"), ("legacy-id".to_owned(), "active".to_owned(), None));
        assert_eq!(sign_in(&local, "legacy@example.test", PASSWORD).unwrap().user.user_id, "legacy-id");
    }

    #[test]
    fn dummy_hash_runs_the_full_kdf() {
        assert!(matches!(
            verify_password("correct horse battery", DUMMY_PASSWORD_HASH),
            Err(AuthError::InvalidCredentials)
        ));
    }

    #[test]
    fn a_stored_hash_naming_an_iteration_count_the_kernel_never_wrote_is_refused_fast() {
        let salt = "00".repeat(PASSWORD_SALT_BYTES);
        let huge = format!("pbkdf2-sha256$100000000${salt}${}", "00".repeat(PASSWORD_HASH_BYTES));
        assert!(parse_password_hash(&huge).is_none(), "an unwritten count must not reach the KDF");
        assert!(matches!(verify_password("correct horse battery", &huge), Err(AuthError::InvalidCredentials)));
        let mut weak = [0_u8; PASSWORD_HASH_BYTES];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            std::num::NonZeroU32::new(1).unwrap(),
            &[0; PASSWORD_SALT_BYTES],
            b"correct horse battery",
            &mut weak,
        );
        let one = format!("pbkdf2-sha256$1${salt}${}", hex::encode(weak));
        assert!(parse_password_hash(&one).is_none());
        assert!(matches!(verify_password("correct horse battery", &one), Err(AuthError::InvalidCredentials)));
    }

    #[test]
    fn a_malformed_stored_hash_answers_like_an_unknown_email() {
        for encoded in ["", "unrecognized", "pbkdf2-sha256$600000$00$00", &format!("{}$extra", DUMMY_PASSWORD_HASH)] {
            assert!(
                matches!(verify_password("correct horse battery", encoded), Err(AuthError::InvalidCredentials)),
                "{encoded}"
            );
        }
        assert!(parse_password_hash(&format!("pbkdf2-sha256$600000${}$00", "00".repeat(1_000_000))).is_none());
    }

    #[test]
    fn the_stored_hash_check_accepts_what_the_kernel_writes() {
        assert!(is_stored_password_hash(NO_PASSWORD));
        assert!(is_stored_password_hash(&hash_password("correct horse battery").unwrap()));
        assert!(is_stored_password_hash(&unusable_password_hash().unwrap()));
        assert!(is_stored_password_hash(DUMMY_PASSWORD_HASH));
        let (salt, hash) = ("00".repeat(PASSWORD_SALT_BYTES), "00".repeat(PASSWORD_HASH_BYTES));
        assert!(!is_stored_password_hash(&format!("pbkdf2-sha256$4294967295${salt}${hash}")));
        assert!(!is_stored_password_hash(&format!("pbkdf2-sha256$1${salt}${hash}")));
        assert!(!is_stored_password_hash(&format!("pbkdf2-sha256$600000${salt}")));
        assert!(!is_stored_password_hash(""));
    }
}
