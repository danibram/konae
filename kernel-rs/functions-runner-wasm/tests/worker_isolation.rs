use konae_functions_executor::{
    Budget, Worker, WorkerPolicy,
    protocol::{self, Capability, ChildMessage, Input, ParentMessage, WorkerLimits},
};
use serde_json::{Value, json};
use std::{fs, path::Path, time::Duration};

#[path = "../../functions-guest/fixtures/worker.rs"]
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
        fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(native).unwrap().write_all(bytes).unwrap();
    } else {
        compile(source, native);
        cache.insert(key, fs::read(native).unwrap());
    }
}

fn try_worker_with_limits(bundle: &Bundle, timeout: Duration, limits: WorkerLimits) -> anyhow::Result<Worker> {
    {
        use std::os::unix::fs::PermissionsExt;
        let sources: Vec<_> = bundle.sources().collect();
        let components = sources
            .iter()
            .map(|source| {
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
            })
            .collect();
        let runner = starling_launcher(bundle);
        Worker::spawn(&runner, components, &Budget::new(timeout), limits, WorkerPolicy::Development)
    }
}

fn function_name(path: &Path) -> String {
    path.file_stem().unwrap().to_string_lossy().into_owned()
}

#[test]
fn a_file_that_is_not_a_prepared_component_fails_the_request() {
    let bundle = Bundle::new("export function handle() { return new Response('ok'); }");
    let sources = bundle.sources().map(|path| (function_name(&path), fs::File::open(path).unwrap())).collect();
    let timeout = Duration::from_secs(5);
    let mut worker = Worker::spawn(
        Path::new(RUNNER),
        sources,
        &Budget::new(timeout),
        WorkerLimits::default(),
        WorkerPolicy::Development,
    )
    .unwrap();
    let error = invoke(&mut worker, input("/", "alice"), timeout).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&error), "worker_execution_failed");
    let detail = konae_functions_executor::error_detail(&error).unwrap();
    assert!(detail.contains("Load the prepared StarlingMonkey component"), "{detail}");
}

fn prepare(source: &Path, portable: &Path) -> Value {
    let helper =
        std::env::var_os("KONAE_FUNCTIONS_PREPARER").expect("Set KONAE_FUNCTIONS_PREPARER to the built Rust helper");
    let output = std::process::Command::new(helper)
        .args(["prepare", "--input"])
        .arg(source)
        .arg("--output")
        .arg(portable)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn starling_launcher(bundle: &Bundle) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let Some(seed) = std::env::var_os("KONAE_STARLING_TEST_SEED") else {
        return RUNNER.into();
    };
    let seed: u64 = seed.to_str().unwrap().parse().unwrap();
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    let launcher = bundle.path().join("worker");
    fs::write(&launcher, format!("#!/bin/sh\nexport KONAE_STARLING_TEST_SEED={seed}\nexec {} \"$@\"\n", quote(RUNNER)))
        .unwrap();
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

fn invoke(worker: &mut Worker, request: Input, timeout: Duration) -> anyhow::Result<konae_functions_executor::Output> {
    invoke_function(worker, "orders", request, timeout)
}

fn invoke_function(
    worker: &mut Worker,
    function: &str,
    request: Input,
    timeout: Duration,
) -> anyhow::Result<konae_functions_executor::Output> {
    worker.invoke_with(function, request, &Budget::new(timeout), &mut |_, _| Err("forbidden".into()))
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
        (high as f64 * 67108864.0 + low as f64) / 9007199254740992.0
    };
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
fn handler_error_detail_is_bounded_and_uses_portable_frames() {
    let bundle = Bundle::new(
        "export async function handle() { return fail(); } async function fail() { throw new TypeError('🦊'.repeat(3000)); }",
    );
    let mut worker = worker(&bundle, Duration::from_secs(5));
    let error = invoke(&mut worker, input("/", "alice"), Duration::from_secs(5)).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&error), "handler_error");
    let detail = konae_functions_executor::error_detail(&error).unwrap();
    assert!(detail.len() <= 4096, "detail was {} bytes", detail.len());
    assert!(detail.starts_with("TypeError:"));
    assert!(detail.contains(".js:"), "{detail}");
    assert!(!detail.contains("/Users/"), "{detail}");
}

#[test]
fn handler_error_frames_keep_file_names_and_drop_folders() {
    let bundle = Bundle::new(
        "export async function handle(request) {
            const error = new Error('broken');
            if (new URL(request.url).pathname === '/own') throw error;
            error.stack = ['a'.repeat(200000), 'save@file:///private/app/orders.mjs:3:5', '    at list (/private/app/rows.js:12:7)', '.js:1'.repeat(40000)].join('\\n');
            throw error;
        }",
    );
    let mut worker = worker(&bundle, Duration::from_secs(5));
    let mut detail = |path| {
        let error = invoke(&mut worker, input(path, "alice"), Duration::from_secs(2)).unwrap_err();
        assert_eq!(konae_functions_executor::error_code(&error), "handler_error");
        konae_functions_executor::error_detail(&error).unwrap().to_owned()
    };
    assert_eq!(detail("/"), "Error: broken\norders.mjs:3:5\n    at list (rows.js:12:7)");
    let own = detail("/own");
    assert!(own.starts_with("Error: broken\nhandle@app.mjs:2:"), "{own}");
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
    let names = ["orders", "customers", "inventory", "shipments", "invoices", "returns"];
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
    let names = ["orders", "customers", "inventory", "shipments"];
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
        let loads = diagnostics
            .lines()
            .filter(|line| *line == format!("konae-functions-runner-wasm: loaded {function}"))
            .count();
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
    let output = invoke(&mut local_worker, input("/", "alice"), Duration::from_secs(2))
        .unwrap_or_else(|error| panic!("{error}; {}", local_worker.diagnostics()));
    assert_eq!(output.body, "blocked");
}

