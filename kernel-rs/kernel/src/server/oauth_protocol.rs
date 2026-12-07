use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use url::Url;

fn loopback(url: &Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

pub fn is_loopback(redirect: &str) -> bool {
    Url::parse(redirect).is_ok_and(|url| loopback(&url))
}

pub fn valid_redirect(redirect: &str) -> bool {
    Url::parse(redirect).is_ok_and(|url| {
        url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && (url.scheme() == "https" || loopback(&url))
    })
}

pub fn valid_challenge(challenge: &str) -> bool {
    challenge.len() == 43
        && challenge
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

pub fn valid_verifier(verifier: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
}

pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub fn code_location(mut uri: Url, code: &str, state: &str, issuer: &str) -> String {
    uri.query_pairs_mut()
        .append_pair("code", code)
        .append_pair("state", state)
        .append_pair("iss", issuer);
    uri.to_string()
}
