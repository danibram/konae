use konae_functions_executor::{ Budget, MemoryPolicy, Worker, protocol::{Input, WorkerLimits}, };
use serde_json::{Value, json};
use std::{fs, path::Path, time::Duration};

mod cases;
#[path = "../../functions-runner/tests/fixtures/worker.rs"]
mod fixtures;

struct Bundle(tempfile::TempDir);

impl Bundle {
    fn new(source: &str) -> Self {
        Self::with_sources(&[("orders", source)])
    }

    fn with_sources(sources: &[(&str, &str)]) -> Self {
        let directory = tempfile::tempdir().unwrap();
        for (name, source) in sources {
            fs::write(directory.path().join(format!("{name}.mjs")), source).unwrap();
        }
        Self(directory)
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn sources(&self) -> impl Iterator<Item = std::path::PathBuf> {
        fs::read_dir(self.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "mjs"))
    }
}

const RUNNER: &str = env!("CARGO_BIN_EXE_konae-functions-runner-wasm");

fn worker(bundle: &Bundle, timeout: Duration) -> Worker {
    worker_with_limits(bundle, timeout, WorkerLimits::default())
}

fn worker_with_limits(bundle: &Bundle, timeout: Duration, limits: WorkerLimits) -> Worker {
    try_worker_with_limits(bundle, timeout, limits).unwrap_or_else(|error| panic!("{error:#}"))
}

fn compile(source: &Path, native: &Path) {
    let portable = source.with_extension("wasm");
    let reply = prepare(source, &portable);
    assert_eq!(reply["status"], "ok", "{reply}");
    let output = std::process::Command::new(RUNNER)
        .arg("--compile-component")
        .arg(native)
        .stdin(fs::File::open(portable).unwrap())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

fn shared_component(source: &Path, native: &Path) {
    use std::collections::HashMap;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::{LazyLock, Mutex};

    static COMPONENTS: LazyLock<Mutex<HashMap<Vec<u8>, Vec<u8>>>> = LazyLock::new(Default::default);
    let key = fs::read(source).unwrap();
    let mut cache = COMPONENTS.lock().unwrap();
    if let Some(bytes) = cache.get(&key) {
        fs::OpenOptions::new().create_new(true).write(true).mode(0o600)
            .open(native).unwrap().write_all(bytes).unwrap();
    } else {
        compile(source, native);
        cache.insert(key, fs::read(native).unwrap());
    }
}

fn try_worker_with_limits(
    bundle: &Bundle,
    timeout: Duration,
    limits: WorkerLimits,
) -> anyhow::Result<Worker> {
    {
        use std::os::unix::fs::PermissionsExt;
        let sources: Vec<_> = bundle.sources().collect();
        let components = sources.iter().map(|source| {
            let native = source.with_extension("cwasm");
            if !native.exists() {
                if sources.len() > 1 {
                    shared_component(source, &native);
                } else {
                    compile(source, &native);
                }
            }
            assert_eq!(fs::metadata(&native).unwrap().permissions().mode() & 0o777, 0o600);
            (function_name(source), fs::File::open(native).unwrap())
        }).collect();
        let runner = starling_launcher(bundle);
        Worker::spawn_prepared_with_policy(
            &runner,
            components,
            &Budget::new(timeout),
            limits,
            MemoryPolicy::DevelopmentPolling,
        )
    }
}

fn function_name(path: &Path) -> String {
    path.file_stem().unwrap().to_string_lossy().into_owned()
}

fn spawn_source_worker(
    bundle: &Bundle,
    timeout: Duration,
    limits: WorkerLimits,
) -> anyhow::Result<Worker> {
    let bundles = bundle.sources().map(|path| (function_name(&path), fs::read_to_string(path).unwrap())).collect();
    Worker::spawn_with_policy(
        Path::new(RUNNER),
        &bundles,
        &Budget::new(timeout),
        limits,
        MemoryPolicy::DevelopmentPolling,
    )
}

#[test]
fn runtime_requires_prepared_components() {
    let bundle = Bundle::new("export function handle() { return new Response('ok'); }");
    let outcome = spawn_source_worker(&bundle, Duration::from_secs(2), WorkerLimits::default());
    let error = outcome.err().expect("StarlingMonkey accepted an unprepared bundle");
    assert_ne!(konae_functions_executor::error_code(&error), "deadline_exceeded");
}

fn prepare(source: &Path, portable: &Path) -> Value {
    let helper = std::env::var_os("KONAE_FUNCTIONS_PREPARER").expect("Set KONAE_FUNCTIONS_PREPARER to the built Rust helper");
    let output = std::process::Command::new(helper)
.args(["prepare", "--input"]).arg(source).arg("--output").arg(portable).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn starling_launcher(bundle: &Bundle) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let Some(seed) = std::env::var_os("KONAE_STARLING_TEST_SEED") else { return RUNNER.into(); };
    let seed: u64 = seed.to_str().unwrap().parse().unwrap();
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    let launcher = bundle.path().join("worker");
    fs::write(
        &launcher,
        format!(
            "#!/bin/sh\nexport KONAE_STARLING_TEST_SEED={seed}\nexec {} \"$@\"\n",
            quote(RUNNER))).unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
    launcher
}

fn input(path: &str, actor: &str) -> Input {
    Input {
        url: format!("http://example.test{path}"),
        method: "GET".into(),
        headers: Vec::new(),
        body: Vec::new(),
        body_len: 0,
        operations: Vec::new(),
        actor: actor.into(),
    }
}

fn invoke(
    worker: &mut Worker,
    request: Input,
    timeout: Duration,
) -> anyhow::Result<konae_functions_executor::Output> {
    invoke_function(worker, "orders", request, timeout)
}

fn invoke_function(
    worker: &mut Worker,
    function: &str,
    request: Input,
    timeout: Duration,
) -> anyhow::Result<konae_functions_executor::Output> {
    worker.invoke_with(function, request, &Budget::new(timeout), &mut |_, _| {
        Err("forbidden".into())
    })
}

#[test]
fn module_clients_save_scan_and_render_binary_resources() {
    let timeout = Duration::from_secs(10);
    let mut worker = worker(&Bundle::new(fixtures::MODULE_SAVE), timeout);
    fixtures::verify_module_save(&mut worker, input("/", "alice"), timeout);
}

#[test]
fn module_clients_use_binary_resources_and_close_readers() {
    let timeout = Duration::from_secs(10);
    let mut worker = worker(&Bundle::new(fixtures::MODULE_CLIENTS), timeout);
    let legacy = invoke(&mut worker, input("/legacy", "alice"), timeout).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&legacy.body).unwrap(), json!({"files": false}));
    fixtures::verify_module_clients(&mut worker, input("/", "alice"), timeout);
}