#[test]
fn globals_and_context_capabilities_do_not_cross_requests() {
    let bundle = Bundle::new(
        "globalThis.count = (globalThis.count || 0) + await Promise.resolve(1); export function handle(request, context) { return Response.json({ count: globalThis.count, actor: context.actor.userId, actionCall: typeof context.actions.call, hasData: 'data' in context, hasGenericCall: 'call' in context }); }",
    );
    let mut worker = worker(&bundle, Duration::from_secs(2));
    let pid = worker.pid().unwrap();
    for actor in ["alice", "bob"] {
        let output = invoke(&mut worker, input("/", actor), Duration::from_secs(2))
            .unwrap_or_else(|error| panic!("{error}; {}", worker.diagnostics()));
        let body: Value = serde_json::from_str(&output.body).unwrap();
        assert_eq!(
            body,
            json!({ "count": 1, "actor": actor, "actionCall": "function", "hasData": false, "hasGenericCall": false })
        );
        assert_eq!(worker.pid(), Some(pid));
    }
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
            assert_eq!(konae_functions_executor::error_code(&error), "handler_error");
            assert!(konae_functions_executor::error_detail(&error).unwrap().contains(expected));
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
fn async_actions_preserve_replies_and_discard_failed_request_state() {
    let bundle = Bundle::new(
        r#"
        const bytes = new Uint8Array(128 * 1024);
        export async function handle(request, ctx) {
          if (bytes[65537]) throw new Error("state from another request");
          bytes[65537] = 1;
          const first = await ctx.actions.call("first", { actor: ctx.actor.userId });
          await Promise.resolve();
          const second = await ctx.actions.call("second", { first });
          if (ctx.actor.userId === "bob") throw new Error("after both actions");
          return Response.json(second);
        }
        "#,
    );
    let timeout = Duration::from_secs(5);
    let mut worker = worker(&bundle, timeout);
    let pid = worker.pid().unwrap();
    for actor in ["alice", "bob", "carol", "dave"] {
        let mut calls = 0;
        let reply = worker.invoke_with("orders", input("/", actor), &Budget::new(timeout), &mut |op, args| {
            assert_eq!(op, "action");
            calls += 1;
            let value = json!([actor, "é", 42]);
            if calls == 1 {
                assert_eq!(args, json!({"name":"first", "input":{"actor":actor}}));
                return Ok(value);
            }
            assert_eq!(args, json!({"name":"second", "input":{"first":value}}));
            if actor == "dave" { Err("forbidden".into()) } else { Ok(value) }
        });
        assert_eq!(calls, 2);
        if actor == "dave" {
            let err = reply.unwrap_err();
            assert_eq!(konae_functions_executor::error_code(&err), "forbidden");
            assert_eq!(worker.pid(), None);
            continue;
        }
        if actor == "bob" {
            let err = reply.unwrap_err();
            assert_eq!(konae_functions_executor::error_code(&err), "handler_error");
        } else {
            let body: Value = serde_json::from_str(&reply.unwrap().body).unwrap();
            assert_eq!(body, json!([actor, "é", 42]));
        }
        assert_eq!(worker.pid(), Some(pid));
    }
}

#[test]
fn snapshot_clock_uses_one_build_time_and_live_handler_time() {
    let bundle = Bundle::new(
        r#"
        let counter = 0;
        const buildNow = Date.now();
        const buildDate = +new Date();
        const buildCall = Date();
        export function handle() {
          return Response.json({
            counter: ++counter, buildNow, buildDate, buildCall,
            handlerNow: Date.now(), handlerDate: +new Date(),
            handlerCall: Date(), explicit: +new Date(0),
          });
        }
    "#,
    );
    let mut worker = worker(&bundle, Duration::from_secs(5));
    let first: Value =
        serde_json::from_str(&invoke(&mut worker, input("/", "alice"), Duration::from_secs(5)).unwrap().body).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    let second: Value =
        serde_json::from_str(&invoke(&mut worker, input("/", "alice"), Duration::from_secs(5)).unwrap().body).unwrap();
    assert_eq!(first["counter"], 1);
    assert_eq!(second["counter"], 1);
    for value in [&first, &second] {
        assert_eq!(value["buildNow"], value["buildDate"]);
        assert_eq!(value["explicit"], 0);
        assert!(value["handlerNow"].as_i64().unwrap() >= value["buildNow"].as_i64().unwrap());
        assert!(value["handlerNow"].as_i64().unwrap().abs_diff(value["handlerDate"].as_i64().unwrap()) <= 5);
    }
    assert_eq!(first["buildNow"], second["buildNow"]);
    assert_eq!(first["buildCall"], second["buildCall"]);
    assert!(second["handlerNow"].as_i64().unwrap() > first["handlerNow"].as_i64().unwrap());
}

#[test]
fn random_seed_resets_each_invocation_and_worker() {
    unsafe { std::env::set_var("KONAE_STARLING_TEST_SEED", "305419896") };
    let bundle = Bundle::new("export function handle() { return Response.json([Math.random(), Math.random()]); }");
    let timeout = Duration::from_secs(5);
    let mut first_worker = worker(&bundle, timeout);
    let first: Value =
        serde_json::from_str(&invoke(&mut first_worker, input("/", "alice"), timeout).unwrap().body).unwrap();
    let second: Value =
        serde_json::from_str(&invoke(&mut first_worker, input("/", "alice"), timeout).unwrap().body).unwrap();
    let mut second_worker = worker(&bundle, timeout);
    let first_in_second_worker: Value =
        serde_json::from_str(&invoke(&mut second_worker, input("/", "alice"), timeout).unwrap().body).unwrap();
    unsafe { std::env::remove_var("KONAE_STARLING_TEST_SEED") };

    let seed = 305419896;
    assert_eq!(first, expected_random_pair(seed));
    assert_eq!(second, expected_random_pair(seed + 1));
    assert_eq!(first_in_second_worker, expected_random_pair(seed));
}

#[test]
fn web_api_clones_and_microtasks_match_the_contract() {
    let bundle = Bundle::new(
        r#"
        export async function handle(request) {
          const path = new URL(request.url).pathname;
          if (path === '/buffered') {
            const original = new Response('é', { status: 201, statusText: 'Created' });
            const copy = original.clone();
            copy.headers.set('x-copy', 'yes');
            return Response.json({
              original: await original.text(), copy: await copy.text(),
              originalStatus: original.status, copyStatus: copy.status,
              originalHeader: original.headers.get('x-copy'), copyHeader: copy.headers.get('x-copy'),
            });
          }
          if (path === '/stream') {
            const original = new Response(new ReadableStream({ start(c) {
              c.enqueue(new TextEncoder().encode('A'));
              c.enqueue(new TextEncoder().encode('B'));
              c.close();
            } }));
            const copy = original.clone();
            const [left, right] = await Promise.all([original.text(), copy.text()]);
            return Response.json({ left, right });
          }
          if (path === '/used') {
            const response = new Response('done');
            await response.text();
            try { response.clone(); return new Response('clone accepted'); }
            catch (error) { return new Response(error.name); }
          }
          const order = [];
          queueMicrotask(() => order.push('micro'));
          order.push('sync');
          await Promise.resolve();
          return Response.json({ order, structuredClone: typeof structuredClone });
        }
    "#,
    );
    let mut worker = worker(&bundle, Duration::from_secs(5));
    let timeout = Duration::from_secs(5);
    let buffered: Value =
        serde_json::from_str(&invoke(&mut worker, input("/buffered", "alice"), timeout).unwrap().body).unwrap();
    assert_eq!(buffered["original"], "é");
    assert_eq!(buffered["copy"], "é");
    assert_eq!(buffered["originalStatus"], 201);
    assert_eq!(buffered["copyStatus"], 201);
    assert_eq!(buffered["originalHeader"], Value::Null);
    assert_eq!(buffered["copyHeader"], "yes");

    let streamed: Value =
        serde_json::from_str(&invoke(&mut worker, input("/stream", "alice"), timeout).unwrap().body).unwrap();
    assert_eq!(streamed, json!({"left": "AB", "right": "AB"}));
    assert_eq!(invoke(&mut worker, input("/used", "alice"), timeout).unwrap().body, "TypeError");
    let globals: Value =
        serde_json::from_str(&invoke(&mut worker, input("/globals", "alice"), timeout).unwrap().body).unwrap();
    assert_eq!(globals["order"], json!(["sync", "micro"]));
    assert_eq!(globals["structuredClone"], "function");
}

#[test]
fn structured_clone_copies_cycles_detaches_transfers_and_refuses_functions() {
    let bundles = Bundle::new(
        "export async function handle() { const first = performance.now(); await new Promise(resolve => setTimeout(resolve, 2)); const second = performance.now(); const buffer = new ArrayBuffer(4); const map = new Map(); map.set('self', map); const copy = structuredClone({ map, buffer }, { transfer: [buffer] }); let callableRejected = false; try { structuredClone(() => {}); } catch (error) { callableRejected = error.name === 'DataCloneError'; } return Response.json({ monotonic: second >= first, cycle: copy.map.get('self') === copy.map, detached: buffer.byteLength === 0, transferred: copy.buffer.byteLength === 4, callableRejected }); }",
    );
    let mut worker = worker(&bundles, Duration::from_secs(2));
    for actor in ["alice", "bob"] {
        let output = invoke(&mut worker, input("/", actor), Duration::from_secs(2)).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&output.body).unwrap(),
            json!({"monotonic": true, "cycle": true, "detached": true, "transferred": true, "callableRejected": true})
        );
    }
}

