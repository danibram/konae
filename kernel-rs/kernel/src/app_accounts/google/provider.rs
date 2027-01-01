use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use axum::http::header;
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::Deserialize;
use serde_json::Value;

use super::{CHECKS, NOT_AUTHORITATIVE, UNVERIFIED};
use crate::auth::{self, VerifiedIdentity};

const MAX_JWKS_BYTES: usize = 64 * 1024;
const REFETCH_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_TOKEN_RESPONSE_BYTES: usize = 64 * 1024;

const AUTHORIZE: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN: &str = "https://oauth2.googleapis.com/token";
const JWKS: &str = "https://www.googleapis.com/oauth2/v3/certs";
const ISSUERS: [&str; 2] = ["https://accounts.google.com", "accounts.google.com"];

#[derive(Clone, Debug)]
struct Endpoints {
    authorize: String,
    token: String,
    jwks: String,
    issuers: Vec<String>,
}

impl Endpoints {
    fn google() -> Self {
        Self {
            authorize: AUTHORIZE.into(),
            token: TOKEN.into(),
            jwks: JWKS.into(),
            issuers: ISSUERS.iter().map(|issuer| (*issuer).to_owned()).collect(),
        }
    }

    fn fake(base: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self {
            authorize: format!("{base}/authorize"),
            token: format!("{base}/token"),
            jwks: format!("{base}/jwks"),
            issuers: vec![base.to_owned()],
        }
    }
}

pub struct Google {
    endpoints: Endpoints,
    http: reqwest::Client,
    keys: Mutex<Option<KeyCache>>,
}

pub struct Client {
    pub(super) id: String,
    pub(super) secret: String,
}

struct KeyCache {
    keys: Vec<Jwk>,
    fetched_at: Instant,
    fresh_until: Instant,
}

#[derive(Clone, Deserialize)]
pub(super) struct Jwk {
    kid: String,
    kty: String,
    #[serde(default)]
    alg: Option<String>,
    #[serde(default, rename = "use")]
    usage: Option<String>,
    n: String,
    e: String,
}

impl Google {
    pub fn real() -> Self {
        Self::with(Endpoints::google())
    }

    pub fn from_env(public_origin: &str) -> Result<Self> {
        for retired in ["KONAE_GOOGLE_CLIENT_ID", "KONAE_GOOGLE_CLIENT_SECRET"] {
            if std::env::var(retired).is_ok_and(|value| !value.is_empty()) {
                eprintln!(
                    "{retired} is no longer read. Each app's owner sets the app's own Google client in Settings > Access > Users."
                );
            }
        }
        let Some(base) = std::env::var("KONAE_GOOGLE_TEST_ISSUER").ok().filter(|v| !v.is_empty()) else {
            return Ok(Self::real());
        };
        if !cfg!(debug_assertions) {
            bail!("KONAE_GOOGLE_TEST_ISSUER works only in a development build. Unset it.");
        }
        ensure!(
            local_http(public_origin) && local_http(&base),
            "KONAE_GOOGLE_TEST_ISSUER needs a local HTTP public origin and a local HTTP issuer."
        );
        Ok(Self::with(Endpoints::fake(&base)))
    }

    fn with(endpoints: Endpoints) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .expect("an HTTP client");
        Self { endpoints, http, keys: Mutex::new(None) }
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn for_test(base: &str) -> Self {
        Self::with(Endpoints::fake(base))
    }

    pub(super) fn authorization_endpoint(&self) -> &str {
        &self.endpoints.authorize
    }

    #[cfg(test)]
    pub(super) fn key_endpoint(&self) -> &str {
        &self.endpoints.jwks
    }

    #[cfg(test)]
    pub(super) fn backdate_key_cache(&self, expired: bool) {
        let mut keys = self.keys.lock().unwrap();
        let cache = keys.as_mut().expect("the fixture fetched keys");
        if expired {
            cache.fresh_until = Instant::now() - Duration::from_secs(1);
        } else {
            cache.fetched_at = Instant::now() - REFETCH_COOLDOWN - Duration::from_secs(1);
        }
    }

