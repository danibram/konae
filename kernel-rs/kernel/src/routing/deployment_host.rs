use axum::http::{HeaderMap, header};

use crate::{AppState, Deployment, deployment_by_id, domain, path};

pub async fn deployment_for(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    if let Some(deployment) = deployment_for_host(state, headers).await { return Some(deployment); }
    let id = path::resolved_deployment_id(headers)?;
    deployment_by_id(state, id).await
}

pub async fn deployment_for_host(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    let host = headers.get(header::HOST)?.to_str().ok()?.split(':').next()?;
    if domain::Rules::of(state).installation_hosts.iter().any(|own| own.eq_ignore_ascii_case(host.trim_end_matches('.'))) {
        return None;
    }
    if let Some(deployment) = state.deployments.read().await.get(host).cloned() { return Some(deployment); }

    let id = if crate::installation::app_catalog::enabled(state) {
        crate::installation::app_catalog::route(state, "host", host).await.ok().flatten()?
    } else {
        domain::serving(state, host)?
    };
    deployment_by_id(state, &id).await
}

pub async fn deployment_for_request(state: &AppState, headers: &HeaderMap, path: &str) -> Option<Deployment> {
    if let Some(deployment) = deployment_for_host(state, headers).await { return Some(deployment); }
    let id = path::resolve(state, headers, path).await?.deployment_id?;
    deployment_by_id(state, &id).await
}