#[test]
fn buffered_responses_preserve_bytes_and_body_overrides() {
    let bundle = Bundle::new(
        r#"
        export async function handle(request) {
          const path = new URL(request.url).pathname;
          if (path === '/overridden') {
            const response = new Response('original');
            const alternate = new Response('overridden');
            Object.defineProperty(response, 'body', { get: () => alternate.body });
            return response;
          }
          if (path === '/exposed') {
            const response = new Response('observed');
            if (response.body !== response.body) throw new Error('Body identity changed');
            const reader = response.body.getReader();
            reader.releaseLock();
            return response;
          }
          const bytes = new TextEncoder().encode('á🌎');
          const response = new Response(bytes);
          bytes.fill(0);
          return response;
        }
    "#,
    );
    let timeout = Duration::from_secs(5);
    let mut worker = worker(&bundle, timeout);
    for (path, expected) in [("/overridden", "overridden"), ("/exposed", "observed"), ("/buffered", "á🌎")] {
        let response = invoke(&mut worker, input(path, "alice"), timeout).unwrap();
        assert_eq!(response.body, expected, "{path}");
    }
}

#[test]
fn host_requests_and_string_bodies_follow_the_web_contract() {
    let bundle = Bundle::new(
        r#"
        export async function handle(request) {
          const url = new URL(new Proxy(request, {}).url);
          const units = Number(url.searchParams.get('units') ?? 0);
          if (url.pathname === '/text') return new Response(url.searchParams.get('text'));
          if (url.pathname === '/lone') return new Response('a\ud800b');
          if (url.pathname === '/mark') return new Response('\ufeff\ufeffmarked');
          if (url.pathname === '/long') return new Response('é'.repeat(units));
          if (url.pathname === '/empty') return Response.json(undefined);
          if (url.pathname === '/patched') {
            const append = Headers.prototype.append;
            Headers.prototype.append = function(name, value) { return append.call(this, name, `${value}; patched`); };
            return Response.json({ patched: true });
          }
          if (url.pathname === '/cookies') {
            const headers = new Headers([['X-Second', ' 2 '], ['Set-Cookie', 'b=2']]);
            headers.append('set-cookie', 'a=1');
            headers.append('Accept', 'one');
            headers.append('ACCEPT', 'two');
            headers.set('x-first', '1');
            headers.delete('X-Missing');
            return Response.json({ all: [...headers], cookies: headers.getSetCookie(), accept: headers.get('aCCept'), required: Headers.length }, { status: 201, headers });
          }
          if (url.pathname === '/wrapped') {
            const lazy = { proxy: new Proxy(request, {}), derived: Object.create(request) };
            const proxied = [lazy.proxy.url, lazy.proxy.headers.get('x-host')];
            const inherited = [lazy.derived.url, lazy.derived.headers.get('x-host')];
            return Response.json({ proxied, inherited, shared: lazy.derived.headers === request.headers });
          }
          if (url.pathname === '/frozen') {
            Object.freeze(request);
            const refusals = ['headers', 'url'].map(name => {
              try { request[name] = 'replaced'; return null; }
              catch (error) { return error.name; }
            });
            request.headers.set('x-added', 'yes');
            return Response.json({ refusals, headers: [...request.headers], url: request.url, method: request.method });
          }
          if (url.pathname === '/sealed') {
            Object.seal(request);
            request.headers = new Headers({ 'x-assigned': 'yes' });
            request.url = 'https://example.test/assigned';
            return Response.json({ headers: [...request.headers], url: request.url });
          }
          const untouched = Object.keys(request);
          const own = ['url', 'headers', 'method'].map(name => Object.hasOwn(request, name));
          const copy = { ...request };
          const same = request.headers === request.headers && copy.headers instanceof Headers;
          request.headers.set('x-added', 'yes');
          const derived = new Request(request, { headers: { 'x-derived': 'yes' } });
          const renamed = new Request('https://example.test/other', request);
          request.url = 'https://example.test/assigned';
          request.headers = new Headers({ 'x-assigned': 'yes' });
          const cloned = request.clone();
          return Response.json({
            untouched, own, same, copied: copy.url, method: copy.method,
            derived: [derived.url, [...derived.headers]], renamed: [renamed.url, [...renamed.headers]],
            cloned: [cloned.url, [...cloned.headers]], signal: request.signal.aborted, body: request.body,
            names: Object.keys(request), json: JSON.stringify(cloned),
          });
        }
    "#,
    );
    let timeout = Duration::from_secs(5);
    let mut worker = worker(&bundle, timeout);
    let long = |units: usize| "é".repeat(units);
    for (path, expected) in [
        ("/text?text=", String::new()),
        ("/text?text=%22%5C%0A%F0%9F%8C%8E", "\"\\\n🌎".into()),
        ("/lone", "a\u{fffd}b".into()),
        ("/mark", "\u{feff}marked".into()),
        ("/long?units=65536", long(65536)),
        ("/long?units=65537", long(65537)),
        ("/empty", String::new()),
    ] {
        let output = invoke(&mut worker, input(path, "alice"), timeout).unwrap();
        assert!(output.body == expected, "{path} returned {} bytes", output.body.len());
    }

    let patched = invoke(&mut worker, input("/patched", "alice"), timeout).unwrap();
    assert_eq!(patched.headers, vec![("content-type".to_owned(), "application/json; patched; patched".to_owned())]);

    let cookies = invoke(&mut worker, input("/cookies", "alice"), timeout).unwrap();
    let expected = [
        ("accept", "one, two"),
        ("content-type", "application/json"),
        ("set-cookie", "b=2"),
        ("set-cookie", "a=1"),
        ("x-first", "1"),
        ("x-second", "2"),
    ];
    assert_eq!(cookies.status, 201);
    assert_eq!(cookies.headers, expected.map(|(name, value)| (name.to_owned(), value.to_owned())));
    assert_eq!(
        serde_json::from_str::<Value>(&cookies.body).unwrap(),
        json!({
            "all": [["accept", "one, two"], ["set-cookie", "b=2"], ["set-cookie", "a=1"], ["x-first", "1"], ["x-second", "2"]],
            "cookies": ["b=2", "a=1"], "accept": "one, two", "required": 0 })
    );

    let mut hosted = |path: &str| {
        let mut request = input(path, "alice");
        request.headers = vec![("x-host".into(), "yes".into())];
        invoke(&mut worker, request, timeout).unwrap()
    };
    let address = "http://example.test/wrapped";
    assert_eq!(
        serde_json::from_str::<Value>(&hosted("/wrapped").body).unwrap(),
        json!({"proxied": [address, "yes"], "inherited": [address, "yes"], "shared": true})
    );
    assert_eq!(
        serde_json::from_str::<Value>(&hosted("/frozen").body).unwrap(),
        json!({
            "refusals": ["TypeError", "TypeError"], "headers": [["x-added", "yes"], ["x-host", "yes"]],
            "url": "http://example.test/frozen", "method": "GET" })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&hosted("/sealed").body).unwrap(),
        json!({"headers": [["x-assigned", "yes"]], "url": "https://example.test/assigned"})
    );
    let observed = hosted("/request");
    assert_eq!(
        serde_json::from_str::<Value>(&observed.body).unwrap(),
        json!({
            "untouched": ["headers", "url", "method"], "own": [true, true, true], "same": true,
            "copied": "http://example.test/request", "method": "GET",
            "derived": ["http://example.test/request", [["x-derived", "yes"]]],
            "renamed": ["https://example.test/other", [["x-added", "yes"], ["x-host", "yes"]]],
            "cloned": ["https://example.test/assigned", [["x-assigned", "yes"]]],
            "signal": false, "body": null, "names": ["headers", "url", "method"],
            "json": r#"{"headers":{},"url":"https://example.test/assigned","method":"GET"}"# })
    );
}

#[test]
fn request_web_apis_use_fresh_clock_entropy_and_cancelled_timers() {
    let bundle = Bundle::new(
        r#"
        export async function handle(request) {
          const path = new URL(request.url).pathname;
          if (path === '/crypto') {
            const data = new TextEncoder().encode('abc');
            const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', data));
            const key = await crypto.subtle.importKey('raw', new TextEncoder().encode('secret'),
              { name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']);
            const signature = await crypto.subtle.sign('HMAC', key, data);
            const verified = await crypto.subtle.verify('HMAC', key, signature, data);
            const random = crypto.getRandomValues(new Uint8Array(16));
            return Response.json({
              digest: [...digest].map(value => value.toString(16).padStart(2, '0')).join(''),
              verified, random: [...random], uuid: crypto.randomUUID(),
              key: key instanceof CryptoKey,
            });
          }
          if (path === '/timer') {
            const before = performance.now();
            const wall = Date.now();
            await new Promise(resolve => setTimeout(resolve, 25));
            return Response.json({ elapsed: performance.now() - before, wallElapsed: Date.now() - wall });
          }
          if (path === '/interval') {
            let count = 0;
            await new Promise((resolve, reject) => {
              const timer = setInterval(() => {
                if (++count === 3) { clearInterval(timer); resolve(); }
              }, 5);
              setTimeout(() => reject(new Error('interval did not fire')), 250);
            });
            return Response.json({ count });
          }
          if (path === '/cancel') {
            return new Response(await new Promise(resolve => {
              const late = setTimeout(() => resolve('late'), 25);
              setTimeout(() => { clearTimeout(late); setTimeout(() => resolve('cleared'), 50); }, 0);
            }));
          }
          if (path === '/pending') {
            await new Promise(resolve => setTimeout(resolve, 60000));
            return new Response('late');
          }
          if (path === '/retire') {
            setInterval(() => { globalThis.retiredIntervalFired = true; }, 1);
            return new Response('retired');
          }
          if (path === '/after') await new Promise(resolve => setTimeout(resolve, 20));
          setTimeout(() => { globalThis.retiredTimerFired = true; }, 60000);
          return Response.json({
            timer: typeof setTimeout,
            retired: globalThis.retiredTimerFired ?? false,
            intervalRetired: globalThis.retiredIntervalFired ?? false,
          });
        }
    "#,
    );
    let mut worker = worker(&bundle, Duration::from_secs(5));
    let timeout = Duration::from_secs(5);

    let crypto: Value =
        serde_json::from_str(&invoke(&mut worker, input("/crypto", "alice"), timeout).unwrap().body).unwrap();
    assert_eq!(crypto["digest"], "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(crypto["verified"], true);
    assert_eq!(crypto["key"], true);
    assert_eq!(crypto["random"].as_array().unwrap().len(), 16);
    assert_eq!(crypto["uuid"].as_str().unwrap().len(), 36);
    let crypto_next: Value =
        serde_json::from_str(&invoke(&mut worker, input("/crypto", "alice"), timeout).unwrap().body).unwrap();
    assert_ne!(crypto["random"], crypto_next["random"]);

    let timer: Value =
        serde_json::from_str(&invoke(&mut worker, input("/timer", "alice"), timeout).unwrap().body).unwrap();
    assert!(timer["elapsed"].as_f64().unwrap() >= 20.0);
    assert!(timer["wallElapsed"].as_f64().unwrap() >= 20.0);
    assert_eq!(
        serde_json::from_str::<Value>(&invoke(&mut worker, input("/interval", "alice"), timeout).unwrap().body)
            .unwrap()["count"],
        3
    );
    assert_eq!(invoke(&mut worker, input("/cancel", "alice"), timeout).unwrap().body, "cleared");
    let pending = invoke(&mut worker, input("/pending", "alice"), Duration::from_millis(50)).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&pending), "deadline_exceeded");
    assert_eq!(invoke(&mut worker, input("/retire", "alice"), timeout).unwrap().body, "retired");
    let after: Value =
        serde_json::from_str(&invoke(&mut worker, input("/after", "alice"), timeout).unwrap().body).unwrap();
    assert_eq!(after, json!({"timer": "function", "retired": false, "intervalRetired": false}));
}

#[test]
fn webcrypto_vectors_match_on_each_invocation() {
    let source = fixtures::webcrypto_vectors();
    let timeout = Duration::from_secs(10);
    let mut worker = worker(&Bundle::new(&source), timeout);
    for (path, expected) in [("/vectors", "passed"), ("/reuse", "true"), ("/vectors", "passed")] {
        let reply = invoke(&mut worker, input(path, "alice"), timeout).unwrap_or_else(|error| {
            panic!("{path}: {error:#}; detail={:?}", konae_functions_executor::error_detail(&error))
        });
        assert_eq!(reply.body, expected, "{path}");
    }
}

#[test]
fn request_webcrypto_imports_fixture_jwks_and_verifies_signatures() {
    let keys: Value =
        serde_json::from_str(&fs::read_to_string("../../spikes/node-compat/test-jwks.json").unwrap()).unwrap();
    let source = r#"
      const keys = __KEYS__;
      export async function handle() {
        const results = {};
        for (const algorithm of ['ES256', 'RS256']) {
          const ecdsa = algorithm === 'ES256';
          const name = ecdsa ? 'ECDSA' : 'RSASSA-PKCS1-v1_5';
          const parameters = ecdsa ? { name, namedCurve: 'P-256' } : { name, hash: 'SHA-256' };
          const privateKey = await crypto.subtle.importKey('jwk', keys[algorithm].privateKey,
            parameters, false, ['sign']);
          const publicKey = await crypto.subtle.importKey('jwk', keys[algorithm].publicKey,
            parameters, true, ['verify']);
          const data = new TextEncoder().encode('konae');
          const signature = await crypto.subtle.sign(
            ecdsa ? { name, hash: 'SHA-256' } : name, privateKey, data);
          results[algorithm] = {
            nativeKeys: privateKey instanceof CryptoKey && publicKey instanceof CryptoKey,
            verified: await crypto.subtle.verify(
              ecdsa ? { name, hash: 'SHA-256' } : name, publicKey, signature, data),
          };
        }
        return Response.json(results);
      }
    "#
    .replace("__KEYS__", &keys.to_string());
    let bundle = Bundle::new(&source);
    let mut worker = worker(&bundle, Duration::from_secs(15));
    let response = invoke(&mut worker, input("/jwk", "alice"), Duration::from_secs(15)).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&response.body).unwrap(),
        json!({ "ES256": {"nativeKeys": true, "verified": true}, "RS256": {"nativeKeys": true, "verified": true}, })
    );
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
    ] {
        let bundle = Bundle::new(source);
        let reply = prepare(&bundle.path().join("orders.mjs"), &bundle.path().join("orders.wasm"));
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
        Err("cancelled".into())
    };

    let error = worker.invoke_with("orders", input("/cancel", "alice"), &budget, &mut callback).unwrap_err();
    assert!(callback_entered);
    assert_eq!(konae_functions_executor::error_code(&error), "cancelled");
    assert_eq!(worker.pid(), Some(pid));

    let output = invoke(&mut worker, input("/ok", "bob"), Duration::from_secs(2)).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&output.body).unwrap(), json!({"alive": true}));
    assert_eq!(worker.pid(), Some(pid));
}