fn expected_random_pair(seed: u64) -> Value {
    let mut state = (seed ^ (seed >> 32)) as u32;
    if state == 0 {
        state = 0x6d2b79f5;
    }
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let high = state >> 5;
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let low = state >> 6;
        (high as f64 * 67108864.0 + low as f64) / 9007199254740992.0 };
    json!([next(), next()])
}

#[test]
fn handler_throw_reports_text_and_reuses_worker() {
    let bundle = Bundle::new(fixtures::HANDLER_THROW);
    let mut worker = worker(&bundle, Duration::from_secs(2));
    let pid = worker.pid().unwrap();
    let error = invoke(&mut worker, input("/throw", "alice"), Duration::from_secs(2)).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&error), "handler_error");
    assert!(konae_functions_executor::error_detail(&error).unwrap().contains("handler exploded"));
    assert_eq!(worker.pid(), Some(pid));
    assert!(worker.is_synchronized());
    assert_eq!(invoke(&mut worker, input("/warm", "alice"), Duration::from_secs(2)).unwrap().body, "warm");
}

#[test]
fn invoke_selects_the_named_bundle() {
    let bundle = Bundle::with_sources(fixtures::NAMED_BUNDLES);
    let mut worker = worker(&bundle, Duration::from_secs(2));
    let pid = worker.pid().unwrap();
    for (function, expected) in [("orders", "orders"), ("users", "users")] {
        let output = invoke_function(&mut worker, function, input("/", "alice"), Duration::from_secs(2)).unwrap();
        assert_eq!(output.body, expected);
        assert_eq!(worker.pid(), Some(pid));
    }
}