    pub(super) async fn verify(
        &self,
        token: &str,
        client_id: &str,
        nonce: &str,
        now: i64,
    ) -> std::result::Result<VerifiedIdentity, &'static str> {
        if token.len() > 16384 {
            return Err(CHECKS);
        }
        let mut parts = token.split('.');
        let (Some(header), Some(claims), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(CHECKS);
        };
        #[derive(Deserialize)]
        struct Header {
            alg: String,
            kid: String,
            #[serde(default)]
            crit: Vec<String>,
        }
        let decoded: Header =
            crate::base64url(header).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).ok_or(CHECKS)?;
        if decoded.alg != "RS256" || !decoded.crit.is_empty() {
            return Err(CHECKS);
        }
        let key = self.key(&decoded.kid).await.ok_or(CHECKS)?;
        let (n, e, signature) = match (crate::base64url(&key.n), crate::base64url(&key.e), crate::base64url(signature))
        {
            (Ok(n), Ok(e), Ok(signature)) => (n, e, signature),
            _ => return Err(CHECKS),
        };
        RsaPublicKeyComponents { n, e }
            .verify(&RSA_PKCS1_2048_8192_SHA256, format!("{header}.{claims}").as_bytes(), &signature)
            .map_err(|_| CHECKS)?;
        let claims: Value =
            crate::base64url(claims).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).ok_or(CHECKS)?;
        let issuer = claims["iss"].as_str().unwrap_or("");
        let audience_ok = match &claims["aud"] {
            Value::String(aud) => aud == client_id,
            Value::Array(list) => {
                list.iter().any(|aud| aud.as_str() == Some(client_id)) && claims["azp"].as_str() == Some(client_id)
            }
            _ => false,
        };
        let exp = claims["exp"].as_i64().unwrap_or(0);
        let iat = claims["iat"].as_i64().unwrap_or(i64::MAX);
        if !self.endpoints.issuers.iter().any(|allowed| allowed == issuer)
            || !audience_ok
            || exp <= now
            || iat > now + 300
            || claims["nonce"].as_str() != Some(nonce)
        {
            return Err(CHECKS);
        }
        let verified = claims["email_verified"] == Value::Bool(true) || claims["email_verified"] == "true";
        let email = claims["email"].as_str().unwrap_or("");
        if !verified || auth::normalize_email(email).is_err() {
            return Err(UNVERIFIED);
        }
        if !google_vouches_for(email, claims["hd"].as_str()) {
            return Err(NOT_AUTHORITATIVE);
        }
        Ok(VerifiedIdentity { email: email.to_owned() })
    }

    pub(super) async fn key(&self, kid: &str) -> Option<Jwk> {
        {
            let cache = self.keys.lock().unwrap();
            if let Some(cache) = cache.as_ref().filter(|cache| cache.fresh_until > Instant::now()) {
                if let Some(key) = cache.keys.iter().find(|key| key.kid == kid) {
                    return Some(key.clone());
                }
                if cache.fetched_at.elapsed() < REFETCH_COOLDOWN {
                    return None;
                }
            }
        }
        let fetched = self.fetch_keys().await.ok()?;
        let key = fetched.keys.iter().find(|key| key.kid == kid).cloned();
        *self.keys.lock().unwrap() = Some(fetched);
        key
    }

    async fn fetch_keys(&self) -> Result<KeyCache> {
        let response = self.http.get(&self.endpoints.jwks).send().await?;
        ensure!(response.status().is_success(), "Google keys answered {}.", response.status());
        let max_age = response
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                value.split(',').find_map(|part| part.trim().strip_prefix("max-age=")?.parse::<u64>().ok())
            })
            .unwrap_or(3600)
            .clamp(60, 24 * 3600);
        let bytes = read_capped(response, MAX_JWKS_BYTES).await?;
        #[derive(Deserialize)]
        struct Jwks {
            keys: Vec<Jwk>,
        }
        let keys: Vec<Jwk> = serde_json::from_slice::<Jwks>(&bytes)?
            .keys
            .into_iter()
            .filter(|key| {
                key.kty == "RSA"
                    && key.alg.as_deref().is_none_or(|alg| alg == "RS256")
                    && key.usage.as_deref().is_none_or(|usage| usage == "sig")
            })
            .take(16)
            .collect();
        let fetched_at = Instant::now();
        Ok(KeyCache { keys, fetched_at, fresh_until: fetched_at + Duration::from_secs(max_age) })
    }

    pub(super) async fn exchange(
        &self,
        client: &Client,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<String> {
        let response = self
            .http
            .post(&self.endpoints.token)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("client_id", client.id.as_str()),
                ("client_secret", client.secret.as_str()),
                ("redirect_uri", redirect_uri),
                ("code_verifier", verifier),
            ])
            .send()
            .await?;
        ensure!(response.status().is_success(), "Google's token endpoint answered {}.", response.status());
        let body: Value = serde_json::from_slice(&read_capped(response, MAX_TOKEN_RESPONSE_BYTES).await?)?;
        body["id_token"].as_str().map(str::to_owned).context("Google answered without an ID token.")
    }
}

pub(super) fn google_vouches_for(email: &str, hosted_domain: Option<&str>) -> bool {
    let Some((_, domain)) = email.rsplit_once('@') else { return false };
    domain.eq_ignore_ascii_case("gmail.com") || hosted_domain.is_some_and(|hd| hd.eq_ignore_ascii_case(domain))
}

async fn read_capped(mut response: reqwest::Response, cap: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        bytes.extend_from_slice(&chunk);
        ensure!(bytes.len() <= cap, "The answer exceeds {cap} bytes.");
    }
    Ok(bytes)
}

pub(super) fn local_http(origin: &str) -> bool {
    url::Url::parse(origin).is_ok_and(|url| {
        url.scheme() == "http"
            && url.host_str().is_some_and(|host| {
                host == "localhost" || host == "127.0.0.1" || host == "[::1]" || host.ends_with(".localhost")
            })
    })
}