#[test]
fn timer_string_callbacks_are_refused() {
    let bundle = Bundle::new(
        "export function handle() { try { setTimeout('globalThis.executed = true', 0); } catch (error) { return Response.json({ name: error.name, executed: globalThis.executed === true }); } return new Response('accepted'); }",
    );
    let mut worker = worker(&bundle, Duration::from_secs(5));
    let output = invoke(&mut worker, input("/", "alice"), Duration::from_secs(2)).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&output.body).unwrap(), json!({"name": "TypeError", "executed": false}));
}

#[test]
fn get_does_not_poll_the_request_body() {
    struct UnexpectedBody;
    impl konae_functions_executor::RequestBody for UnexpectedBody {
        fn read_chunk(&self, _: usize) -> Result<konae_functions_executor::RequestBodyChunk, String> {
            panic!("GET requested a body chunk");
        }
        fn complete(&self) -> bool {
            true
        }
    }

    let bundle = Bundle::new(
        "export async function handle(request) { await Promise.resolve(); return Response.json({ body: request.body }); }",
    );
    let mut worker = worker(&bundle, Duration::from_secs(5));
    let reply = worker
        .invoke_with_body(
            "orders",
            input("/", "alice"),
            std::sync::Arc::new(UnexpectedBody),
            &Budget::new(Duration::from_secs(2)),
            &mut |_, _| Err("forbidden".into()),
        )
        .unwrap();
    assert_eq!(reply.body, r#"{"body":null}"#);
}

#[test]
fn no_instance_outlives_its_request() {
    let bundle = Bundle::new(&fixtures::holds_memory("new Uint8Array(32 << 20).fill(7)"));
    let mut worker = worker(&bundle, Duration::from_secs(5));
    let pid = worker.pid().unwrap();
    let body = |worker: &mut Worker, path| invoke(worker, input(path, "alice"), Duration::from_secs(5)).unwrap().body;
    assert_eq!(body(&mut worker, "/"), "0");
    let idle_kib = fixtures::resident_kib(pid);
    assert_eq!(body(&mut worker, "/hold"), fixtures::HELD_BYTES.to_string());
    let limit_kib = idle_kib + fixtures::HELD_BYTES / 2048;
    let after_kib = fixtures::resident_kib_within(pid, limit_kib);
    assert!(after_kib <= limit_kib, "worker kept {after_kib} KiB after the reply; {idle_kib} KiB before it");
    assert_eq!(body(&mut worker, "/"), "0");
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
fn no_host_apis_or_raw_ipc_imports_are_visible_to_javascript() {
    let bundle = Bundle::new(
        r#"
        export function handle() {
            const names = ['Deno', 'process', 'require', 'WebAssembly',
                '__konae', 'op_worker_call', 'op_worker_body_read',
                'op_worker_failure'];
            return Response.json(names.filter(name => globalThis[name] !== undefined));
        }
    "#,
    );
    let mut local_worker = worker(&bundle, Duration::from_secs(2));
    let output = invoke(&mut local_worker, input("/", "alice"), Duration::from_secs(2))
        .unwrap_or_else(|error| panic!("{error}; {}", local_worker.diagnostics()));
    assert_eq!(output.body, "[]");
}

#[test]
fn executor_refuses_a_worker_over_its_resident_memory_budget() {
    let bundle = Bundle::new("export function handle() { return new Response('ok'); }");
    let timeout = Duration::from_secs(5);
    let limits = WorkerLimits { heap_bytes: 1024 * 1024, rss_bytes: 1024 * 1024, ..WorkerLimits::default() };
    let error = try_worker_with_limits(&bundle, timeout, limits)
        .and_then(|mut worker| invoke(&mut worker, input("/", "alice"), timeout))
        .unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&error), "worker_memory_limit");
}

