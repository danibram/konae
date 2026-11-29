use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use crate::{ActionProgram, Deployment};

pub(crate) struct CachedProgram {
    pub(crate) program: ActionProgram,
    pub(crate) raw: serde_json::Value,
}

const MAX_ENTRIES: usize = 64;
const MAX_SOURCE_BYTES: usize = 1024 * 1024;
const MAX_PROGRAM_BYTES: usize = 64 * 1024;

struct Entry {
    data_root: PathBuf,
    deployment: String,
    revision: String,
    source: String,
    program: Arc<CachedProgram>,
}

#[derive(Default)]
struct Cache {
    entries: VecDeque<Entry>,
    source_bytes: usize,
}

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

pub(crate) fn get(
    data_root: &std::path::Path,
    deployment: &Deployment,
) -> Result<Arc<CachedProgram>, serde_json::Error> {
    {
        let mut cache = cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(index) = cache.entries.iter().position(|entry| {
            entry.data_root == data_root
                && entry.deployment == deployment.id
                && entry.revision == deployment.artifact_version
                && entry.source == deployment.actions
        }) {
            let entry = cache.entries.remove(index).expect("located cache entry");
            let program = entry.program.clone();
            cache.entries.push_back(entry);
            return Ok(program);
        }
    }

    let program: ActionProgram = serde_json::from_str(&deployment.actions)?;
    let raw = if program.actions.values().any(|action| action.issue.is_some()) {
        serde_json::from_str(&deployment.actions)?
    } else {
        serde_json::Value::Null
    };
    let program = Arc::new(CachedProgram { program, raw });
    if deployment.actions.len() <= MAX_PROGRAM_BYTES {
        let mut cache = cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while cache.entries.len() >= MAX_ENTRIES
            || cache.source_bytes + deployment.actions.len() > MAX_SOURCE_BYTES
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

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Instant};

    use serde_json::json;

    use super::get;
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
        assert!(std::sync::Arc::ptr_eq(
            &cached,
            &get(root_a, &first).unwrap()
        ));

        let next_revision = deployment("app", "r2", first.actions.clone());
        let next_program = get(root_a, &next_revision).unwrap();
        assert!(!std::sync::Arc::ptr_eq(&cached, &next_program));
        assert!(std::sync::Arc::ptr_eq(
            &cached,
            &get(root_a, &first).unwrap()
        ));

        let another_app = deployment("another-app", "r1", first.actions.clone());
        assert!(!std::sync::Arc::ptr_eq(
            &cached,
            &get(root_a, &another_app).unwrap()
        ));

        let changed_declaration = deployment(
            "app",
            "r1",
            r#"{"version":1,"actions":{"x":{"kind":"query","access":"anonymous","bindings":[]}}}"#
                .into(),
        );
        assert!(!std::sync::Arc::ptr_eq(
            &cached,
            &get(root_a, &changed_declaration).unwrap()
        ));
        assert!(!std::sync::Arc::ptr_eq(
            &cached,
            &get(root_b, &first).unwrap()
        ));

        let invalid = deployment("app", "r1", "{".into());
        assert!(get(root_a, &invalid).is_err());
        let duplicate = deployment("app", "r1", r#"{"version":1,"actions":{},"actions":{}}"#.into());
        assert!(get(root_a, &duplicate).is_err());
    }

    #[test]
    fn starter_parse_and_cache_hit_measurement() {
        let source = include_str!("../../../../examples/showcase/starter/actions.json");
        let deployment = deployment("starter-benchmark", "starter-fixture", source.into());
        let root = Path::new("/cache-benchmark/installation");
        let parse_iterations = 400;
        let hit_iterations = 40_000;

        let parsed = get(root, &deployment).unwrap();
        assert_eq!(
            crate::calls::then_of(&parsed.program, "status.escalated").as_deref(),
            Some("status.escalate")
        );

        let start = Instant::now();
        for _ in 0..parse_iterations {
            let _: crate::ActionProgram = serde_json::from_str(source).unwrap();
        }
        let parse_elapsed = start.elapsed();

        let start = Instant::now();
        for _ in 0..hit_iterations {
            std::hint::black_box(get(root, &deployment).unwrap());
        }
        let hit_elapsed = start.elapsed();
        eprintln!(
            "starter actions ({} bytes): parse={} ns/op, cached lookup={} ns/op, ratio={:.2}x",
            source.len(),
            parse_elapsed.as_nanos() / parse_iterations,
            hit_elapsed.as_nanos() / hit_iterations,
            parse_elapsed.as_nanos() as f64
                / parse_iterations as f64
                / (hit_elapsed.as_nanos() as f64 / hit_iterations as f64),
        );
    }
}
