use std::sync::Arc;

use axum::http::{HeaderMap, header};

use crate::{AppState, Deployment, domain, path};

pub async fn deployment_for(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    shared_deployment_for(state, headers).await.as_deref().cloned()
}

pub async fn deployment_for_host(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    shared_for_host(state, headers).await.as_deref().cloned()
}

pub(crate) async fn shared_deployment_for(state: &AppState, headers: &HeaderMap) -> Option<Arc<Deployment>> {
    if let Some(deployment) = shared_for_host(state, headers).await { return Some(deployment); }
    let id = path::resolved_deployment_id(headers)?;
    state.deployments.read().await.shared_by_id(id)
}

/// The app that a host probably names, without reading S3. The catalog still decides the route.
pub(crate) async fn expected_app(state: &AppState, headers: &HeaderMap) -> Option<Arc<Deployment>> {
    let host = headers.get(header::HOST)?.to_str().ok()?.split(':').next()?;
    let deployments = state.deployments.read().await;
    deployments.shared_by_host(host).or_else(|| deployments.shared_by_id(&domain::serving(state, host)?))
}

async fn shared_for_host(state: &AppState, headers: &HeaderMap) -> Option<Arc<Deployment>> {
    let host = headers.get(header::HOST)?.to_str().ok()?.split(':').next()?;
    if domain::Rules::of(state).installation_hosts.iter().any(|own| own.eq_ignore_ascii_case(host.trim_end_matches('.'))) {
        return None;
    }
    if let Some(deployment) = state.deployments.read().await.shared_by_host(host) { return Some(deployment); }

    let id = if crate::installation::app_catalog::enabled(state) {
        crate::installation::app_catalog::route(state, "host", host).await.ok().flatten()?
    } else {
        domain::serving(state, host)?
    };
    state.deployments.read().await.shared_by_id(&id)
}

pub(crate) async fn deployment_for_request(state: &AppState, headers: &HeaderMap, path: &str) -> Option<Arc<Deployment>> {
    if let Some(deployment) = shared_for_host(state, headers).await { return Some(deployment); }
    let id = path::resolve(state, headers, path).await?.deployment_id?;
    state.deployments.read().await.shared_by_id(&id)
}
