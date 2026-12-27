pub mod artifact;
pub mod domain;
pub mod hostname;
pub mod hosts;
pub mod page;
pub mod path;
pub mod path_name;
pub mod seo;

mod serving;
#[cfg(test)]
mod hostreads;
pub(crate) use serving::remote_failure;
mod public_asset;
pub(crate) use public_asset::public_asset;
mod deployment_host;
mod address;
mod records;

pub use serving::{serve_root, login_page, serve_artifact, serve_key, count_page_view, read_artifact, private_login_page, ArtifactCache, etag_matches, artifact_response};
pub use deployment_host::{deployment_for, deployment_for_host};
pub(crate) use deployment_host::{deployment_for_request, expected_app, shared_deployment_for};
pub use address::{deployment_url, safe_slug, content_type, is_dns_label};
pub(crate) use serving::serve_key_with_routes;
pub(crate) use serving::{not_found_response, require_page_session};
pub(crate) use address::{is_reserved_action_segment, valid_action_path};

/// Drops the in-memory addresses so the next lookup reads the recovered records.
pub(crate) fn reload_addresses(state: &crate::AppState) {
    path::reload(state);
    domain::reload(state);
    hostname::reload(state);
}