#[test]
fn linear_memory_limit_refuses_a_large_allocation() {
    let bundle = Bundle::new(
        r#"
        export function handle() {
            const bytes = new Uint8Array(80 * 1024 * 1024);
            bytes.fill(42);
            return Response.json(bytes[0]);
        }
    "#,
    );
    let mut worker = worker(&bundle, Duration::from_secs(2));
    let error = invoke(&mut worker, input("/", "alice"), Duration::from_secs(2)).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&error), "worker_memory_limit");
}

#[test]
fn response_limit_refuses_an_oversized_body() {
    let bundle = Bundle::new(
        "export function handle(request) { const size = Number(new URL(request.url).searchParams.get('size')); return new Response('x'.repeat(size)); }",
    );
    let timeout = Duration::from_secs(10);
    let mut worker = worker(&bundle, timeout);
    let limit = WorkerLimits::default().response_bytes;
    let result = invoke(&mut worker, input(&format!("/?size={limit}"), "alice"), timeout).unwrap();
    assert_eq!(result.body.len(), limit);
    let error = invoke(&mut worker, input(&format!("/?size={}", limit + 1), "alice"), timeout).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&error), "response_too_large");
}

#[test]
fn reply_chunks_fit_guest_memory_and_preserve_limits() {
    let bundle = Bundle::new(
        r#"
        export function handle(request) {
          const path = new URL(request.url).pathname;
          if (path === '/split') return new Response(new ReadableStream({ start(c) {
            c.enqueue(Uint8Array.of(0xf0, 0x9f));
            c.enqueue(Uint8Array.of(0xa6, 0x8a));
            c.close();
          } }));
          if (path === '/malformed') return new Response(new ReadableStream({ start(c) {
            c.enqueue(Uint8Array.of(0xc3));
            c.enqueue(Uint8Array.of(0x28));
            c.close();
          } }));
          if (path === '/bom') return new Response('\uFEFFok');
          if (path === '/framing') return new Response('x', { headers: { 'content-length': '1' } });
          let left = Number(new URL(request.url).searchParams.get('size'));
          let sent = 0;
          return new Response(new ReadableStream({
            pull(controller) {
              if (!left) return controller.close();
              const size = Math.min(65536, left);
              const bytes = new Uint8Array(size);
              bytes.fill(97 + sent++ % 26);
              controller.enqueue(bytes);
              left -= size;
            },
          }));
        }
    "#,
    );
    let timeout = Duration::from_secs(10);
    let mut worker = worker(&bundle, timeout);
    for size in [256 * 1024, 1024 * 1024, 2 * 1024 * 1024] {
        let result = invoke(&mut worker, input(&format!("/?size={size}"), ""), timeout)
            .unwrap_or_else(|error| panic!("{error}; {}", worker.diagnostics()));
        assert_eq!(result.body.len(), size);
        for (index, chunk) in result.body.as_bytes().chunks(65536).enumerate() {
            assert!(chunk.iter().all(|&byte| byte == b'a' + (index % 26) as u8));
        }
    }
    let split = invoke(&mut worker, input("/split", ""), timeout)
        .unwrap_or_else(|error| panic!("{error}; {}", worker.diagnostics()));
    assert_eq!(split.body, "🦊");
    let bom = invoke(&mut worker, input("/bom", ""), timeout).unwrap();
    assert_eq!(bom.body, "ok");
    let framing = invoke(&mut worker, input("/framing", ""), timeout).unwrap();
    assert_eq!(
        framing.headers,
        vec![("content-length".into(), "1".into()), ("content-type".into(), "text/plain;charset=UTF-8".into()),]
    );
    let mut malformed_worker = worker_with_limits(&bundle, timeout, WorkerLimits::default());
    let malformed = invoke(&mut malformed_worker, input("/malformed", ""), timeout).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&malformed), "invalid_response");
    let mut oversized_worker = worker_with_limits(&bundle, timeout, WorkerLimits::default());
    let error = invoke(&mut oversized_worker, input("/?size=2097153", ""), timeout).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&error), "response_too_large");
}

