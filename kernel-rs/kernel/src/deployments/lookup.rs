use super::LiveDeployments;

use crate::{AppState, Deployment};

pub fn find_project_deployment(deployments: &LiveDeployments, project_id: &str) -> Option<Deployment> {
    deployments.values().find(|deployment| deployment.project_id == project_id).cloned()
}

pub async fn deployment_by_id(state: &AppState, id: &str) -> Option<Deployment> {
    state.deployments.read().await.by_id(id).cloned()
}

pub(crate) async fn register_deployment(state: &AppState, deployment: &Deployment) {
    state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
}

pub(crate) async fn deployment_exists(state: &AppState, id: &str) -> bool {
    state.deployments.read().await.by_id(id).is_some()
}

pub(crate) async fn deployment_at_release(state: &AppState, observed: &Deployment) -> Option<Deployment> {
    state
        .deployments
        .read()
        .await
        .by_id_where(&observed.id, |live| {
            live.project_id == observed.project_id && live.artifact_version == observed.artifact_version
        })
        .cloned()
}

pub(crate) async fn deployment_ids(state: &AppState) -> Vec<String> {
    state.deployments.read().await.values().map(|deployment| deployment.id.clone()).collect()
}