#[test]
fn six_distinct_components_share_one_worker() {
    let names = [ "orders", "customers", "inventory", "shipments", "invoices", "returns", ];
    let sources = names.map(|name| format!("export function handle() {{ return new Response('{name}'); }}"));
    let entries: Vec<_> = names.into_iter().zip(sources.iter().map(String::as_str)).collect();
    let bundle = Bundle::with_sources(&entries);
    let mut worker = worker(&bundle, Duration::from_secs(2));
    let pid = worker.pid().unwrap();
    for name in names.into_iter().chain(["orders", "orders"]) {
        let output = invoke_function(&mut worker, name, input("/", "alice"), Duration::from_secs(2)).unwrap();
        assert_eq!(200, output.status);
        assert_eq!(name, output.body);
        assert_eq!(Some(pid), worker.pid());
    }
}

#[test]
fn four_distinct_components_stay_loaded_in_one_worker() {
    let names = [ "orders", "customers", "inventory", "shipments", ];
    let sources = names.map(|name| format!("export function handle() {{ return new Response('{name}'); }}"));
    let entries: Vec<_> = names.into_iter().zip(sources.iter().map(String::as_str)).collect();
    let bundle = Bundle::with_sources(&entries);
    let mut worker = worker(&bundle, Duration::from_secs(2));
    let pid = worker.pid().unwrap();
    for name in names.into_iter().chain(names) {
        let output = invoke_function(&mut worker, name, input("/", "alice"), Duration::from_secs(2)).unwrap();
        assert_eq!(200, output.status);
        assert_eq!(name, output.body);
        assert_eq!(Some(pid), worker.pid());
    }
    worker.shutdown().unwrap();
    let diagnostics = worker.diagnostics();
    assert_eq!(names.len(), diagnostics.matches("konae-functions-runner-wasm: loaded ").count(), "{diagnostics}");
}

#[test]
fn alternating_functions_stay_loaded_in_one_worker() {
    let bundle = Bundle::with_sources(fixtures::NAMED_BUNDLES);
    let mut worker = worker(&bundle, Duration::from_secs(2));
    for _ in 0..3 {
        for function in ["orders", "users"] {
            let output = invoke_function(&mut worker, function, input("/", "alice"), Duration::from_secs(2)).unwrap();
            assert_eq!(output.body, function);
        }
    }
    worker.shutdown().unwrap();
    let diagnostics = worker.diagnostics();
    for function in ["orders", "users"] {
        let loads = diagnostics.lines().filter(|line| *line == format!("konae-functions-runner-wasm: loaded {function}")).count();
        assert_eq!(1, loads, "{function} loaded {loads} times:\n{diagnostics}");
    }
}

#[test]
fn static_import_is_refused_before_module_evaluation() {
    let bundle = Bundle::new(
        "import './unused.mjs'; globalThis.marker = true; export function handle() { return new Response('ran'); }",
    );
    {
        let portable = bundle.path().join("orders.wasm");
        let reply = prepare(&bundle.path().join("orders.mjs"), &portable);
        assert_eq!(reply["status"], "bundle_contract");
        assert!(!portable.exists());
    }
}

#[test]
fn dynamic_import_is_refused_before_loading_the_dependency() {
    let bundle = Bundle::new(
        "export async function handle() { try { await import('./unused.mjs'); return new Response('loaded'); } catch { return new Response('blocked'); } }",
    );
    let mut local_worker = worker(&bundle, Duration::from_secs(2));
    let output = invoke(
        &mut local_worker,
        input("/", "alice"),
        Duration::from_secs(2),
).unwrap_or_else(|error| panic!("{error}; {}", local_worker.diagnostics()));
    assert_eq!(output.body, "blocked");
}

#[test]
fn fresh_instances_restore_sparse_and_dense_pages_after_a_handler_error() {
    restore_pages(4);
}

// Wasmtime may skip the copy-on-write image for a sparse buffer this large.
#[test]
fn fresh_instances_restore_a_buffer_larger_than_the_resident_limit() {
    restore_pages(12);
}