#[test]
fn reply_limit_and_cancel_are_independent_of_the_http_envelope() {
    let bundle = Bundle::new(
        r#"
        export function handle(request) {
          if (new URL(request.url).pathname === '/text') return new Response('x'.repeat(Number(new URL(request.url).searchParams.get('size'))));
          if (new URL(request.url).pathname === '/cancel') return new Response(new ReadableStream({
            pull(c) { c.enqueue(new Uint8Array(65536)); },
            cancel() { return Promise.resolve(); },
          }));
          const size = Number(new URL(request.url).searchParams.get('size'));
          return new Response(new Uint8Array(size));
        }
    "#,
    );
    let timeout = Duration::from_secs(10);
    let limits = WorkerLimits { response_bytes: 1024 * 1024, ..WorkerLimits::default() };
    let mut worker = worker_with_limits(&bundle, timeout, limits.clone());
    let exact = invoke(&mut worker, input("/?size=1048576", ""), timeout)
        .unwrap_or_else(|error| panic!("{error}; {}", worker.diagnostics()));
    assert_eq!(exact.body.len(), 1024 * 1024);
    let text = invoke(&mut worker, input("/text?size=1048576", ""), timeout)
        .unwrap_or_else(|error| panic!("{error}; {}", worker.diagnostics()));
    assert_eq!(text.body.len(), 1024 * 1024);
    let over = invoke(&mut worker, input("/?size=1048577", ""), timeout).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&over), "response_too_large");
    let mut cancel_worker = worker_with_limits(&bundle, timeout, limits);
    let cancel = invoke(&mut cancel_worker, input("/cancel", ""), timeout).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&cancel), "response_too_large");
}

struct Arriving {
    waiting: std::sync::Mutex<Vec<Result<(Vec<u8>, bool), String>>>,
    arrived: std::sync::Mutex<Option<(Vec<u8>, bool)>>,
}

impl konae_functions_executor::RequestBody for Arriving {
    fn read_chunk(&self, _: usize) -> Result<konae_functions_executor::RequestBodyChunk, String> {
        std::thread::sleep(Duration::from_millis(20));
        let (bytes, done) = self.waiting.lock().unwrap().pop().expect("a read the test did not plan")?;
        Ok(konae_functions_executor::RequestBodyChunk::new(bytes, done))
    }
    fn arrived_chunk(&self, _: usize) -> Result<Option<konae_functions_executor::RequestBodyChunk>, String> {
        let arrived = self.arrived.lock().unwrap().take();
        Ok(arrived.map(|(bytes, done)| konae_functions_executor::RequestBodyChunk::new(bytes, done)))
    }
    fn complete(&self) -> bool {
        self.waiting.lock().unwrap().is_empty()
    }
}

fn post(
    worker: &mut Worker,
    path: &str,
    arrived: Option<(Vec<u8>, bool)>,
    mut waiting: Vec<Result<(Vec<u8>, bool), String>>,
) -> anyhow::Result<konae_functions_executor::Output> {
    waiting.reverse();
    worker.invoke_with_body(
        "orders",
        Input { method: "POST".into(), ..input(path, "alice") },
        std::sync::Arc::new(Arriving { waiting: waiting.into(), arrived: arrived.into() }),
        &Budget::new(Duration::from_secs(5)),
        &mut |_, _| Err("forbidden".into()),
    )
}

#[test]
fn a_body_that_arrived_with_its_request_is_whole_and_belongs_to_that_request_only() {
    let bundle = Bundle::new(
        "export async function handle(request) { if (new URL(request.url).pathname === '/ignore') return new Response('ignored'); return Response.json([...new Uint8Array(await request.arrayBuffer())]); }",
    );
    let mut worker = worker(&bundle, Duration::from_secs(5));
    let bytes = |output: konae_functions_executor::Output| serde_json::from_str::<Vec<u8>>(&output.body).unwrap();
    let raw = vec![0, b'\n', 0xff, 0xfe, b'"', 0x80];

    let whole = post(&mut worker, "/", Some((raw.clone(), true)), Vec::new()).unwrap();
    assert_eq!(bytes(whole), raw);

    let split =
        post(&mut worker, "/", Some((vec![1, 2], false)), vec![Ok((vec![3], false)), Ok((vec![4], true))]).unwrap();
    assert_eq!(bytes(split), [1, 2, 3, 4]);

    let ignored = post(&mut worker, "/ignore", Some((vec![9; 65536], true)), Vec::new()).unwrap();
    assert_eq!(ignored.body, "ignored");

    let late = post(&mut worker, "/", None, vec![Ok((vec![5], true))]).unwrap();
    assert_eq!(bytes(late), [5]);
}

#[test]
fn a_worker_waiting_for_a_body_is_cancelled_and_used_again() {
    let bundle = Bundle::new("export async function handle(request) { return Response.json(await request.text()); }");
    let mut worker = worker(&bundle, Duration::from_secs(5));
    let pid = worker.pid();
    for _ in 0..3 {
        let error = post(&mut worker, "/", None, vec![Err("deadline_exceeded".into())]).unwrap_err();
        assert_eq!(konae_functions_executor::error_code(&error), "deadline_exceeded");
        assert_eq!(worker.pid(), pid);
        let next = post(&mut worker, "/", None, vec![Ok((b"next".to_vec(), true))]).unwrap();
        assert_eq!(next.body, "\"next\"");
    }
}

