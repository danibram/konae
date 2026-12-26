use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use crate::{ActionProgram, Deployment};

pub(crate) struct CachedProgram {
    pub(crate) program: ActionProgram,
    pub(crate) raw: serde_json::Value,
    direct_continuations: BTreeMap<String, String>,
}

impl CachedProgram {
    pub(super) fn continuation_owner(&self, action: &str) -> Option<&str> {
        self.direct_continuations.get(action).map(String::as_str)
    }
}

const MAX_ENTRIES: usize = 64;
const INVOCATION_BYTES: usize = 1024 * 1024;
const MAX_INVOCATION_SOURCE: usize = INVOCATION_BYTES / 4;

struct Entry<T> {
    data_root: PathBuf,
    deployment: String,
    revision: String,
    source: String,
    program: Arc<T>,
}

struct Cache<T> {
    entries: VecDeque<Entry<T>>,
    source_bytes: usize,
    max_source_bytes: usize,
    max_program_bytes: usize,
}

impl<T> Cache<T> {
    fn new(max_source_bytes: usize, max_program_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            source_bytes: 0,
            max_source_bytes,
            max_program_bytes,
        }
    }

    fn hit(&mut self, data_root: &std::path::Path, deployment: &Deployment) -> Option<Arc<T>> {
        let index = self.entries.iter().position(|entry| {
            entry.data_root == data_root
                && entry.deployment == deployment.id
                && entry.revision == deployment.artifact_version && entry.source == deployment.actions })?;
        let entry = self.entries.remove(index).expect("located cache entry");
        let program = entry.program.clone();
        self.entries.push_back(entry);
        Some(program)
    }

    fn get_or_load<E>(
        cache: &Mutex<Self>,
        data_root: &std::path::Path,
        deployment: &Deployment,
        load: impl FnOnce(&str) -> Result<T, E>,
    ) -> Result<Arc<T>, E> {
        let lock = || {
            cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) };
        if let Some(program) = lock().hit(data_root, deployment) { return Ok(program); }

        let program = Arc::new(load(&deployment.actions)?);
        let mut cache = lock();
        if deployment.actions.len() <= cache.max_program_bytes {
            if let Some(program) = cache.hit(data_root, deployment) { return Ok(program); }
            while cache.entries.len() >= MAX_ENTRIES
                || cache.source_bytes + deployment.actions.len() > cache.max_source_bytes
            {
                let Some(oldest) = cache.entries.pop_front() else {
                    break;
                };
                cache.source_bytes -= oldest.source.len();
            }
            cache.source_bytes += deployment.actions.len();
            cache.entries.push_back(Entry {
                data_root: data_root.to_path_buf(),
                deployment: deployment.id.clone(),
                revision: deployment.artifact_version.clone(),
                source: deployment.actions.clone(),
                program: program.clone(),
            });
        }
        Ok(program)
    }
}

pub(crate) fn get(
    data_root: &std::path::Path,
    deployment: &Deployment,
) -> Result<Arc<CachedProgram>, serde_json::Error> {
    static CACHE: OnceLock<Mutex<Cache<CachedProgram>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Cache::new(INVOCATION_BYTES, MAX_INVOCATION_SOURCE)));
    Cache::get_or_load(cache, data_root, deployment, parse)
}

pub(crate) fn checked(
    data_root: &std::path::Path,
    deployment: &Deployment,
) -> anyhow::Result<Arc<ActionProgram>> {
    static CACHE: OnceLock<Mutex<Cache<ActionProgram>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Cache::new(8 * 1024 * 1024, 4 * 1024 * 1024)));
    Cache::get_or_load(cache, data_root, deployment, super::shape::read)
}

fn parse(source: &str) -> Result<CachedProgram, serde_json::Error> {
    let program: ActionProgram = serde_json::from_str(source)?;
    let raw = if program
        .actions
.values().any(|action| action.issue.is_some()) { serde_json::from_str(source)? } else { serde_json::Value::Null };
    let mut continuations = crate::calls::continuations(&program).collect::<Vec<_>>();
    continuations.sort_unstable_by_key(|(name, _)| *name);
    let mut direct_continuations = BTreeMap::new();
    for (name, action) in continuations {
        direct_continuations.entry(action).or_insert_with(|| name.to_owned());
    }
    Ok(CachedProgram {
        program,
        raw,
        direct_continuations,
    })
}
#[cfg(test)]
mod tests {
    use std::{path::Path, time::Instant};

