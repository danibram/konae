use axum::http::{HeaderMap, header};

use crate::{AppState, Deployment, deployment_by_id, domain, path};

pub async fn deployment_for(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    map_deployment(state, headers, None, Clone::clone).await
}

pub async fn deployment_for_host(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    map_host(state, headers, Clone::clone).await
}

async fn map_host<T>(
    state: &AppState,
    headers: &HeaderMap,
    project: impl Fn(&Deployment) -> T,
) -> Option<T> {
    let host = headers.get(header::HOST)?.to_str().ok()?.split(':').next()?;
    if domain::Rules::of(state).installation_hosts.iter().any(|own| own.eq_ignore_ascii_case(host.trim_end_matches('.'))) {
        return None;
    }
    if let Some(deployment) = state.deployments.read().await.get(host).map(&project) { return Some(deployment); }

    let id = if crate::installation::app_catalog::enabled(state) {
        crate::installation::app_catalog::route(state, "host", host).await.ok().flatten()?
    } else {
        domain::serving(state, host)?
    };
    deployment_by_id(state, &id).await.as_ref().map(project)
}

pub async fn deployment_for_request(state: &AppState, headers: &HeaderMap, path: &str) -> Option<Deployment> {
    map_deployment(state, headers, Some(path), Clone::clone).await
}

pub(crate) async fn map_deployment<T>(
    state: &AppState,
    headers: &HeaderMap,
    unresolved_path: Option<&str>,
    project: impl Fn(&Deployment) -> T,
) -> Option<T> {
    if let Some(result) = map_host(state, headers, &project).await {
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
    deployment_by_id(state, id).await.as_ref().map(project)
}