#[test]
fn prepared_handshake_checks_the_abi_before_requiring_the_interrupt_pipe() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    for (abi, descriptor, expected) in [
        ("konae-functions-ipc/7", None, "worker_protocol_mismatch"),
        (protocol::ABI, None, "invalid_init"),
        (protocol::ABI, Some("3"), "invalid_init"),
    ] {
        let mut child = Command::new(RUNNER)
            .arg("--function-worker")
            .env_clear()
            .envs(descriptor.map(|fd| (protocol::INTERRUPT_FD_ENV, fd)))
            .env("KONAE_INTERNAL_FUNCTIONS_SANDBOX", "disabled")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let init = ParentMessage::InitPrepared {
            abi: abi.into(),
            generation: "test".into(),
            limits: WorkerLimits::default(),
            components: [("orders".into(), 5)].into(),
        };
        let frame = protocol::encode_parent(&init).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&frame[4..]).unwrap(),
            json!({
                "kind": "InitPrepared", "abi": abi, "generation": "test",
                "limits": WorkerLimits::default(), "components": {"orders": 5}
            })
        );
        child.stdin.take().unwrap().write_all(&frame).unwrap();
        let reply = protocol::read_child(&mut child.stdout.take().unwrap()).unwrap();
        assert!(matches!(reply, ChildMessage::Failure { capability: None, code, .. } if code == expected));
        assert!(!child.wait().unwrap().success());
    }
}

struct PipedWorker {
    process: std::process::Child,
    requests: std::process::ChildStdin,
    replies: std::process::ChildStdout,
    interrupts: std::io::PipeWriter,
}

impl PipedWorker {
    fn start(bundle: &Bundle) -> Self {
        use std::os::{fd::AsRawFd, unix::process::CommandExt};

        let source = bundle.sources().next().unwrap();
        let native = source.with_extension("cwasm");
        compile(&source, &native);
        let component = fs::File::open(native).unwrap();
        let (reader, interrupts) = std::io::pipe().unwrap();
        let inherited = [component.as_raw_fd(), reader.as_raw_fd()];
        let mut command = std::process::Command::new(RUNNER);
        command
            .arg("--function-worker")
            .env(protocol::INTERRUPT_FD_ENV, inherited[1].to_string())
            .env("KONAE_INTERNAL_FUNCTIONS_SANDBOX", "disabled")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        unsafe {
            command.pre_exec(move || match inherited.iter().all(|fd| libc::fcntl(*fd, libc::F_SETFD, 0) == 0) {
                true => Ok(()),
                false => Err(std::io::Error::last_os_error()),
            });
        }
        let mut process = command.spawn().unwrap();
        let (requests, replies) = (process.stdin.take().unwrap(), process.stdout.take().unwrap());
        let mut worker = Self { process, requests, replies, interrupts };
        worker.send(&ParentMessage::InitPrepared {
            abi: protocol::ABI.into(),
            generation: "piped".into(),
            limits: WorkerLimits::default(),
            components: [("orders".into(), inherited[0] as u32)].into(),
        });
        assert!(matches!(worker.receive(), ChildMessage::Ready { .. }));
        worker
    }

    fn send(&mut self, message: &ParentMessage) {
        use std::io::Write;
        self.requests.write_all(&protocol::encode_parent(message).unwrap()).unwrap();
    }

    fn receive(&mut self) -> ChildMessage {
        protocol::read_child(&mut self.replies).unwrap()
    }

    fn interrupt(&mut self, request: u64) {
        use std::io::Write;
        self.interrupts.write_all(&request.to_be_bytes()).unwrap();
    }

    fn invoke(&mut self, request: u64, path: &str) -> Capability {
        let capability = Capability { generation: "piped".into(), request, token: format!("token-{request}") };
        self.send(&ParentMessage::Invoke {
            capability: capability.clone(),
            function: "orders".into(),
            input: input(path, "alice"),
            arrived: None,
        });
        capability
    }

    fn answers(&mut self, request: u64) {
        let expected = self.invoke(request, "/");
        let ChildMessage::Reply { capability, output } = self.receive() else {
            panic!("request {request} got no reply")
        };
        assert_eq!((capability, output.body.as_str()), (expected, "next"));
    }
}

impl Drop for PipedWorker {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

const WAITS_FOR_AN_ACTION: &str = "export async function handle(request, context) { if (new URL(request.url).pathname === '/wait') await context.actions.call('wait', {}); return new Response('next'); }";

#[test]
fn a_reply_that_arrives_after_its_request_failed_leaves_the_worker_serving() {
    let mut worker = PipedWorker::start(&Bundle::new(WAITS_FOR_AN_ACTION));
    let late_replies = |capability: &Capability| {
        [
            ParentMessage::OperationResult {
                capability: capability.clone(),
                sequence: 1,
                result: Err("deadline_exceeded".into()),
            },
            ParentMessage::BodyChunk {
                capability: capability.clone(),
                sequence: 1,
                body_len: 1,
                bytes: vec![1],
                done: true,
            },
            ParentMessage::ResourceChunk {
                capability: capability.clone(),
                sequence: 1,
                handle: 1,
                body_len: 1,
                bytes: vec![1],
                done: true,
            },
        ]
    };
    let first = worker.invoke(1, "/wait");
    assert!(matches!(worker.receive(), ChildMessage::Operation { .. }));
    worker.interrupt(1);
    worker.send(&ParentMessage::Cancel { capability: first.clone() });
    assert!(matches!(worker.receive(), ChildMessage::Failure { capability: Some(failed), .. } if failed == first));
    for late in late_replies(&first) {
        worker.send(&late);
    }
    worker.answers(2);

    let never_asked = Capability { generation: "piped".into(), request: 3, token: "token-3".into() };
    worker.send(&late_replies(&never_asked)[0]);
    assert!(protocol::read_child(&mut worker.replies).is_err());
}

#[test]
fn an_interrupt_that_arrives_after_its_reply_leaves_later_requests_alone() {
    let mut worker = PipedWorker::start(&Bundle::new(WAITS_FOR_AN_ACTION));
    worker.answers(1);
    for request in 2..20 {
        worker.interrupt(request - 1);
        worker.answers(request);
    }
}

#[test]
fn body_chunks_keep_their_bytes_under_the_default_heap() {
    use konae_functions_executor::{RequestBody, RequestBodyChunk};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    struct Upload(Mutex<usize>, AtomicBool);
    const LENGTH: usize = 100_000_000;

    impl RequestBody for Upload {
        fn read_chunk(&self, maximum: usize) -> Result<RequestBodyChunk, String> {
            let mut sent = self.0.lock().unwrap();
            if *sent == LENGTH {
                self.1.store(true, Ordering::Release);
                return Ok(RequestBodyChunk::new(Vec::new(), true));
            }
            let len = maximum.min(LENGTH - *sent);
            let byte = (*sent / 65536 % 256) as u8;
            *sent += len;
            Ok(RequestBodyChunk::new(vec![byte; len], false))
        }

        fn complete(&self) -> bool {
            self.1.load(Ordering::Acquire)
        }
    }

    let bundle = Bundle::new(
        r#"
        export async function handle(request) {
          const reader = request.body.getReader();
          let first;
          let last;
          let total = 0;
          let checksum = 0;
          for (;;) {
            const { value, done } = await reader.read();
            if (done) break;
            first ??= value;
            last = value[0];
            total += value.byteLength;
            for (let index = 0; index < value.length; index++) checksum = (checksum + value[index]) >>> 0;
          }
          return Response.json({ total, first: first[0], last, checksum });
        }
    "#,
    );
    let timeout = Duration::from_secs(180);
    let mut worker = worker(&bundle, timeout);
    let body = Arc::new(Upload(Mutex::new(0), AtomicBool::new(false)));
    let request = Input { method: "POST".into(), ..input("/", "") };
    let result = worker
        .invoke_with_body("orders", request, body.clone(), &Budget::new(timeout), &mut |_, _| Err("forbidden".into()))
        .unwrap_or_else(|error| {
            panic!(
                "After {} bytes: {error:#}, detail={:?}",
                body.0.lock().unwrap(),
                konae_functions_executor::error_detail(&error)
            )
        });
    assert_eq!(
        serde_json::from_str::<Value>(&result.body).unwrap(),
        json!({
            "total": LENGTH,
            "first": 0,
            "last": (LENGTH - 1) / 65536 % 256,
            "checksum": (0..LENGTH).fold(0u32, |sum, index| sum.wrapping_add(((index / 65536) % 256) as u32)) })
    );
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
    } else {
        assert_eq!(konae_functions_executor::error_code(&result.unwrap_err()), "response_too_large");
    }
    eprintln!(
        "response_probe_bytes={size} peak_worker_rss_kib={}",
        peak_kib.load(std::sync::atomic::Ordering::Relaxed)
    );
}

