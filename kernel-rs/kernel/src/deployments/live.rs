use std::{collections::HashMap, sync::Arc};

use super::Deployment;

// None marks a duplicate ID. Scan the hosts in their original order for that ID.
type HostsById = HashMap<String, Option<String>>;

fn record_host(ids: &mut HostsById, id: &str, host: &str) {
    ids.entry(id.to_owned())
        .and_modify(|entry| *entry = None)
        .or_insert_with(|| Some(host.to_owned()));
}

/// Readers can finish with the version they selected while a publication replaces it.
#[derive(Clone)]
pub struct LiveDeployments {
    hosts: HashMap<String, Arc<Deployment>>,
    ids: Option<Arc<HostsById>>,
}

impl Default for LiveDeployments {
    fn default() -> Self {
        Self { hosts: HashMap::new(), ids: Some(Arc::default()) }
    }
}

impl LiveDeployments {
    fn rebuild_ids(&mut self) {
        let mut ids = HashMap::with_capacity(self.hosts.len());
        for (host, app) in &self.hosts {
            record_host(&mut ids, &app.id, host);
        }
        self.ids = Some(Arc::new(ids));
    }


    fn entry_by_id(
        &self, id: &str, accepts: impl Fn(&Deployment) -> bool,
    ) -> Option<(&String, &Arc<Deployment>)> {
        if self.hosts.len() > 4 {
            if let Some(ids) = &self.ids {
                if let Some(host) = ids.get(id)? {
                    return self.hosts.get_key_value(host).filter(|(_, app)| accepts(app));
                }
            }
        }
        self.hosts.iter().find(|(_, app)| app.id == id && accepts(app))
    }

    pub(crate) fn by_id_where(&self, id: &str, accepts: impl Fn(&Deployment) -> bool) -> Option<&Deployment> {
        self.entry_by_id(id, accepts).map(|(_, app)| app.as_ref())
    }

    pub(crate) fn by_id(&self, id: &str) -> Option<&Deployment> {
        self.by_id_where(id, |_| true)
    }

    pub(crate) fn shared_by_id(&self, id: &str) -> Option<Arc<Deployment>> {
        self.entry_by_id(id, |_| true).map(|(_, app)| Arc::clone(app))
    }

    pub(crate) fn set_modules(&mut self, id: &str, modules: std::collections::BTreeMap<String, serde_json::Value>) {
        if let Some(app) = self.hosts.values_mut().find(|app| app.id == id) {
            Arc::make_mut(app).modules = modules;
        }
    }

    #[cfg(test)]
    pub(crate) fn by_id_mut(&mut self, id: &str) -> Option<&mut Deployment> {
        // A caller with a mutable deployment can change its ID.
        self.ids.take();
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
        if let Some(ids) = &mut self.ids {
            let ids = Arc::make_mut(ids);
            if let Some(previous) = self.hosts.get(&host) {
                if let Some(None) = ids.remove(&previous.id) {
                    self.hosts.insert(host, Arc::new(app));
                    self.rebuild_ids();
                    return;
                }
            }
            record_host(ids, &app.id, &host);
        }
        self.hosts.insert(host, Arc::new(app));
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&String, &Deployment) -> bool) {
        let mut rebuild = false;
        self.hosts.retain(|host, app| {
            let retained = keep(host, app);
            if !retained {
                if let Some(ids) = &mut self.ids {
                    rebuild |= matches!(Arc::make_mut(ids).remove(&app.id), Some(None));
                }
            }
            retained
        });
        if rebuild {
            self.rebuild_ids();
        }
    }

    pub(crate) fn remove(&mut self, host: &str) -> Option<Arc<Deployment>> {
        let removed = self.hosts.remove(host)?;
        if let Some(ids) = &mut self.ids {
            if let Some(None) = Arc::make_mut(ids).remove(&removed.id) {
                self.rebuild_ids();
            }
        }
        Some(removed)
    }
}

