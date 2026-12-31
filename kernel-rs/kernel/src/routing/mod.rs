pub mod artifact;
pub mod domain;
pub mod hostname;
pub mod hosts;
pub mod page;
pub mod path;
pub mod path_name;
pub mod seo;

#[cfg(test)]
mod hostreads;
mod serving;
pub(crate) use serving::remote_failure;
mod public_asset;
pub(crate) use public_asset::public_asset;
mod address;
mod deployment_host;
mod records;

pub use address::{content_type, deployment_url, is_dns_label, safe_slug};
pub(crate) use address::{is_reserved_action_segment, valid_action_path};
pub(crate) use deployment_host::{LikelyApp, deployment_for_request, shared_deployment_for};
pub use deployment_host::{deployment_for, deployment_for_host};
pub(crate) use serving::serve_key_with_routes;
pub use serving::{
    ArtifactCache, artifact_response, count_page_view, etag_matches, login_page, private_login_page, read_artifact,
    serve_artifact, serve_key, serve_root,
};
pub(crate) use serving::{not_found_response, require_page_session};

/// Drops the in-memory addresses so the next lookup reads the recovered records.
pub(crate) fn reload_addresses(state: &crate::AppState) {
    path::reload(state);
    domain::reload(state);
    hostname::reload(state);
}