fn restore_pages(mebibytes: usize) {
    let source = r#"
        const bytes = new Uint8Array(MEBIBYTES * 1024 * 1024);
        const stride = 4096;
        for (let i = 0; i < bytes.length; i += stride * 17) bytes[i] = 37;
        export function handle(request, context) {
          for (let i = 0; i < bytes.length; i += stride) {
            const expected = i % (stride * 17) === 0 ? 37 : 0;
            if (bytes[i] !== expected || bytes[i + stride / 2] !== 0 || bytes[i + stride - 1] !== 0) {
              throw new Error('stale page');
            }
          }
          if (context.actor.userId === 'sparse') {
            for (let i = 0; i < bytes.length; i += stride * 5) bytes[i + stride / 2] = 81;
            throw new Error('after sparse writes');
          }
          if (context.actor.userId === 'dense') {
            bytes.fill(99);
            throw new Error('after fill');
          }
          for (let i = 0; i < bytes.length; i += stride * 3) bytes[i + stride - 1] = 91;
          return new Response(context.actor.userId);
        }
        "#;
    let bundle = Bundle::new(&source.replace("MEBIBYTES", &mebibytes.to_string()));
    let timeout = Duration::from_secs(5);
    let mut worker = worker(&bundle, timeout);
    fs::remove_file(bundle.path().join("orders.cwasm")).unwrap();
    let pid = worker.pid().unwrap();
    for actor in ["alice", "sparse", "bob", "dense", "sparse", "carol"] {
        let reply = invoke(&mut worker, input("/", actor), timeout);
        if matches!(actor, "dense" | "sparse") {
            let expected = if actor == "dense" { "after fill" } else { "after sparse writes" };
            let error = reply.unwrap_err();
            assert_eq!(
                konae_functions_executor::error_code(&error),
                "handler_error"
            );
            assert!(
                konae_functions_executor::error_detail(&error)
                    .unwrap()
                    .contains(expected)
            );
        } else {
            assert_eq!(reply.unwrap().body, actor);
        }
        assert_eq!(worker.pid(), Some(pid));
    }
    #[cfg(all(target_os = "linux", wasmtime_open_file))]
    if mebibytes == 4 {
        let maps = fs::read_to_string(format!("/proc/{pid}/maps")).unwrap();
        let mapped = maps.lines().any(|line| line.contains(".cwasm") && line.contains(" rw-p "));
        assert_eq!(mapped, wasmtime::PoolingAllocationConfig::is_pagemap_scan_available(), "{maps}");
    }
}

#[test]
fn random_seed_resets_each_invocation_and_worker() {
    unsafe { std::env::set_var("KONAE_STARLING_TEST_SEED", "305419896") };
    let bundle = Bundle::new("export function handle() { return Response.json([Math.random(), Math.random()]); }");
    let timeout = Duration::from_secs(5);
    let mut first_worker = worker(&bundle, timeout);
    let first: Value = serde_json::from_str(&invoke(&mut first_worker, input("/", "alice"), timeout).unwrap().body).unwrap();
    let second: Value = serde_json::from_str(&invoke(&mut first_worker, input("/", "alice"), timeout).unwrap().body).unwrap();
    let mut second_worker = worker(&bundle, timeout);
    let first_in_second_worker: Value = serde_json::from_str(
        &invoke(&mut second_worker, input("/", "alice"), timeout).unwrap().body).unwrap();
    unsafe { std::env::remove_var("KONAE_STARLING_TEST_SEED") };

    let seed = 305419896;
    assert_eq!(first, expected_random_pair(seed));
    assert_eq!(second, expected_random_pair(seed + 1));
    assert_eq!(first_in_second_worker, expected_random_pair(seed));
}

#[test]
fn webcrypto_vectors_match_on_each_invocation() {
    let source = fixtures::webcrypto_vectors();
    let timeout = Duration::from_secs(10);
    let mut worker = worker(&Bundle::new(&source), timeout);
    for (path, expected) in [
        ("/vectors", "passed"),
        ("/reuse", "true"),
        ("/vectors", "passed"),
    ] {
        let reply = invoke(&mut worker, input(path, "alice"), timeout).unwrap_or_else(|error| {
            panic!("{path}: {error:#}; detail={:?}", konae_functions_executor::error_detail(&error)) });
        assert_eq!(reply.body, expected, "{path}");
    }
}

