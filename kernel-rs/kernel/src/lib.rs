use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use aws_sdk_s3::Client as S3Client;
use axum::{
    Json, Router,
    body::Body,
    extract::{Path as AxumPath, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
#[cfg(test)]
use rusqlite::hooks::{AuthContext, Authorization};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(any(test, feature = "testing"))]
use tokio::sync::RwLock;
use uuid::Uuid;

pub mod actions;
pub mod app_accounts;
pub mod app_data;
pub mod app_folders;
pub mod app_lifecycle;
pub mod app_recovery;
mod body_file;
mod boxed_async;
pub mod copies;
pub mod deployments;
pub mod documents;
pub mod execution;
pub mod file_intake;
pub mod file_store;
pub mod files;
pub mod ftps;
pub mod ftps_declaration;
pub mod functions;
pub mod guard;
pub mod heap;
pub mod installation;
pub mod integrations;
pub mod modules;
pub mod notify;
pub(crate) mod ocr;
pub mod own_page;
pub mod refusal;
pub mod routing;
mod row_page;
pub mod schedule;
pub mod server;
pub mod size;
mod temporary;
pub use temporary::{private_dir_builder, private_file_options};
#[cfg(test)]
pub mod sqlite_bench;
pub mod usage;

pub(crate) use actions::sql::lower_sql_identifier;
pub use actions::{shape as action_shape, sql_rules};
pub use app_data::{connection as app_db, schema_change, schema_transform};
pub use app_folders::{folder, import, layout, package, sources};
pub use integrations::{calls, http, provider};

#[cfg(any(test, feature = "testing"))]
pub(crate) use actions::COLUMNS_CONVERTED;
pub use actions::{
    ActionBinding, ActionDefinition, ActionLock, ActionProgram, Ran, ResultBudget, SqlTok, SqlTokKind, action_lock,
    agent_sql_is_bounded_read, agent_sql_is_read_only, aggregate_select_list, bounded_row, bounded_rows,
    is_sql_word_cont, is_sql_word_start, json_sql, limit_index, resolve_bindings, run_mutation,
    run_mutation_on_connection, run_query, run_query_on_connection, sql_json, sql_tokens, unbounded_query_reason,
    validate_action, validate_declarations,
};
pub(crate) use actions::{QUERY_RESULT_TOO_LARGE, ResultTooLarge, browse_column_json_cost};
pub(crate) use app_data::database::restrict_function_database;
pub(crate) use app_data::database::table_has_column;
pub use app_data::database::{ensure_table_columns, query_rows, table_column_names};
pub use app_data::{
    DENIED_FUNCTIONS, MAX_APP_DATABASE_BYTES, MAX_LIKE_PATTERN_BYTES, arm_deadline, denied_function,
    exact_table_exists, initialize_database, limit_database_size, replace_database_file, restrict_database, use_wal,
};

pub use app_accounts::{accounts, auth, enter, google, invitations};
pub use functions::{http as functions_http, invocation as function_data, runtime as functions_runtime};
pub use installation::{inventory, mail, maintenance, recovery};
pub use routing::{artifact, domain, hostname, hosts, page, path, path_name, seo};
pub use server::{operator, runtime, security, throttle as limits, transfers};

pub use app_accounts::passkeys;
pub use app_accounts::{
    AuthInput, CookieSameSite, auth_error, auth_request, blocking, cleared_app_cookie, cookie_secure, http_only_cookie,
    login, logout, session, signup, too_many_attempts,
};
pub use app_accounts::{
    MAX_ALLOWLIST_ENTRIES, PASSWORD_REQUIRED, SIGNUP_REFUSED, SignInMethod, SignupMode, SignupPolicy,
    default_sign_in_methods, set_signup_policy, sign_in_methods_from_input, signup_policy_value,
};
pub use app_accounts::{app_cookie_name, authenticate_deployment, cookie_value, open_auth};
#[cfg(test)]
pub(crate) use deployments::swap_database_with;
#[cfg(any(test, feature = "testing"))]
pub use deployments::write_record_for_test;
pub use deployments::{BuildArtifact, DeployInput, ProjectInput};
pub use deployments::{Deployment, Installed, KERNEL_VERSION, ReleasedSettings, Settings, is_private};
#[cfg(test)]
pub(crate) use deployments::{FAILING_RELEASE_STEPS, released_settings};
pub use deployments::{
    deploy, deploy_import_held, deploy_input, remove_staged_dist, remove_stale_dist, stage_local_artifact, staged_dist,
    staged_server, switch_dist,
};
pub use deployments::{deployment_by_id, find_project_deployment};
pub use deployments::{
    load_deployments, persist_deployment, persist_folder_snapshot, persist_folder_snapshot_with_transforms,
    persist_release,
};
pub(crate) use routing::serve_key_with_routes;
pub use routing::{
    ArtifactCache, artifact_response, count_page_view, etag_matches, login_page, private_login_page, read_artifact,
    serve_artifact, serve_key, serve_root,
};
pub use routing::{content_type, deployment_url, safe_slug};
pub use routing::{deployment_for, deployment_for_host};
pub(crate) use server::Operation;
pub use server::{Running, Startup, bind, enroll_storage_app, start, start_locked, state_from_env};
pub use server::{draining_listener, health, listen, request_peer, same_origin, serve, shutdown_signal, stack};

use auth::{AuthError, AuthService, AuthUser};
#[cfg(any(test, feature = "testing"))]
use limits::Guards;

pub use actions::invoke_action;
pub use app_data::{
    AppLock, Held, LockMap, NamedLockGuard, ProjectPublication, database_lock, database_path, named_lock,
};
pub use app_data::{DatabaseBackup, backup_dir, create_backup, list_backups, restore_backup};
pub use app_data::{
    admin_database, admin_database_with, admin_delete_row, admin_insert_row, admin_update_cell, browse_table,
    inspect_database, quote_identifier, run_admin_sql, table_columns, table_exists, value_to_sql,
};
pub use server::AppState;
pub use server::operator::operator_command;

pub fn copy_bucket_from_env() -> Result<Option<(S3Client, String)>> {
    let settings = match app_recovery::StorageConfig::from_env()? {
        Some(config) => Some(config.s3),
        None => file_store::S3Settings::copies(&file_store::env_var)?,
    };
    Ok(settings.map(|settings| (file_store::s3_client(&settings), settings.bucket)))
}

pub async fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("file");
    let temp = path.with_file_name(format!(".{name}.tmp-{}", Uuid::new_v4()));
    let result = async {
        tokio::fs::write(&temp, bytes).await?;
        if copies::disk::selected() {
            tokio::fs::File::open(&temp).await?.sync_all().await?;
        }
        tokio::fs::rename(&temp, path).await?;
        if copies::disk::selected()
            && let Some(parent) = path.parent()
        {
            tokio::fs::File::open(parent).await?.sync_all().await?;
        }
        Ok(())
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temp).await;
    }
    result
}