    use serde_json::json;

    use super::{checked, get};
    use crate::{Deployment, SignupPolicy, default_sign_in_methods, modules};

    fn deployment(id: &str, revision: &str, actions: String) -> Deployment {
        Deployment {
            id: id.into(),
            project_id: id.into(),
            project_name: id.into(),
            slug: id.into(),
            url: format!("http://{id}.localhost"),
            created_at: 0,
            released_at: 0,
            source_digest: None,
            manifest: json!({"visibility":"public"}),
            hostname: format!("{id}.localhost"),
            actions,
            artifact_version: revision.into(),
            signup_policy: SignupPolicy::default(),
            sign_in_methods: default_sign_in_methods(),
            modules: modules::auth_enabled_defaults(),
            contact_email: None,
            released_schema: String::new(),
            server: None,
        }
    }

    #[test]
    fn reuses_only_the_exact_installation_app_revision_and_declaration() {
        let root_a = Path::new("/cache-test/installation-a");
        let root_b = Path::new("/cache-test/installation-b");
        let first = deployment("app", "r1", r#"{"version":1,"actions":{}}"#.into());
        let cached = get(root_a, &first).unwrap();
        assert!(std::sync::Arc::ptr_eq(&cached, &get(root_a, &first).unwrap()));

        let next_revision = deployment("app", "r2", first.actions.clone());
        let next_program = get(root_a, &next_revision).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&cached, &next_program));
        assert!(std::sync::Arc::ptr_eq(&cached, &get(root_a, &first).unwrap()));

        let another_app = deployment("another-app", "r1", first.actions.clone());
        assert!(!std::sync::Arc::ptr_eq(&cached, &get(root_a, &another_app).unwrap()));

        let changed_declaration = deployment(
            "app",
            "r1",
            r#"{"version":1,"actions":{"x":{"kind":"query","access":"anonymous","bindings":[]}}}"#
                .into(),
        );
        assert!(!std::sync::Arc::ptr_eq(&cached, &get(root_a, &changed_declaration).unwrap()));
        assert!(!std::sync::Arc::ptr_eq(&cached, &get(root_b, &first).unwrap()));

