use std::sync::Arc;

use axum::http::{HeaderMap, header};

use crate::{AppState, Deployment, app_recovery::RequiredStores, domain, path};

pub async fn deployment_for(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    shared_deployment_for(state, headers).await.as_deref().cloned()
}

pub async fn deployment_for_host(state: &AppState, headers: &HeaderMap) -> Option<Deployment> {
    shared_for_host(state, headers).await.ok().flatten().as_deref().cloned()
}

pub(crate) async fn shared_deployment_for(state: &AppState, headers: &HeaderMap) -> Option<Arc<Deployment>> {
    if let Some(deployment) = shared_for_host(state, headers).await.ok().flatten() {
        return Some(deployment);
    }
    let id = path::resolved_deployment_id(headers)?;
    state.deployments.read().await.shared_by_id(id)
}

pub(crate) struct LikelyApp(Arc<Deployment>);

impl LikelyApp {
    pub(crate) fn of(state: &AppState, headers: &HeaderMap) -> Option<Self> {
        let host = headers.get(header::HOST)?.to_str().ok()?.split(':').next()?;
        let deployments = state.deployments.try_read().ok()?;
        let app = deployments
            .shared_by_host(host)
            .or_else(|| deployments.shared_by_id(&domain::serving_if_loaded(state, host)?))?;
        Some(Self(app))
    }

    pub(crate) fn check_heads_early(&self, state: &AppState, stores: RequiredStores) {
        state.app_recovery.check_heads_early(&self.0.id, stores);
    }
}

async fn shared_for_host(state: &AppState, headers: &HeaderMap) -> anyhow::Result<Option<Arc<Deployment>>> {
    let Some(host) = headers.get(header::HOST).and_then(|host| host.to_str().ok()?.split(':').next()) else {
        return Ok(None);
    };
    if domain::Rules::of(state)
        .installation_hosts
        .iter()
        .any(|own| own.eq_ignore_ascii_case(host.trim_end_matches('.')))
    {
        return Ok(None);
    }
    if let Some(deployment) = state.deployments.read().await.shared_by_host(host) {
        return Ok(Some(deployment));
    }

    let id = if crate::installation::app_catalog::enabled(state) {
        crate::installation::app_catalog::route(state, "host", host).await?
    } else {
        domain::serving(state, host)
    };
    let Some(id) = id else { return Ok(None) };
    Ok(state.deployments.read().await.shared_by_id(&id))
}

pub(crate) async fn deployment_for_request(
    state: &AppState,
    headers: &HeaderMap,
    path: &str,
) -> anyhow::Result<Option<Arc<Deployment>>> {
    if let Some(deployment) = shared_for_host(state, headers).await? {
        return Ok(Some(deployment));
    }
    let Some(id) = path::resolve(state, headers, path).await?.and_then(|found| found.deployment_id) else {
        return Ok(None);
    };
    Ok(state.deployments.read().await.shared_by_id(&id))
}