pub(crate) fn optional_file<T>(result: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn optional_env(name: &str) -> std::result::Result<Option<String>, std::env::VarError> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) async fn rename_existing(source: &Path, target: &Path) -> std::io::Result<bool> {
    let exists = tokio::fs::try_exists(source).await?;
    if exists {
        tokio::fs::rename(source, target).await?;
    }
    Ok(exists)
}

pub(crate) async fn write_optional(path: &Path, bytes: Option<&[u8]>) -> std::io::Result<()> {
    match bytes {
        Some(bytes) => write_atomic(path, bytes).await,
        None => optional_file(tokio::fs::remove_file(path).await).map(|_| ()),
    }
}

pub(crate) const MAX_INTAKE_PATH_BYTES: usize = 1024;

pub(crate) fn check_intake_path(path: Option<&str>, label: impl std::fmt::Display) -> anyhow::Result<()> {
    use anyhow::Context;
    let path = path
        .filter(|path| {
            !path.is_empty()
                && path.len() <= MAX_INTAKE_PATH_BYTES
                && !path.starts_with('/')
                && !path.contains('\\')
                && !path.bytes().any(|byte| byte.is_ascii_control())
        })
        .with_context(|| {
            format!("{label} must be a normalized relative path of at most {MAX_INTAKE_PATH_BYTES} bytes.")
        })?;
    anyhow::ensure!(safe_relative_path(path), "{label} must not contain empty, '.' or '..' components.");
    Ok(())
}

pub(crate) fn valid_component_id(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub fn accepted_owner_id(value: &str) -> bool {
    (1..=80).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

pub fn encode_base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub fn decode_base64(value: &str) -> Result<Vec<u8>> {
    use base64::{
        Engine, alphabet,
        engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig, general_purpose::STANDARD},
    };
    const LEGACY: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::RequireNone)
            .with_decode_allow_trailing_bits(true),
    );
    let normalized = value.trim().trim_start_matches("data:").split_once(',').map_or(value, |(_, encoded)| encoded);
    if let Ok(bytes) = STANDARD.decode(normalized) {
        return Ok(bytes);
    }
    let mut encoded: Vec<_> = normalized
        .bytes()
        .filter(|byte| *byte != b'=' && !byte.is_ascii_whitespace())
        .map(|byte| match byte {
            b'-' => b'+',
            b'_' => b'/',
            other => other,
        })
        .collect();
    let valid_last_byte = |byte: &u8| byte.is_ascii_alphanumeric() || b"+/".contains(byte);
    if encoded.len() % 4 == 1 && encoded.last().is_some_and(valid_last_byte) {
        encoded.pop();
    }
    LEGACY.decode(encoded).map_err(|_| anyhow::anyhow!("Initial database must be base64."))
}

pub use konae_backup::{is_lower_sha256, safe_relative_path};

pub use konae_backup::read_s3_bytes;

pub use konae_backup::list_s3_keys;

pub const DEFAULT_SETUP_KEY: &str = "local-development-key";

pub fn is_local_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host.ends_with(".localhost")
        || host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|address| address.is_loopback())
}
pub fn digest(bytes: &[u8]) -> String {
    hex::encode(<sha2::Sha256 as sha2::Digest>::digest(bytes))
}

pub fn base64url(value: &str) -> Result<Vec<u8>> {
    anyhow::ensure!(
        !value.is_empty()
            && value.len() % 4 != 1
            && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
        "Invalid base64url encoding."
    );
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| anyhow::anyhow!("Noncanonical base64url encoding."))
}

pub fn program() -> String {
    std::env::args()
        .next()
        .and_then(|path| Path::new(&path).file_name().map(|name| name.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "kernel".into())
}

pub(crate) fn duration_since_unix_epoch() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

pub fn now_ms() -> u64 {
    duration_since_unix_epoch().as_millis() as u64
}

pub fn saturating_now_ms() -> i64 {
    duration_since_unix_epoch().as_millis().min(i64::MAX as u128) as i64
}
pub fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}
pub fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

pub fn refusal_error(refused: &refusal::Refusal) -> Response {
    (StatusCode::BAD_REQUEST, axum::Extension(refused.clone()), Json(refused.http_body())).into_response()
}

#[cfg(any(test, feature = "testing"))]
#[allow(dead_code, unused_imports)]
pub mod tests;
