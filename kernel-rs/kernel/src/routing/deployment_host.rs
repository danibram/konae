use axum::http::{HeaderMap, header};

use crate::{AppState, Deployment, deployment_by_id, domain, path};

pub async fn deployment_for(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    if let Some(deployment) = deployment_for_host(state, headers).await {
        return Some(deployment);
    }
    let id = path::resolved_deployment_id(headers)?;
    deployment_by_id(state, id).await
}

pub async fn deployment_for_host(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    let host = headers
        .get(header::HOST)?
        .to_str()
        .ok()?
        .split(':')
        .next()?;
    if domain::Rules::of(state).installation_hosts.iter().any(|own| own.eq_ignore_ascii_case(host.trim_end_matches('.'))) {
        return None;
    }
    let deployments = state.deployments.read().await;
    if let Some(deployment) = deployments.get(host) {
        return Some(deployment.clone());
    }

    let id = domain::serving(state, host)?;
    deployments.values().find(|deployment| deployment.id == id).cloned()
}

pub async fn deployment_for_request(state: &AppState, headers: &HeaderMap, path: &str) -> Option<Deployment> {
    if let Some(deployment) = deployment_for_host(state, headers).await {
        return Some(deployment);
    }
    let id = path::resolve(state, headers, path).await?.deployment_id?;
    deployment_by_id(state, &id).await
}
