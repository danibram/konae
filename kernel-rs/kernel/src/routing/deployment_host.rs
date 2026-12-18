use std::sync::Arc;

use axum::http::{HeaderMap, header};

use crate::{AppState, Deployment, domain, path};

pub async fn deployment_for(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    map_deployment(state, headers, None, Clone::clone).await
}

pub async fn deployment_for_host(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    shared_for_host(state, headers).await.as_deref().cloned()
}

async fn shared_for_host(state: &AppState, headers: &HeaderMap) -> Option<Arc<Deployment>> {
    let host = headers.get(header::HOST)?.to_str().ok()?.split(':').next()?;
    if domain::Rules::of(state).installation_hosts.iter().any(|own| own.eq_ignore_ascii_case(host.trim_end_matches('.'))) {
        return None;
    }
    if let Some(deployment) = state.deployments.read().await.shared_by_host(host) {
        return Some(deployment);
    }

    let id = if crate::installation::app_catalog::enabled(state) {
        crate::installation::app_catalog::route(state, "host", host).await.ok().flatten()?
    } else {
        domain::serving(state, host)?
    };
    state.deployments.read().await.shared_by_id(&id)
}

pub async fn deployment_for_request(state: &AppState, headers: &HeaderMap, path: &str) -> Option<Deployment> {
    map_deployment(state, headers, Some(path), Clone::clone).await
}

pub(crate) async fn map_deployment<T>(
    state: &AppState,
    headers: &HeaderMap,
    unresolved_path: Option<&str>,
    project: impl FnOnce(&Deployment) -> T,
) -> Option<T> {
    shared_deployment_for(state, headers, unresolved_path).await.as_deref().map(project)
}

pub(crate) async fn shared_deployment_for(
    state: &AppState,
    headers: &HeaderMap,
    unresolved_path: Option<&str>,
) -> Option<Arc<Deployment>> {
    if let Some(result) = shared_for_host(state, headers).await {
        return Some(result);
    }
    let resolved;
    let id = match unresolved_path {
        Some(path) => {
            resolved = path::resolve(state, headers, path).await?.deployment_id?;
            resolved.as_str()
        }
        None => path::resolved_deployment_id(headers)?,
    };
    state.deployments.read().await.shared_by_id(id)
}