        let invalid = deployment("app", "r1", "{".into());
        assert!(get(root_a, &invalid).is_err());
        let duplicate = deployment(
            "app",
            "r1",
            r#"{"version":1,"actions":{},"actions":{}}"#.into(),
        );
        assert!(get(root_a, &duplicate).is_err());
    }

    #[test]
    fn checked_programs_reuse_validation_for_actions_files_over_64_kib() {
        let root = Path::new("/cache-test/checked");
        let mut actions = serde_json::Map::new();
        let ids = (0..1000).map(|id| id.to_string()).collect::<Vec<_>>().join(",");
        for index in 0..20 {
            actions.insert(
                format!("report.row{index}"),
                json!({
                    "kind": "query",
                    "access": "anonymous",
                    "bindings": [],
                    "statement": format!("SELECT id FROM items WHERE id IN ({ids}) LIMIT 1"),
                }),
            );
        }
        let source = json!({"version": 1, "actions": actions}).to_string();
        assert!(source.len() > 64 * 1024);
        let mut deployment = deployment("reports", "r1", source);
        let invoked = get(root, &deployment).unwrap();
        assert!(std::sync::Arc::ptr_eq(&invoked, &get(root, &deployment).unwrap()));
        let first = checked(root, &deployment).unwrap();
        assert!(std::sync::Arc::ptr_eq(&first, &checked(root, &deployment).unwrap()));

        deployment.actions = deployment.actions.replacen(" LIMIT 1", "", 1);
        assert!(get(root, &deployment).is_ok());
        let error = checked(root, &deployment).err().unwrap();
        assert_eq!(error.downcast_ref::<crate::refusal::Refusal>().unwrap().code, "query.limit-missing");
    }

    #[test]
    fn large_invocation_entries_stay_within_the_source_budget() {
        use super::{Cache, INVOCATION_BYTES, MAX_INVOCATION_SOURCE, parse};
        let cache = std::sync::Mutex::new(Cache::new(INVOCATION_BYTES, MAX_INVOCATION_SOURCE));
        let root = Path::new("/cache-test/large");
        let mut app = deployment("report", "v1", STARTER_ACTIONS.into());
        app.actions.push_str(&" ".repeat(MAX_INVOCATION_SOURCE - app.actions.len()));
        for i in 0..5 {
            app.artifact_version = format!("rev{i}");
            Cache::get_or_load(&cache, root, &app, parse).unwrap();
        }
        app.actions.push(' ');
        Cache::get_or_load(&cache, root, &app, parse).unwrap();
        let cache = cache.lock().unwrap();
        assert_eq!(cache.source_bytes, INVOCATION_BYTES);
        assert_eq!(cache.entries.len(), 4);
        assert_eq!(cache.entries.front().unwrap().revision, "rev1");
        assert_eq!(cache.entries.back().unwrap().source.len(), MAX_INVOCATION_SOURCE);
    }

    #[test]
    #[ignore = "manual benchmark, run with --release and --nocapture"]
    fn bench_invocation_source_limit() {
        use super::{Cache, INVOCATION_BYTES, MAX_INVOCATION_SOURCE, parse};
        let root = Path::new("/cache-benchmark/large");
        for size in [65536, 65537, MAX_INVOCATION_SOURCE, MAX_INVOCATION_SOURCE + 1] {
            let mut app = deployment("starter", "v1", STARTER_ACTIONS.into());
            app.actions.push_str(&" ".repeat(size - app.actions.len()));
            for cap in [65536, MAX_INVOCATION_SOURCE] {
                let cache = std::sync::Mutex::new(Cache::new(INVOCATION_BYTES, cap));
                let mut times = Vec::new();
                for i in 0..511 {
                    let start = Instant::now();
                    std::hint::black_box(Cache::get_or_load(&cache, root, &app, parse).unwrap());
                    if i >= 10 {
                        times.push(start.elapsed().as_nanos());
                    }
                }
                times.sort_unstable();
                eprintln!("bytes={size} cap={cap} median={} ns", times[250]);
            }
        }
    }

    const STARTER_ACTIONS: &str =
        include_str!("../../../../examples/showcase/starter/actions.json");

    #[test]
    fn resolves_the_starter_continuation_owner() {
        let deployment = deployment("starter", "starter-fixture", STARTER_ACTIONS.into());
        let root = Path::new("/cache-test/installation");
        let parsed = get(root, &deployment).unwrap();
        assert_eq!(parsed.continuation_owner("status.escalated"), Some("status.escalate"));
    }

    #[test]
    #[ignore = "manual benchmark, run with --release and --nocapture"]
    fn bench_starter_parse_and_cache_hit() {
        let deployment = deployment("starter-benchmark", "starter-fixture", STARTER_ACTIONS.into());
        let root = Path::new("/cache-benchmark/installation");
        let parse_iterations = 400;
        let hit_iterations = 40_000;
        get(root, &deployment).unwrap();

        let start = Instant::now();
        for _ in 0..parse_iterations {
            let source = std::hint::black_box(STARTER_ACTIONS);
            std::hint::black_box(serde_json::from_str::<crate::ActionProgram>(source).unwrap());
        }
        let parse_elapsed = start.elapsed();

        let start = Instant::now();
        for _ in 0..hit_iterations {
            std::hint::black_box(get(root, &deployment).unwrap());
        }
        let hit_elapsed = start.elapsed();
        eprintln!(
            "starter actions ({} bytes): parse={} ns/op, cached lookup={} ns/op",
            STARTER_ACTIONS.len(),
            parse_elapsed.as_nanos() / parse_iterations,
            hit_elapsed.as_nanos() / hit_iterations,
        );
    }
}