#[test]
fn caught_top_level_timer_and_crypto_effects_refuse_preparation() {
    for source in [
        "setTimeout(() => {}, 1); export function handle() {}",
        "try { setTimeout(() => {}, 1); } catch {} export function handle() {}",
        "fetch('https://example.com'); export function handle() {}",
        "try { fetch('https://example.com'); } catch {} export function handle() {}",
        "crypto.getRandomValues(new Uint8Array(1)); export function handle() {}",
        "try { crypto.getRandomValues(new Uint8Array(1)); } catch {} export function handle() {}",
        "try { await crypto.subtle.digest('SHA-256', new Uint8Array(1)); } catch {} export function handle() {}",
    ] { let bundle = Bundle::new(source); let reply = prepare(&bundle.path().join("orders.mjs"), &bundle.path().join("orders.wasm"));
        assert!(reply["diagnostic"].as_str().is_some_and(|diagnostic| !diagnostic.is_empty()), "{reply}");
        assert_eq!(reply["status"], "init_effect", "{reply}");
    }
}

#[test]
fn wasmtime_epoch_reuses_a_synchronized_worker_after_a_loop() {
    let bundle = Bundle::new(
        "export function handle(request) { if (new URL(request.url).pathname === '/spin') { while (true) {} } return Response.json({ alive: true }); }",
    );
    let mut worker = worker(&bundle, Duration::from_secs(2));
    let pid = worker.pid().unwrap();
    let error = invoke(&mut worker, input("/spin", "alice"), Duration::from_millis(100)).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&error), "deadline_exceeded");
    assert_eq!(worker.pid(), Some(pid));
    let output = invoke(&mut worker, input("/ok", "bob"), Duration::from_secs(2)).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&output.body).unwrap(), json!({"alive": true}));
    assert_eq!(worker.pid(), Some(pid));
}

#[test]
fn cooperative_cancellation_reuses_the_runner_worker() {
    let bundle = Bundle::new(
        "export async function handle(request, context) { if (new URL(request.url).pathname === '/cancel') { await context.actions.call('wait', {}); } return Response.json({ alive: true }); }",
    );
    let mut worker = worker(&bundle, Duration::from_secs(2));
    let pid = worker.pid().unwrap();
    let budget = Budget::new(Duration::from_secs(2));
    let mut callback_entered = false;
    let mut callback = |operation: &str, _args: Value| {
        assert_eq!(operation, "action");
        callback_entered = true;
        budget.cancel();
        Err("cancelled".into()) };

    let error = worker.invoke_with("orders", input("/cancel", "alice"), &budget, &mut callback).unwrap_err();
    assert!(callback_entered);
    assert_eq!(konae_functions_executor::error_code(&error), "cancelled");
    assert_eq!(worker.pid(), Some(pid));

    let output = invoke(&mut worker, input("/ok", "bob"), Duration::from_secs(2)).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&output.body).unwrap(), json!({"alive": true}));
    assert_eq!(worker.pid(), Some(pid));
}

#[test]
fn a_shutdown_export_is_an_ordinary_export_that_never_runs() {
    let bundle = Bundle::new(
        "export function handle() { return new Response('ok'); } export function shutdown() { while (true) {} }",
    );
    let mut worker = worker(&bundle, Duration::from_secs(2));
    let output = invoke(&mut worker, input("/", "alice"), Duration::from_secs(2)).unwrap();
    assert_eq!(output.body, "ok");
    let started = std::time::Instant::now();
    worker.shutdown().unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(worker.pid(), None);
}

#[test]
#[ignore = "run under /usr/bin/time to record peak RSS for a selected response size"]
fn response_memory_probe() {
    let size = std::env::var("KONAE_RESPONSE_PROBE_BYTES").unwrap().parse::<usize>().unwrap();
    let bundle = Bundle::new(&format!("export function handle() {{ return new Response('x'.repeat({size})); }}"));
    let mut worker = worker(&bundle, Duration::from_secs(10));
    let pid = worker.pid().unwrap();
    let sampling = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let peak_kib = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sample = sampling.clone();
    let peak = peak_kib.clone();
    let sampler = std::thread::spawn(move || {
        let interval = if cfg!(target_os = "macos") { 1 } else { 10 };
        while sample.load(std::sync::atomic::Ordering::Relaxed) {
            peak.fetch_max(fixtures::resident_kib(pid), std::sync::atomic::Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(interval));
        }
    });
    let result = invoke(&mut worker, input("/", "alice"), Duration::from_secs(10));
    sampling.store(false, std::sync::atomic::Ordering::Relaxed);
    sampler.join().unwrap();
    if size <= 2 * 1024 * 1024 {
        assert_eq!(result.unwrap().body.len(), size);
    } else { assert_eq!(konae_functions_executor::error_code(&result.unwrap_err()), "response_too_large");
    }
    eprintln!("response_probe_bytes={size} peak_worker_rss_kib={}", peak_kib.load(std::sync::atomic::Ordering::Relaxed));
}

