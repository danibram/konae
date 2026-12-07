pub mod calls;
pub mod http;
pub mod provider;

const UNSIGNABLE_HEADERS: [&str; 5] = ["authorization", "cookie", "host", "content-type", "content-length"];

pub(crate) fn valid_signature_header(header: &str) -> bool {
    !header.is_empty()
        && header.len() <= 64
        && header.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && !UNSIGNABLE_HEADERS.contains(&header.to_ascii_lowercase().as_str())
}

pub(crate) fn valid_secret_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}
