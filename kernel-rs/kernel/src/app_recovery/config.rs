use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use konae_backup::CopyKey;

use crate::file_store::{S3Settings, Vars};

const APP_ID: &str = "KONAE_DURABILITY_APP_ID";
const SECRET: &str = "KONAE_DURABILITY_SECRET";
const BOOTSTRAP: &str = "KONAE_DURABILITY_BOOTSTRAP";
const BUCKET: &str = "KONAE_DURABILITY_S3_BUCKET";
const ENDPOINT: &str = "KONAE_DURABILITY_S3_ENDPOINT";
const REGION: &str = "KONAE_DURABILITY_S3_REGION";
const ACCESS_KEY: &str = "KONAE_DURABILITY_S3_ACCESS_KEY";
const SECRET_KEY: &str = "KONAE_DURABILITY_S3_SECRET_KEY";
const PATH_STYLE: &str = "KONAE_DURABILITY_S3_PATH_STYLE";
const SETTINGS: [&str; 9] = [
    APP_ID, SECRET, BOOTSTRAP, BUCKET, ENDPOINT, REGION, ACCESS_KEY, SECRET_KEY, PATH_STYLE,
];

pub(crate) struct Config {
    pub(crate) app_id: String,
    pub(crate) bootstrap: bool,
    pub(crate) s3: S3Settings,
    pub(crate) key: Arc<CopyKey>,
}

impl Config {
    pub(crate) fn from_env() -> Result<Option<Self>> {
        Self::parse(&|name| std::env::var(name).ok())
    }

    fn parse(get: Vars<'_>) -> Result<Option<Self>> {
        if !SETTINGS.iter().any(|name| get(name).is_some()) {
            return Ok(None);
        }

        let required = |name: &str| {
            get(name)
                .filter(|value| !value.trim().is_empty())
                .with_context(|| format!("{name} is required for app durability."))
        };
        let app_id = required(APP_ID)?;
        ensure!(
            crate::runtime::valid_app_id(&app_id),
            "{APP_ID} is not a valid app ID."
        );
        let secret = required(SECRET)?;
        ensure!(secret.len() >= 32, "{SECRET} must be at least 32 bytes.");
        let s3 = S3Settings {
            bucket: required(BUCKET)?,
            endpoint: required(ENDPOINT)?,
            region: get(REGION).unwrap_or_else(|| "us-east-1".into()),
            access_key: required(ACCESS_KEY)?,
            secret_key: required(SECRET_KEY)?,
            path_style: flag(get, PATH_STYLE, true)?,
            prefix: String::new(),
        };
        Ok(Some(Self {
            app_id,
            bootstrap: flag(get, BOOTSTRAP, false)?,
            s3,
            key: Arc::new(CopyKey::derive(&secret)),
        }))
    }
}

fn flag(get: Vars<'_>, name: &str, default: bool) -> Result<bool> {
    match get(name).as_deref() {
        None => Ok(default),
        Some("1" | "true") => Ok(true),
        Some("0" | "false") => Ok(false),
        Some(_) => bail!("{name} must be 1 or 0."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(name: &str) -> Option<String> {
        let value = match name {
            APP_ID => "app_recovery-test",
            SECRET => "a separate app recovery test secret",
            BUCKET => "app-recovery",
            ENDPOINT => "http://127.0.0.1:9000",
            ACCESS_KEY => "app-recovery-owner",
            SECRET_KEY => "app-recovery-password",
            _ => return None,
        };
        Some(value.into())
    }

    #[test]
    fn durability_requires_an_explicit_app_and_separate_credentials() -> Result<()> {
        assert!(Config::parse(&|_| None)?.is_none());
        assert!(Config::parse(&|name| (name == BUCKET).then(|| "app-recovery".into())).is_err());
        let config =
            Config::parse(&settings)?.expect("The complete configuration enables recovery.");
        assert_eq!(config.app_id, "app_recovery-test");
        assert_eq!(config.s3.bucket, "app-recovery");
        assert_eq!(config.s3.region, "us-east-1");
        assert!(config.s3.path_style);
        assert!(!config.bootstrap);
        Ok(())
    }

    #[test]
    fn bootstrapping_requires_an_explicit_flag() -> Result<()> {
        let enabled = |name| {
            if name == BOOTSTRAP {
                return Some("1".into());
            }
            settings(name)
        };
        assert!(Config::parse(&enabled)?.unwrap().bootstrap);
        let invalid = |name| {
            if name == BOOTSTRAP {
                return Some("skip".into());
            }
            settings(name)
        };
        assert!(Config::parse(&invalid).is_err());
        Ok(())
    }
}
