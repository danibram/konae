//! CPU per request of one V8 worker, with a fresh context per request restored from a snapshot
//! taken after the app module ran, or with one reused context.
use std::{cell::RefCell, time::Instant};

const ORIGIN: &str = "http://app.localhost/api/records/public";

thread_local! {
    static ROWS: String = serde_json::json!({"Ok": (0..20).map(|n| serde_json::json!({
        "id": format!("seed-{n:04}"), "value": format!("app0-00-{n:04}-{}", "a".repeat(96)),
    })).collect::<Vec<_>>()}).to_string();
    static BODY: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn action(scope: &mut v8::PinScope, _args: v8::FunctionCallbackArguments, mut out: v8::ReturnValue) {
    ROWS.with(|rows| out.set(v8::String::new(scope, rows).unwrap().into()));
}
fn chunk(_scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut out: v8::ReturnValue) {
    let view = v8::Local::<v8::Uint8Array>::try_from(args.get(0)).unwrap();
    BODY.with_borrow_mut(|body| {
        let start = body.len();
        body.resize(start + view.byte_length(), 0);
        view.copy_contents(&mut body[start..]);
    });
    out.set_bool(true);
}
fn fail(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, _: v8::ReturnValue) {
    eprintln!("fail {} {}", args.get(0).to_rust_string_lossy(scope), args.get(1).to_rust_string_lossy(scope));
}
fn encode(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut out: v8::ReturnValue) {
    let bytes = args.get(0).to_rust_string_lossy(scope).into_bytes();
    let length = bytes.len();
    let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
    let buffer = v8::ArrayBuffer::with_backing_store(scope, &store);
    out.set(v8::Uint8Array::new(scope, buffer, 0, length).unwrap().into());
}
fn decode(scope: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut out: v8::ReturnValue) {
    let view = v8::Local::<v8::Uint8Array>::try_from(args.get(0)).unwrap();
    let mut bytes = vec![0; view.byte_length()];
    view.copy_contents(&mut bytes);
    out.set(v8::String::new_from_utf8(scope, &bytes, v8::NewStringType::Normal).unwrap().into());
}
fn href(_: &mut v8::PinScope, args: v8::FunctionCallbackArguments, mut out: v8::ReturnValue) {
    out.set(args.get(0));
}

fn references() -> Vec<v8::ExternalReference> {
    use v8::MapFnTo;
    vec![
        v8::ExternalReference { function: action.map_fn_to() },
        v8::ExternalReference { function: chunk.map_fn_to() },
        v8::ExternalReference { function: fail.map_fn_to() },
        v8::ExternalReference { function: encode.map_fn_to() },
        v8::ExternalReference { function: decode.map_fn_to() },
        v8::ExternalReference { function: href.map_fn_to() },
    ]
}

fn snapshot(source: &str, keep: bool) -> v8::StartupData {
    let mut isolate = v8::Isolate::snapshot_creator(Some(references().into()), None);
    {
        v8::scope!(let scope, &mut isolate);
        let empty = v8::Context::new(scope, Default::default());
        scope.set_default_context(empty);
        let context = v8::Context::new(scope, Default::default());
        {
            let scope = &mut v8::ContextScope::new(scope, context);
            let host = v8::Object::new(scope);
            macro_rules! install { ($($name:ident),*) => {$(
                let key = v8::String::new(scope, stringify!($name)).unwrap();
                let function = v8::Function::new(scope, $name).unwrap();
                host.set(scope, key.into(), function.into());
            )*} }
            install!(action, chunk, fail, encode, decode, href);
            let key = v8::String::new(scope, "__host").unwrap();
            context.global(scope).set(scope, key.into(), host.into());
            let code = v8::String::new(scope, source).unwrap();
            let script = v8::Script::compile(scope, code, None).unwrap();
            script.run(scope).expect("the app module failed");
            scope.perform_microtask_checkpoint();
        }
        assert_eq!(scope.add_context(context), 0);
    }
    let handling = if keep { v8::FunctionCodeHandling::Keep } else { v8::FunctionCodeHandling::Clear };
    isolate.create_blob(handling).unwrap()
}

fn request(scope: &mut v8::PinScope, path: &str) -> u16 {
    BODY.with_borrow_mut(Vec::clear);
    let input = format!(r#"{{"url":"{path}","method":"GET","headers":[["accept","application/json"]],"actor":"","operations":[]}}"#);
    let key = v8::String::new(scope, "__invoke").unwrap();
    let global = scope.get_current_context().global(scope);
    let invoke = v8::Local::<v8::Function>::try_from(global.get(scope, key.into()).unwrap()).unwrap();
    let input = v8::String::new(scope, &input).unwrap();
    let promise = invoke.call(scope, global.into(), &[input.into()]).unwrap();
    scope.perform_microtask_checkpoint();
    let promise = v8::Local::<v8::Promise>::try_from(promise).unwrap();
    assert_eq!(promise.state(), v8::PromiseState::Fulfilled);
    let reply = promise.result(scope).to_rust_string_lossy(scope);
    serde_json::from_str::<serde_json::Value>(&reply).unwrap()["status"].as_u64().unwrap() as u16
}

fn harden(scope: &mut v8::PinScope<'_, '_, ()>, context: v8::Local<v8::Context>) {
    let scope = &mut v8::ContextScope::new(scope, context);
    let key = v8::String::new(scope, "__harden").unwrap();
    let global = context.global(scope);
    if let Ok(harden) = v8::Local::<v8::Function>::try_from(global.get(scope, key.into()).unwrap()) {
        v8::tc_scope!(let scope, scope);
        if harden.call(scope, global.into(), &[]).is_none() {
            panic!("{}", scope.stack_trace().unwrap().to_rust_string_lossy(scope));
        }
    }
}

fn cpu(clock: libc::clockid_t) -> f64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(clock, &mut time) };
    time.tv_sec as f64 * 1e6 + time.tv_nsec as f64 / 1e3
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, source, mode, count, flags @ ..] = &args[..] else {
        panic!("usage: v8-context-probe BUNDLE fresh|reuse|create|hello COUNT [V8 FLAGS]")
    };
    let count: usize = count.parse().unwrap();
    let keep = !flags.iter().any(|flag| flag == "clear");
    let flags: Vec<_> = flags.iter().filter(|flag| *flag != "clear").cloned().collect();
    v8::V8::set_flags_from_string(&flags.join(" "));
    let platform = v8::new_default_platform(0, false).make_shared();
    v8::V8::initialize_platform(platform);
    v8::V8::initialize();
    let blob = snapshot(&source.split(',').map(|path| std::fs::read_to_string(path).unwrap()).collect::<Vec<_>>().join("\n;\n"), keep);
    let size = blob.len();
    let expected = ROWS.with(|rows| rows[6..rows.len() - 1].to_owned());

    let started = Instant::now();
    let params = v8::CreateParams::default().heap_limits(0, 64 << 20)
        .external_references(references().into()).snapshot_blob(blob);
    let isolate = &mut v8::Isolate::new(params);
    isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
    let boot = started.elapsed().as_secs_f64() * 1e6;

    if mode == "leaks" {
        v8::scope!(let outer, isolate);
        let context = v8::Context::from_snapshot(outer, 0, Default::default()).unwrap();
        harden(outer, context);
        for _ in 0..2 {
            let scope = &mut v8::ContextScope::new(outer, context);
            request(scope, "http://app.localhost/api/leaks");
            BODY.with_borrow(|body| println!("{}", String::from_utf8_lossy(body)));
        }
        return;
    }

    let mut run = |isolate: &mut v8::OwnedIsolate, n: usize| {
        v8::scope!(let outer, isolate);
        let reused = (mode == "reuse" || mode == "instantiate").then(|| v8::Context::from_snapshot(outer, 0, Default::default()).unwrap());
        if let Some(context) = reused {
            harden(outer, context);
        }
        for _ in 0..n {
            v8::scope!(let scope, outer);
            let context = reused.unwrap_or_else(|| v8::Context::from_snapshot(scope, 0, Default::default()).unwrap());
            let scope = &mut v8::ContextScope::new(scope, context);
            if mode == "create" { continue }
            if mode == "instantiate" {
                let key = v8::String::new(scope, "__instantiate").unwrap();
                let global = context.global(scope);
                let function = v8::Local::<v8::Function>::try_from(global.get(scope, key.into()).unwrap()).unwrap();
                function.call(scope, global.into(), &[]).unwrap();
                continue;
            }
            if mode == "hello" {
                assert_eq!(request(scope, "http://app.localhost/hello"), 200);
                continue;
            }
            assert_eq!(request(scope, ORIGIN), 200);
            BODY.with_borrow(|body| assert_eq!(body, expected.as_bytes()));
        }
        if mode == "fresh" || mode == "reuse" {
            let context = reused.unwrap_or_else(|| v8::Context::from_snapshot(outer, 0, Default::default()).unwrap());
            let scope = &mut v8::ContextScope::new(outer, context);
            request(scope, "http://app.localhost/state");
        }
    };
    run(isolate, count / 5);
    let mut samples = Vec::new();
    for _ in 0..5 {
        let (thread, process, wall) = (cpu(libc::CLOCK_THREAD_CPUTIME_ID), cpu(libc::CLOCK_PROCESS_CPUTIME_ID), Instant::now());
        run(isolate, count / 5);
        let n = (count / 5) as f64;
        samples.push([
            (cpu(libc::CLOCK_THREAD_CPUTIME_ID) - thread) / n,
            (cpu(libc::CLOCK_PROCESS_CPUTIME_ID) - process) / n,
            wall.elapsed().as_secs_f64() * 1e6 / n,
        ]);
    }
    samples.sort_by(|a, b| a[1].total_cmp(&b[1]));
    let [thread, process, wall] = samples[2];
    let state = BODY.with_borrow(|body| String::from_utf8(body.clone()).unwrap());
    let state = if mode == "fresh" || mode == "reuse" { state } else { String::new() };
    println!("{mode:6} {:5} snapshot={:4}KiB boot={boot:6.0}us thread={thread:6.1}us process={process:6.1}us range={:.0}-{:.0} wall={wall:6.1}us {state} {}",
        source.rsplit('/').next().unwrap(), size / 1024, samples[0][1], samples[4][1], flags.join(" "));
}