#[cfg(any(test, feature = "testing"))]
impl LiveDeployments {
    pub fn get_mut(&mut self, host: &str) -> Option<&mut Deployment> {
        self.ids.take();
        self.hosts.get_mut(host).map(Arc::make_mut)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Deployment> {
        self.ids.take();
        self.hosts.values_mut().map(Arc::make_mut)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&String, &mut Deployment)> {
        self.ids.take();
        self.hosts.iter_mut().map(|(host, app)| (host, Arc::make_mut(app)))
    }

    pub fn clear(&mut self) {
        self.ids = Some(Arc::default());
        self.hosts.clear();
    }
}

#[cfg(any(test, feature = "testing"))]
impl<const N: usize> From<[(String, Deployment); N]> for LiveDeployments {
    fn from(entries: [(String, Deployment); N]) -> Self {
        let mut live = Self::default();
        for (host, app) in entries {
            live.insert(host, app);
        }
        live
    }
}

impl std::ops::Index<&str> for LiveDeployments {
    type Output = Deployment;

    fn index(&self, host: &str) -> &Deployment {
        &self.hosts[host]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::tests::{deployment, fixture, APP_HOST};

    fn populate(live: &mut LiveDeployments) {
        for i in 0..5 {
            let host = format!("extra-{i}");
            live.insert(host.clone(), deployment(&host));
        }
    }

    fn scan(live: &LiveDeployments, id: &str) -> Option<Arc<Deployment>> {
        live.hosts.values().find(|app| app.id == id).cloned()
    }

    #[test]
    fn publishing_moving_and_removing_a_host_preserves_readers() {
        let mut live = LiveDeployments::default();
        populate(&mut live);
        let mut app = deployment("a");
        let id = app.id.clone();
        live.insert("a".into(), app.clone());
        let reader = live.shared_by_id(&id).unwrap();
        app.artifact_version = "v2".into();
        live.insert("a".into(), app.clone());
        assert_eq!(reader.artifact_version, "v1");
        assert_eq!(live.by_id(&id).unwrap().artifact_version, "v2");

        let other = deployment("a");
        let other_id = other.id.clone();
        live.insert("a".into(), other);
        assert!(live.by_id(&id).is_none());
        app.hostname = "b".into();
        live.insert("b".into(), app);
        live.retain(|_, app| app.id != other_id);
        assert!(live.by_id(&other_id).is_none());
        let moved = live.shared_by_id(&id).unwrap();
        assert_eq!(moved.hostname, "b");
        assert!(Arc::ptr_eq(&moved, &live.remove("b").unwrap()));
        assert!(live.by_id(&id).is_none());
        assert_eq!(reader.hostname, "a");
    }

    #[test]
    fn mutable_access_can_change_ids_without_changing_other_snapshots() {
        let mut live = LiveDeployments::from([("a".into(), deployment("a"))]);
        populate(&mut live);
        let id = live["a"].id.clone();
        let reader = live.shared_by_id(&id).unwrap();
        let snapshot = live.clone();
        live.by_id_mut(&id).unwrap().id = "one".into();
        assert!(live.by_id(&id).is_none());
        assert!(Arc::ptr_eq(&reader, &snapshot.shared_by_id(&id).unwrap()));
        assert_eq!(live.by_id("one").unwrap().hostname, "a");
        live.get_mut("a").unwrap().id = "two".into();
        assert!(live.by_id("one").is_none());
        assert!(live.by_id("two").is_some());
        live.values_mut().find(|app| app.id == "two").unwrap().id = "three".into();
        assert!(live.by_id("two").is_none());
        assert!(live.by_id("three").is_some());
        live.iter_mut().find(|(_, app)| app.id == "three").unwrap().1.id = "four".into();
        assert!(live.by_id("three").is_none());
        assert!(live.by_id("four").is_some());
        live.clear();
        live.insert("a".into(), deployment("a"));
        assert!(live.by_id("four").is_none());
    }

    #[tokio::test]
    async fn duplicate_ids_preserve_selection_and_release_checks() {
        use crate::deployments::deployment_at_release;

        let fixture = fixture(crate::auth::Verification::Local, false);
        let state = &fixture.state;
        let old = fixture.app(APP_HOST).await;
        let mut new = old.clone();
        new.hostname = "new".into();
        new.artifact_version = "v2".into();
        {
            let mut live = state.deployments.write().await;
            populate(&mut live);
            assert!(live.by_id(&old.id).is_some());
            live.insert("new".into(), new.clone());
            assert!(Arc::ptr_eq(&live.shared_by_id(&old.id).unwrap(), &scan(&live, &old.id).unwrap()));
        }
        assert_eq!(deployment_at_release(state, &old).await.unwrap().hostname, APP_HOST);
        assert_eq!(deployment_at_release(state, &new).await.unwrap().hostname, "new");
        let mut wrong = new.clone();
        wrong.project_id = "another".into();
        assert!(deployment_at_release(state, &wrong).await.is_none());
        state.deployments.write().await.remove(APP_HOST);
        assert!(deployment_at_release(state, &old).await.is_none());
        assert!(deployment_at_release(state, &new).await.is_some());
    }

    #[test]
    #[ignore = "manual benchmark, run with --release and --nocapture"]
    fn bench_live_deployment_lookup() {
        use std::{hint::black_box, time::Instant};

        for size in [1_usize, 1_000, 10_000] {
            let mut live = LiveDeployments::default();
            let mut ids = Vec::new();
            for i in 0..size {
                let host = format!("app-{i}.localhost");
                let app = deployment(&host);
                ids.push(app.id.clone());
                live.insert(host, app);
            }
            let apps: Vec<_> = live.iter().map(|(h, app)| (h.clone(), app.clone())).collect();
            let start = Instant::now();
            let mut plain = HashMap::new();
            for (host, app) in apps {
                plain.insert(host, Arc::new(app));
            }
            black_box(&plain);
            let plain_insert = start.elapsed().as_nanos() / size as u128;
            let apps: Vec<_> = live.iter().map(|(h, app)| (h.clone(), app.clone())).collect();
            let start = Instant::now();
            let mut indexed = LiveDeployments::default();
            for (host, app) in apps {
                indexed.insert(host, app);
            }
            black_box(&indexed);
            let indexed_insert = start.elapsed().as_nanos() / size as u128;
            eprintln!("apps={size} insert_ns_per_app plain={plain_insert} indexed={indexed_insert}");
            let start = Instant::now();
            black_box(live.shared_by_id(&ids[0]));
            let cold = start.elapsed();
            let missing = deployment("missing").id;
            let queries: Vec<&str> = (0_usize..1000).map(|i| {
                if i % 10 == 0 { missing.as_str() } else { ids[i * 7919 % size].as_str() }
            }).collect();
            for id in &queries {
                let before = scan(&live, id);
                let after = live.shared_by_id(id);
                match (before, after) {
                    (Some(a), Some(b)) => assert!(Arc::ptr_eq(&a, &b)),
                    (None, None) => {}
                    _ => panic!("lookup mismatch for {id}"),
                }
            }
            let median_ns = |lookup: fn(&LiveDeployments, &str) -> Option<Arc<Deployment>>| {
                let mut samples = [0; 7];
                for sample in &mut samples {
                    let start = Instant::now();
                    for id in &queries {
                        black_box(lookup(&live, black_box(*id)));
                    }
                    *sample = start.elapsed().as_nanos() / queries.len() as u128;
                }
                samples.sort_unstable();
                samples[3]
            };
            eprintln!("apps={size} first_indexed={cold:?} median_ns_per_lookup scan={} indexed={} misses=10%",
                median_ns(scan), median_ns(LiveDeployments::shared_by_id));
        }
    }
}