#[test]
fn web_apis_preserve_utf8_and_form_data_files() {
    let bundle = Bundle::new(
        r#"
        export async function handle(request) {
            if (new URL(request.url).pathname === '/raw') {
                const boundary = 'konae-raw-boundary';
                const raw = new Blob([
                    `--${boundary}\r\nContent-Disposition: form-data; name="name"\r\n\r\nMadrid 🦊\r\n--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="binary.bin"\r\nContent-Type: application/octet-stream\r\n\r\n`,
                    new Uint8Array([0, 255]), `\r\n--${boundary}--\r\n`,
                ]);
                const rawRequest = new Request('https://example.test/raw', {
                    method: 'POST', headers: { 'content-type': `multipart/form-data; boundary=${boundary}` }, body: raw,
                });
                const form = await rawRequest.formData();
                const file = form.get('file');
                return Response.json({name: form.get('name'), filename: file.name, type: file.type,
                    binary: [...new Uint8Array(await file.arrayBuffer())]});
            }
            const form = new FormData();
            form.append('name', 'Madrid 🦊');
            form.append('file', new Blob([new Uint8Array([0, 255])], {type: 'application/octet-stream'}), 'binary.bin');
            const parsed = await new Request('https://example.test', { method: 'POST', body: form }).formData();
            const file = parsed.get('file');
            const controller = new AbortController();
            controller.abort('cancelled');
            return Response.json({
                name: parsed.get('name'), filename: file.name, type: file.type,
                binary: [...new Uint8Array(await file.arrayBuffer())], aborted: controller.signal.aborted,
                utf8: new TextDecoder().decode(new TextEncoder().encode('🇪🇸'))
            });
        }
    "#,
    );
    let mut local_worker = worker(&bundle, Duration::from_secs(2));
    let output = invoke(&mut local_worker, input("/", "alice"), Duration::from_secs(2))
        .unwrap_or_else(|error| panic!("{error}; {}", local_worker.diagnostics()));
    assert_eq!(
        serde_json::from_str::<Value>(&output.body).unwrap(),
        json!({
            "name": "Madrid 🦊", "filename": "binary.bin", "type": "application/octet-stream",
            "binary": [0, 255], "aborted": true, "utf8": "🇪🇸" })
    );
    let output = invoke(&mut local_worker, input("/raw", "alice"), Duration::from_secs(2))
        .unwrap_or_else(|error| panic!("{error}; {}", local_worker.diagnostics()));
    assert_eq!(
        serde_json::from_str::<Value>(&output.body).unwrap(),
        json!({"name": "Madrid 🦊", "filename": "binary.bin", "type": "application/octet-stream", "binary": [0, 255]})
    );
}

#[test]
fn the_runner_follows_the_portable_web_contract() {
    let bundles = Bundle::new(include_str!("../../functions-guest/fixtures/function-contract.js"));
    let timeout = Duration::from_secs(5);
    let mut instance = worker(&bundles, timeout);
    let output = invoke(&mut instance, input("/", "alice"), timeout).unwrap();
    drop(instance);
    assert_eq!(
        serde_json::from_str::<Value>(&output.body).unwrap(),
        json!({ "initializedAt": 0, "fetch": "function", "wasm": "undefined", "requestSignal": true, "appSignal": "fixture" })
    );
    let mut headers = worker(&bundles, timeout);
    let headers_output = invoke(&mut headers, input("/headers-methods", "alice"), timeout)
        .unwrap_or_else(|error| panic!("{error}; {}", headers.diagnostics()));
    assert_eq!(
        serde_json::from_str::<Value>(&headers_output.body).unwrap(),
        json!({
            "get": true, "patch": true, "post": true, "getBody": true, "header": true,
            "emptyName": true, "spaceName": true, "nonAscii": true, "cr": true, "lf": true,
            "nul": true, "signal": true, "cloneAborted": true, "contentType": true, "copied": true })
    );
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
            "/params?tag=caf%C3%A9&tag=a+b",
            vec![vec![b'x'; 3 << 20]],
            json!({"size": 3 << 20, "tags": ["café", "a b"], "updated": "updated"}),
        ),
        (
            "/body?mode=json",
            vec![br#"{"a":1}"#.to_vec()],
            json!({"json": true, "bodyUsed": true, "after": true, "locked": false}),
        ),
        ("/body?mode=twice", vec![br#"{"a":1}"#.to_vec()], json!({"twice": true})),
        ("/body?mode=cloneUsed", vec![br#"{"a":1}"#.to_vec()], json!({"cloneUsed": true})),
        ("/body?mode=text", vec![b"caf\xc3".to_vec(), b"\xa9".to_vec()], json!({"text": true})),
        ("/body?mode=stream", vec![b"caf\xc3".to_vec(), b"\xa9".to_vec()], json!({"stream": true})),
        ("/body?mode=from", vec![b"caf\xc3".to_vec(), b"\xa9".to_vec()], json!({"from": true})),
        ("/body?mode=clone", vec![b"caf\xc3".to_vec(), b"\xa9".to_vec()], json!({"clone": true})),
    ];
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
            )
            .unwrap_or_else(|error| panic!("{path}: {error}; {}", bodies.diagnostics()));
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
    let names = ["orders", "customers", "inventory", "shipments", "invoices", "returns"];
    let started = std::time::Instant::now();
    let first = worker(&bundle, Duration::from_secs(5));
    eprintln!("Preparation, compilation and spawn: {:?}", started.elapsed());
    measure_latency(first, &names[..1], 50, 500);

    // Independent inodes exercise the component cache without varying handler work.
    for name in &names[1..] {
        for ext in ["mjs", "cwasm"] {
            fs::copy(bundle.path().join(format!("orders.{ext}")), bundle.path().join(format!("{name}.{ext}"))).unwrap();
        }
    }
    measure_latency(worker(&bundle, Duration::from_secs(5)), &names, 6, 120);
}

fn measure_latency(mut worker: Worker, names: &[&str], warmup: usize, count: usize) {
    let timeout = Duration::from_secs(5);
    let rows = Value::Array((0..20).map(|id| json!({"id": id, "label": format!("row {id}")})).collect());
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
                .invoke_with(names[i % names.len()], request, &Budget::new(timeout), &mut |op, args| {
                    assert_eq!(op, "action");
                    assert_eq!(args["name"], "list");
                    if method == "POST" {
                        assert_eq!(args["input"]["page"], 1);
                    }
                    Ok(rows.clone())
                })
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
    eprintln!("Component loads: {}", worker.diagnostics().matches("konae-functions-runner-wasm: loaded ").count());
}
