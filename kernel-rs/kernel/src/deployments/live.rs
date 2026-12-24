use std::{collections::HashMap, sync::Arc};

use super::Deployment;

/// Readers can finish with the version they selected while a publication replaces it.
#[derive(Clone, Default)]
pub struct LiveDeployments {
    hosts: HashMap<String, Arc<Deployment>>,
}

impl LiveDeployments {
    pub(crate) fn shared_by_id(&self, id: &str) -> Option<Arc<Deployment>> {
        self.hosts.values().find(|app| app.id == id).cloned()
    }

    pub(crate) fn by_id_mut(&mut self, id: &str) -> Option<&mut Deployment> {
        self.hosts.values_mut().find(|app| app.id == id).map(Arc::make_mut)
    }

    pub(crate) fn shared_by_host(&self, host: &str) -> Option<Arc<Deployment>> {
        self.hosts.get(host).cloned()
    }

    pub fn contains_key(&self, host: &str) -> bool {
        self.hosts.contains_key(host)
    }

    pub fn get(&self, host: &str) -> Option<&Deployment> {
        self.hosts.get(host).map(Arc::as_ref)
    }

    pub fn values(&self) -> impl Iterator<Item = &Deployment> {
        self.hosts.values().map(Arc::as_ref)
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.hosts.keys()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Deployment)> {
        self.hosts.iter().map(|(host, app)| (host, app.as_ref()))
    }

    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }

    pub fn insert(&mut self, host: String, app: Deployment) {
        self.hosts.insert(host, Arc::new(app));
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&String, &Deployment) -> bool) {
        self.hosts.retain(|host, app| keep(host, app));
    }

    pub(crate) fn remove(&mut self, host: &str) -> Option<Arc<Deployment>> {
        self.hosts.remove(host)
    }
}

#[cfg(any(test, feature = "testing"))]
impl LiveDeployments {
    pub fn get_mut(&mut self, host: &str) -> Option<&mut Deployment> {
        self.hosts.get_mut(host).map(Arc::make_mut)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Deployment> {
        self.hosts.values_mut().map(Arc::make_mut)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&String, &mut Deployment)> {
        self.hosts.iter_mut().map(|(host, app)| (host, Arc::make_mut(app)))
    }

    pub fn clear(&mut self) {
        self.hosts.clear();
    }
}

#[cfg(any(test, feature = "testing"))]
impl<const N: usize> From<[(String, Deployment); N]> for LiveDeployments {
    fn from(entries: [(String, Deployment); N]) -> Self {
        Self { hosts: entries.map(|(host, app)| (host, Arc::new(app))).into() }
    }
}

impl std::ops::Index<&str> for LiveDeployments {
    type Output = Deployment;

    fn index(&self, host: &str) -> &Deployment {
        &self.hosts[host]
    }
}