#[test]
fn both_runners_follow_the_portable_web_contract() {
    let bundles = Bundle::new(include_str!("../../functions-runner/tests/fixtures/function-contract.js"));
    let timeout = Duration::from_secs(5);
    let mut instance = worker(&bundles, timeout);
    let output = invoke(&mut instance, input("/", "alice"), timeout).unwrap();
    drop(instance);
    assert_eq!(
        serde_json::from_str::<Value>(&output.body).unwrap(),
        json!({ "initializedAt": 0, "fetch": "function", "wasm": "undefined", "requestSignal": true, "appSignal": "fixture" }));
    let mut headers = worker(&bundles, timeout);
    let headers_output = invoke(&mut headers, input("/headers-methods", "alice"), timeout)
        .unwrap_or_else(|error| panic!("{error}; {}", headers.diagnostics()));
    assert_eq!(
        serde_json::from_str::<Value>(&headers_output.body).unwrap(),
        json!({
            "get": true, "patch": true, "post": true, "getBody": true, "header": true,
            "emptyName": true, "spaceName": true, "nonAscii": true, "cr": true, "lf": true,
            "nul": true, "signal": true, "cloneAborted": true, "contentType": true, "copied": true }));
    for (path, code) in [
        ("/fetch", "unsupported_runtime_api"),
        ("/timeout", "unsupported_runtime_api"),
        ("/invalid-response", "invalid_response"),
    ] {
        let mut instance = worker(&bundles, timeout);
        let error = invoke(&mut instance, input(path, "alice"), timeout).expect_err(&format!("{path} succeeded"));
        assert_eq!(konae_functions_executor::error_code(&error), code, "{path}: {error:#}");
    }

    use konae_functions_executor::{RequestBody, RequestBodyChunk};
    use std::sync::{Arc, Mutex};

    struct Chunks(Mutex<Vec<Vec<u8>>>);
    impl RequestBody for Chunks {
        fn read_chunk(&self, maximum: usize) -> Result<RequestBodyChunk, String> {
            let mut pending = self.0.lock().unwrap();
            if pending.is_empty() {
                return Ok(RequestBodyChunk::new(Vec::new(), true));
            }
            let mut next = pending.remove(0);
            if maximum > 0 && next.len() > maximum {
                let rest = next.split_off(maximum);
                pending.insert(0, rest);
            }
            Ok(RequestBodyChunk::new(next, false))
        }

        fn complete(&self) -> bool {
            self.0.lock().unwrap().is_empty()
        }
    }

    let mut bodies = worker(&bundles, timeout);
    let cases = [
        (
            "/body?mode=json",
            vec![br#"{"a":1}"#.to_vec()],
            json!({"json": true, "bodyUsed": true, "after": true, "locked": false}),
        ),
        (
            "/body?mode=twice",
            vec![br#"{"a":1}"#.to_vec()],
            json!({"twice": true}),
        ),
        (
            "/body?mode=cloneUsed",
            vec![br#"{"a":1}"#.to_vec()],
            json!({"cloneUsed": true}),
        ),
        (
            "/body?mode=text",
            vec![b"caf\xc3".to_vec(), b"\xa9".to_vec()],
            json!({"text": true}),
        ),
        (
            "/body?mode=stream",
            vec![b"caf\xc3".to_vec(), b"\xa9".to_vec()],
            json!({"stream": true}),
        ),
        (
            "/body?mode=from",
            vec![b"caf\xc3".to_vec(), b"\xa9".to_vec()],
            json!({"from": true}),
        ),
        ("/body?mode=clone", vec![b"caf\xc3".to_vec(), b"\xa9".to_vec()], json!({"clone": true})), ];
    for (path, parts, expected) in cases {
        let mut request = input(path, "alice");
        request.method = "POST".into();
        let output = bodies
            .invoke_with_body(
                "orders",
                request,
                Arc::new(Chunks(Mutex::new(parts))),
                &Budget::new(timeout),
                &mut |_, _| Err("forbidden".into()),
).unwrap_or_else(|error| panic!("{path}: {error}; {}", bodies.diagnostics()));
        assert_eq!(serde_json::from_str::<Value>(&output.body).unwrap(), expected, "{path}");
    }
}

#[test]
#[ignore = "release-mode latency probe, requires KONAE_FUNCTIONS_PREPARER"]
fn warm_worker_latency() {
    let bundle = Bundle::new(
        r#"
        let calls = 0;
        const scratch = new Uint8Array(64 * 1024);
        export async function handle(request, ctx) {
          if (++calls !== 1 || scratch[123] !== 0) throw new Error('shared state');
          scratch[123] = 123;
          if (request.url.endsWith('/ping')) return new Response(ctx.actor.userId);
          const args = request.method === 'POST' ? await request.json() : {};
          const rows = await ctx.actions.call('list', args);
          return Response.json({ user: ctx.actor.userId, rows });
        }
    "#,
    );
    let names = [
        "orders",
        "customers",
        "inventory",
        "shipments",
        "invoices",
        "returns",
    ];
    let started = std::time::Instant::now();
    let first = worker(&bundle, Duration::from_secs(5));
    eprintln!(
        "Preparation, compilation and spawn: {:?}",
        started.elapsed()
    );
    measure_latency(first, &names[..1], 50, 500);

    // Independent inodes exercise the component cache without varying handler work.
    for name in &names[1..] {
        for ext in ["mjs", "cwasm"] {
            fs::copy(
                bundle.path().join(format!("orders.{ext}")),
                bundle.path().join(format!("{name}.{ext}")),
            )
            .unwrap();
        }
    }
    measure_latency(worker(&bundle, Duration::from_secs(5)), &names, 6, 120);
}

fn measure_latency(mut worker: Worker, names: &[&str], warmup: usize, count: usize) {
    let timeout = Duration::from_secs(5);
    let rows = Value::Array(
        (0..20)
            .map(|id| json!({"id": id, "label": format!("row {id}")}))
            .collect(),
    );
    for (method, path) in [("GET", "/ping"), ("GET", "/list"), ("POST", "/list")] {
        let mut samples = Vec::new();
        for i in 0..warmup + count {
            let actor = if i % 2 == 0 { "alice" } else { "bob" };
            let mut request = input(path, actor);
            request.method = method.into();
            if method == "POST" {
                request.body = br#"{"page":1}"#.to_vec();
                request.body_len = request.body.len();
            }
            let start = std::time::Instant::now();
            let response = worker
                .invoke_with(
                    names[i % names.len()],
                    request,
                    &Budget::new(timeout),
                    &mut |op, args| {
                        assert_eq!(op, "action");
                        assert_eq!(args["name"], "list");
                        if method == "POST" {
                            assert_eq!(args["input"]["page"], 1);
                        }
                        Ok(rows.clone())
                    },
                )
                .unwrap_or_else(|e| panic!("{e:#} {}", worker.diagnostics()));
            let elapsed = start.elapsed().as_micros();
            assert_eq!(response.status, 200);
            if path == "/ping" {
                assert_eq!(response.body, actor);
            } else {
                assert_eq!(
                    serde_json::from_str::<Value>(&response.body).unwrap(),
                    json!({"user": actor, "rows": rows})
                );
            }
            if i >= warmup {
                samples.push(elapsed);
            }
        }
        samples.sort_unstable();
        let percentile = |p: usize| samples[(count * p).div_ceil(100) - 1];
        eprintln!(
            "{} entries {method} {path} (µs) p50={} p95={} p99={}",
            names.len(),
            percentile(50),
            percentile(95),
            percentile(99)
        );
    }
    worker.shutdown().unwrap();
    eprintln!(
        "Component loads: {}",
        worker
            .diagnostics()
            .matches("konae-functions-runner-wasm: loaded ")
            .count()
    );
}
