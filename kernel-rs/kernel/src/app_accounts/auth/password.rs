use ring::{pbkdf2, rand::{SecureRandom, SystemRandom}};

use super::{AuthError, normalize_email};

pub const NO_PASSWORD: &str = "unset";
const MIN_PASSWORD_BYTES: usize = 8;
const MAX_PASSWORD_BYTES: usize = 1024;
const PASSWORD_HASH_ITERATIONS: u32 = 600_000;
const WRITTEN_HASH_ITERATIONS: &[u32] = &[PASSWORD_HASH_ITERATIONS];
pub(super) const PASSWORD_HASH_BYTES: usize = 32;
pub(super) const PASSWORD_SALT_BYTES: usize = 16;
pub(super) const DUMMY_PASSWORD_HASH: &str = "pbkdf2-sha256$600000$6c6974746c65626f782d64756d6d7921$0000000000000000000000000000000000000000000000000000000000000000";

pub(super) fn unusable_password_hash() -> Result<String, AuthError> {
    let mut hash = [0_u8; PASSWORD_HASH_BYTES];
    let mut salt = [0_u8; PASSWORD_SALT_BYTES];
    let random = SystemRandom::new();
    random.fill(&mut hash).map_err(|_| AuthError::PasswordHash)?;
    random.fill(&mut salt).map_err(|_| AuthError::PasswordHash)?;
    Ok(format!("pbkdf2-sha256${PASSWORD_HASH_ITERATIONS}${}${}", hex::encode(salt), hex::encode(hash)))
}

pub struct NewAccount {
    pub(super) email: String,
    pub(super) password_hash: String,
}

impl NewAccount {
    pub fn email(&self) -> &str {
        &self.email
    }

    pub fn prepare(email: &str, password: &str) -> Result<Self, AuthError> {
        let email = normalize_email(email)?;
        validate_password(password)?;
        Ok(Self {
            email,
            password_hash: hash_password(password)?,
        })
    }
}

pub struct NewPassword {
    pub(super) hash: String,
}

impl NewPassword {
    pub fn prepare(password: &str) -> Result<Self, AuthError> {
        validate_password(password)?;
        Ok(Self {
            hash: hash_password(password)?,
        })
    }
}

pub(in crate::app_accounts) struct StoredLogin {
    pub(super) user_id: String,
    pub(super) password_hash: String,
}

pub(in crate::app_accounts) struct VerifiedPassword(pub(super) StoredLogin);

pub(in crate::app_accounts) fn check_password(password: &str, stored: Option<StoredLogin>) -> Result<VerifiedPassword, AuthError> {
    let Some(stored) = stored.filter(|stored| stored.password_hash != NO_PASSWORD) else {
        let _ = verify_password(password, DUMMY_PASSWORD_HASH);
        return Err(AuthError::InvalidCredentials);
    };
    verify_password(password, &stored.password_hash)?;
    Ok(VerifiedPassword(stored))
}

pub fn validate_password(password: &str) -> Result<(), AuthError> {
    if !(MIN_PASSWORD_BYTES..=MAX_PASSWORD_BYTES).contains(&password.len()) {
        return Err(AuthError::WeakPassword);
    }
    Ok(())
}

pub(super) fn hash_password(password: &str) -> Result<String, AuthError> {
    let mut salt = [0_u8; PASSWORD_SALT_BYTES];
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| AuthError::PasswordHash)?;
    let mut hash = [0_u8; PASSWORD_HASH_BYTES];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        std::num::NonZeroU32::new(PASSWORD_HASH_ITERATIONS).ok_or(AuthError::PasswordHash)?,
        &salt,
        password.as_bytes(),
        &mut hash,
    );
    Ok(format!(
        "pbkdf2-sha256${PASSWORD_HASH_ITERATIONS}${}${}",
        hex::encode(salt),
        hex::encode(hash)
    ))
}

pub(super) struct PasswordHash {
    iterations: std::num::NonZeroU32,
    salt: [u8; PASSWORD_SALT_BYTES],
    expected: [u8; PASSWORD_HASH_BYTES],
}

pub(super) fn parse_password_hash(encoded: &str) -> Option<PasswordHash> {
    if encoded.len()
        > "pbkdf2-sha256".len() + 3 + 10 + PASSWORD_SALT_BYTES * 2 + PASSWORD_HASH_BYTES * 2
    {
        return None;
    }
    let mut parts = encoded.split('$');
    if parts.next() != Some("pbkdf2-sha256") {
        return None;
    }
    let iterations = parts
        .next()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| WRITTEN_HASH_ITERATIONS.contains(value))
        .and_then(std::num::NonZeroU32::new)?;
    let mut salt = [0; PASSWORD_SALT_BYTES];
    let mut expected = [0; PASSWORD_HASH_BYTES];
    hex::decode_to_slice(parts.next()?, &mut salt).ok()?;
    hex::decode_to_slice(parts.next()?, &mut expected).ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(PasswordHash { iterations, salt, expected })
}

pub fn is_stored_password_hash(hash: &str) -> bool {
    hash == NO_PASSWORD || parse_password_hash(hash).is_some()
}

pub(super) fn verify_password(password: &str, encoded: &str) -> Result<(), AuthError> {
    let (hash, recognized) = match parse_password_hash(encoded) {
        Some(hash) => (hash, true),
        None => (parse_password_hash(DUMMY_PASSWORD_HASH).ok_or(AuthError::PasswordHash)?, false),
    };
    let checked = pbkdf2::verify(
        pbkdf2::PBKDF2_HMAC_SHA256,
        hash.iterations,
        &hash.salt,
        password.as_bytes(),
        &hash.expected,
    )
    .map_err(|_| AuthError::InvalidCredentials);
    if recognized { checked } else { Err(AuthError::InvalidCredentials) }
}
