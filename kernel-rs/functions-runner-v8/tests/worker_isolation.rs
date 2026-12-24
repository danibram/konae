//! The V8 runner answers the cases of both other runners, and shows that no channel crosses a frozen realm.
use konae_functions_executor::{
    Budget, MemoryPolicy, Output, Worker,
    protocol::{EngineKind, Input, WorkerLimits},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::Duration};

const RUNNER: &str = env!("CARGO_BIN_EXE_konae-functions-runner-v8");
const ENGINE: EngineKind = EngineKind::V8;

#[path = "../../functions-runner/tests/cases/mod.rs"]
mod v8_cases;
#[path = "../../functions-runner-wasm/tests/cases/mod.rs"]
mod cases;
#[path = "../../functions-runner/tests/fixtures/worker.rs"]
mod fixtures;

struct Bundle(BTreeMap<String, String>);

impl Bundle {
    fn new(source: &str) -> Self {
        Self(BTreeMap::from([("orders".into(), source.into())]))
    }
}

fn worker(bundle: &Bundle, timeout: Duration) -> Worker {
    worker_with_limits(bundle, timeout, WorkerLimits::default())
}

fn worker_with_limits(bundle: &Bundle, timeout: Duration, limits: WorkerLimits) -> Worker {
    try_worker_with_limits(bundle, timeout, limits).unwrap_or_else(|error| panic!("{error:#}"))
}

fn try_worker_with_limits(bundle: &Bundle, timeout: Duration, limits: WorkerLimits) -> anyhow::Result<Worker> {
    let policy = MemoryPolicy::DevelopmentPolling;
    Worker::spawn_with_expected_engine(Path::new(RUNNER), &bundle.0, &Budget::new(timeout), limits, policy, ENGINE)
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

fn invoke(worker: &mut Worker, request: Input, timeout: Duration) -> anyhow::Result<Output> {
    worker.invoke_with("orders", request, &Budget::new(timeout), &mut |_, _| Err("forbidden".into()))
}

fn json(worker: &mut Worker, path: &str) -> Value {
    let reply = invoke(worker, input(path, "alice"), Duration::from_secs(5))
        .unwrap_or_else(|error| panic!("{path}: {error:#}; {:?}", konae_functions_executor::error_detail(&error)));
    serde_json::from_str(&reply.body).unwrap_or_else(|_| panic!("{path}: {}", reply.body))
}

/// Each channel stores the request's secret where the next request would look for it. `/write` also reads
/// every channel back, which shows that a request can see what it stored itself.
const CHANNELS: &str = r#"
    let variable;
    const cache = new Map();
    const headers = Headers.prototype;
    const channels = {
      variable: [(s) => { variable = s; }, () => variable],
      map: [(s) => cache.set('s', s), () => cache.get('s')],
      global: [(s) => { globalThis.secret = s; }, () => globalThis.secret],
      replacedGlobal: [(s) => { globalThis.Headers = { s }; }, () => globalThis.Headers.s],
      symbol: [(s) => { globalThis[Symbol.for('secret')] = s; }, () => globalThis[Symbol.for('secret')]],
      evaluated: [(s) => { (0, eval)(`var evaluated = '${s}'`); }, () => globalThis.evaluated],
      match: [(s) => /secret-\d+/.exec(s), () => RegExp.lastMatch || undefined],
      stackLimit: [(s) => { Error.stackTraceLimit = 77; }, () => (Error.stackTraceLimit === 77 ? 77 : undefined)],
      prepareStack: [(s) => { Error.prepareStackTrace = () => s; }, () => { const s = new Error('x').stack; return s.includes('secret') ? s : undefined; }],
      template: [(s) => { tag().secret = s; }, () => tag().secret, 'refused'],
    };
    const tag = () => ((strings) => strings)`a`;
    for (const [name, find] of Object.entries({
      object: () => Object.prototype, array: () => Array.prototype, promise: () => Promise.prototype, map: () => Map.prototype,
      math: () => Math, json: () => JSON, reflect: () => Reflect, intl: () => Intl, date: () => Date, dateProto: () => Date.prototype,
      response: () => Response, responseProto: () => Response.prototype, headersProto: () => headers,
      bodyProto: () => Object.getPrototypeOf(Response.prototype), stream: () => ReadableStream.prototype,
      reader: () => Object.getPrototypeOf(new ReadableStream().getReader()), signal: () => AbortSignal.prototype,
      crypto: () => crypto, subtle: () => crypto.subtle, cryptoProto: () => Object.getPrototypeOf(crypto), url: () => URL.prototype,
      params: () => URLSearchParams.prototype, encoder: () => TextEncoder.prototype, performance: () => Object.getPrototypeOf(performance),
      timer: () => setTimeout, clone: () => structuredClone, fetch: () => fetch,
      typedArray: () => Object.getPrototypeOf(Uint8Array.prototype), arrayIterator: () => Object.getPrototypeOf([].values()),
      generator: () => Object.getPrototypeOf(function* () {}), asyncGenerator: () => Object.getPrototypeOf(async function* () {}).prototype,
      asyncFunction: () => Object.getPrototypeOf(async () => {}), regexp: () => RegExp.prototype,
      segments: () => Object.getPrototypeOf(new Intl.Segmenter().segment('a')), format: () => Intl.NumberFormat.prototype,
      stringIterator: () => Object.getPrototypeOf(''[Symbol.iterator]()), matchAll: () => Object.getPrototypeOf('a'.matchAll(/a/g)),
      helper: () => Object.getPrototypeOf([].values().map((x) => x)), wrapped: () => Object.getPrototypeOf(Iterator.from({ next() {} })),
      descriptor: () => Object.getOwnPropertyDescriptor(Object.prototype, '__proto__').get, blob: () => Blob.prototype,
      disposable: () => (typeof DisposableStack === 'undefined' ? {} : DisposableStack.prototype),
    })) {
      channels[`on ${name}`] = [(s) => { find().secret = s; }, () => Object.hasOwn(find(), 'secret') ? find().secret : undefined, 'refused'];
    }
    const read = () => Object.fromEntries(Object.entries(channels).map(([name, [, look]]) => [name, look()]).filter(([, value]) => value !== undefined));
    export function handle(request) {
      const url = new URL(request.url);
      const only = url.searchParams.get('only');
      const before = read();
      const refused = [];
      if (url.pathname === '/write') for (const [name, [write]] of Object.entries(channels)) {
        if (only && only !== name) continue;
        try { write('secret-42'); } catch (error) { refused.push(name); }
      }
      return Response.json({ before, after: Object.keys(read()), refused, all: Object.keys(channels),
        expected: Object.entries(channels).filter(([, channel]) => channel[2]).map(([name]) => name) });
    }
"#;

#[test]
fn no_channel_carries_a_value_to_the_next_request() {
    let mut worker = worker(&Bundle::new(CHANNELS), Duration::from_secs(5));
    let pid = worker.pid();
    let first = json(&mut worker, "/write");
    assert_eq!(first["before"], json!({}));
    let names = |key: &str| first[key].as_array().unwrap().clone();
    // Each channel either took the secret or refused the change.
    for name in names("all") {
        assert!(names("after").contains(&name) || names("refused").contains(&name), "{name} proves nothing: {first}");
        assert!(!names("refused").contains(&name) || names("expected").contains(&name), "{name} was refused");
    }
    for path in ["/read", "/write", "/read"] {
        assert_eq!(json(&mut worker, path)["before"], json!({}), "{path}");
    }
    assert_eq!(worker.pid(), pid);
}

#[test]
fn the_stream_library_never_calls_a_function_that_an_earlier_request_installed() {
    let source = r#"
        export async function handle(request) {
          const secret = new URL(request.url).searchParams.get('secret');
          if (secret) for (const name of ['queueMicrotask', 'structuredClone', 'setTimeout', 'clearTimeout', 'Request', 'Headers',
            'Blob', 'File', 'FormData', 'ReadableStream', 'AbortController', 'TextEncoder', 'TextDecoder', 'URL', 'URLSearchParams', 'DOMException']) {
            const value = globalThis[name];
            globalThis[name] = value.prototype ? class extends value { static secret = secret; } : (...args) => { globalThis.heard = secret; return value(...args); };
          }
          const read = [];
          for (const options of [{}, { type: 'bytes' }]) {
            const make = () => new ReadableStream({ ...options, start(controller) { controller.enqueue(new Uint8Array([7])); controller.close(); } });
            for (const stream of [make(), ...make().tee()]) for await (const chunk of stream) read.push(chunk[0]);
          }
          const reader = new ReadableStream({ type: 'bytes', pull(controller) { controller.enqueue(new Uint8Array([7])); } }).getReader({ mode: 'byob' });
          read.push((await reader.read(new Uint8Array(1))).value[0]);
          read.push((await new Response(new Blob(['x'])).clone().text()).length);
          const body = await new Request('http://a.test', { method: 'POST', body: new URLSearchParams({ a: 'b' }) }).formData();
          return Response.json({ read, heard: globalThis.heard ?? null, form: body.get('a'), classes: [Request, Blob, ReadableStream].map((made) => made.secret ?? null) });
        }
    "#;
    let mut worker = worker(&Bundle::new(source), Duration::from_secs(5));
    let first = json(&mut worker, "/?secret=42");
    assert_eq!(first["classes"], json!(["42", "42", "42"]));
    let clean = json!({ "read": [7, 7, 7, 7, 7, 7, 7, 1], "heard": null, "form": "b", "classes": [null, null, null] });
    assert_eq!(json(&mut worker, "/"), clean);
}

/// Walks every object that code can reach, through properties, prototypes, getters and instances of each
/// class. It marks each one, and reports the marks that an earlier request left.
const WALK: &str = r#"
    const mark = Symbol.for('mark');
    function* roots(request, context) {
      yield* [globalThis, request, context, () => {}, function () {}, async () => {}, function* () {}, async function* () {}, [], {}, /a/g];
      const found = [];
      const attempt = (make) => { try { found.push(make()); } catch {} };
      for (const name of Object.getOwnPropertyNames(globalThis)) {
        const value = globalThis[name];
        if (typeof value !== 'function' || name === 'eval') continue;
        for (const args of [[], ['a'], ['http://a.test'], [[]], [{}], [() => {}], [1], [{}, {}], [['a'], 'a']]) attempt(() => new value(...args));
      }
      for (const name of Object.getOwnPropertyNames(Intl)) attempt(() => new Intl[name]('en', { type: 'language' }));
      for (const name of Object.getOwnPropertyNames(Intl)) attempt(() => new Intl[name]());
      attempt(() => new Intl.Segmenter().segment('a'));
      attempt(() => new Intl.Segmenter().segment('a')[Symbol.iterator]());
      attempt(() => { let sites; const { prepareStackTrace } = Error; Error.prepareStackTrace = (error, list) => { sites = list; }; new Error('x').stack; Error.prepareStackTrace = prepareStackTrace; return sites; });
      new ReadableStream({ start(controller) { found.push(controller); } });
      attempt(() => new ReadableStream().getReader());
      for (const value of [...found]) for (const name of ['values', 'entries', 'keys', 'matchAll', 'getReader', 'clone', 'tee', Symbol.iterator, Symbol.asyncIterator]) attempt(() => value[name](/a/g));
      attempt(() => ''[Symbol.iterator]());
      attempt(() => 'a'.matchAll(/a/g));
      attempt(() => [1].values().map((item) => item));
      attempt(() => Iterator.from({ next() {} }));
      attempt(() => Promise.withResolvers());
      attempt(() => Proxy.revocable({}, {}));
      found.push(...awaited);
      yield* found;
    }
    const awaited = [];
    export async function handle(request, context) {
      awaited.push(await crypto.subtle.importKey('raw', new Uint8Array(32), { name: 'HMAC', hash: 'SHA-256' }, true, ['sign']));
      await new Promise((next) => new ReadableStream({ type: 'bytes', pull(controller) { awaited.push(controller, controller.byobRequest); next(); } })
        .getReader({ mode: 'byob' }).read(new Uint8Array(1)));
      const own = new Set([handle, mark]);
      const seen = new Map();
      const pending = [];
      const add = (value, path) => {
        if ((typeof value === 'object' && value !== null || typeof value === 'function') && !seen.has(value)) { seen.set(value, path); pending.push(value); }
      };
      let index = 0;
      for (const root of roots(request, context)) add(root, `root${index++}`);
      const left = [];
      let marked = 0;
      while (pending.length) {
        const object = pending.pop();
        const path = seen.get(object);
        let keys;
        try { keys = Reflect.ownKeys(object); add(Object.getPrototypeOf(object), `${path}.__proto__`); } catch { continue; }
        if (Object.hasOwn(object, mark)) left.push(path);
        for (const key of keys) {
          const slot = Object.getOwnPropertyDescriptor(object, key);
          if (!slot || key === mark) continue;
          const name = `${path}.${String(key)}`;
          add(slot.value, name); add(slot.get, `${name}(get)`); add(slot.set, `${name}(set)`);
          if (slot.get) try { add(slot.get.call(object), `${name}()`); } catch {}
        }
        if (seen.size < 20000) for (const [value, from] of [[object, path]]) {
          let up = value;
          try { while ((up = Object.getPrototypeOf(up))) for (const key of Reflect.ownKeys(up)) {
            const slot = Object.getOwnPropertyDescriptor(up, key);
            if (slot?.get && key !== 'stack') try { add(slot.get.call(value), `${from}.${String(key)}()`); } catch {}
          } } catch {}
        }
      }
      for (const object of seen.keys()) try { if (Reflect.defineProperty(object, mark, { value: 1, configurable: true })) marked++; } catch {}
      return Response.json({ seen: seen.size, marked, left });
    }
"#;

#[test]
fn no_reachable_object_keeps_a_mark_for_the_next_request() {
    let mut worker = worker(&Bundle::new(WALK), Duration::from_secs(5));
    let pid = worker.pid();
    for _ in 0..3 {
        let walk = json(&mut worker, "/");
        // The request's own instances take the mark, so an empty list means that they are gone.
        assert!(walk["seen"].as_u64().unwrap() > 1500 && walk["marked"].as_u64().unwrap() > 100, "{walk}");
        assert_eq!(walk["left"], json!([]));
    }
    assert_eq!(worker.pid(), pid);
}

#[test]
fn work_that_outlives_a_request_never_runs_in_the_next_one() {
    let mut worker = worker(&Bundle::new(r#"
        const leave = (secret) => {
            globalThis.heard = [...(globalThis.heard ?? []), secret];
        };
        export async function handle(request) {
            const secret = request.headers.get('x-secret');
            if (secret) {
                setTimeout(leave, 1, secret);
                setInterval(leave, 1, secret);
                (async () => { for (;;) { await new Promise((next) => setTimeout(next, 1)); leave(secret); } })();
                new Promise((next) => setTimeout(next, 1)).then(() => leave(secret));
                AbortSignal.abort().addEventListener('abort', () => leave(secret));
                return new Response('left');
            }
            await new Promise((next) => setTimeout(next, 30));
            return Response.json({ heard: globalThis.heard ?? null });
        }
    "#), Duration::from_secs(5));
    let mut leaves = input("/leave", "");
    leaves.headers.push(("x-secret".into(), "secret-42".into()));
    assert_eq!(invoke(&mut worker, leaves, Duration::from_secs(5)).unwrap().body, "left");
    assert_eq!(json(&mut worker, "/listen"), json!({ "heard": null }));
}

/// Runs `/leave` and then `/listen`, and returns what each one answered with the actions that it called.
fn leave_and_listen(source: &str) -> [(anyhow::Result<Output>, Vec<Value>); 2] {
    let mut worker = worker(&Bundle::new(source), Duration::from_secs(5));
    ["/leave", "/listen"].map(|path| {
        let mut calls = Vec::new();
        let request = input(path, path);
        let answer = worker.invoke_with("orders", request, &Budget::new(Duration::from_secs(5)), &mut |_, args| {
            calls.push(args.clone());
            Ok(Value::Null)
        });
        (answer, calls)
    })
}

#[test]
fn a_failed_request_leaves_no_job_for_the_next_one() {
    let save = "const save = async (context) => { await context.actions.call('first', {}); await context.actions.call('second', {}); };";
    for leave in [
        // The timer throws after it queued more work.
        "setTimeout(() => { save(context); JSON.parse('{'); }, 1); await new Promise(() => {});",
        // Reading the error queues more work.
        "throw Object.defineProperty(new Error('x'), 'stack', { get() { save(context); return 'x'; } });",
        "Promise.reject(new Error('x')); save(context); throw new Error('y');",
    ] {
        let source = format!("{save} export async function handle(request, context) {{
            if (request.url.endsWith('/leave')) {{ {leave} }}
            await new Promise((next) => setTimeout(next, 20));
            return Response.json({{ response: typeof Response }});
        }}");
        let [(left, _), (heard, calls)] = leave_and_listen(&source);
        assert_eq!(konae_functions_executor::error_code(&left.unwrap_err()), "handler_error", "{leave}");
        assert_eq!(calls, Vec::<Value>::new(), "{leave}");
        assert_eq!(heard.unwrap().body, r#"{"response":"function"}"#, "{leave}");
    }
}

#[test]
fn work_after_a_reply_does_not_break_the_next_request() {
    for late in ["crypto.randomUUID()", "Math.random()", "setTimeout(() => {}, 1)", "Date.now()"] {
        let source = format!("const loaded = Date.now(); export async function handle(request) {{
            if (request.url.endsWith('/leave')) (async () => {{ for (let i = 0; i < 40; i++) await null; {late}; }})();
            return Response.json({{ loaded, timer: setTimeout(() => {{}}, 1) }});
        }}");
        let [(left, _), (heard, _)] = leave_and_listen(&source);
        let (left, heard) = (left.unwrap().body, heard.unwrap_or_else(|error| panic!("{late}: {error:#}")).body);
        assert_eq!(left, heard, "{late}");
    }
}

#[test]
fn changes_to_the_global_object_itself_do_not_stay() {
    for change in [
        "Object.setPrototypeOf(globalThis, { heard: 1 })",
        "Object.setPrototypeOf(globalThis, new Proxy({}, { has: () => true, get: () => 1 }))",
        "Object.defineProperty(globalThis, 'fetch', { writable: false })",
        "Object.defineProperty(globalThis, 'heard', { value: 1, configurable: false })",
    ] {
        let source = format!("export function handle(request) {{
            const heard = [typeof heardByName(), globalThis.heard, Object.getOwnPropertyDescriptor(globalThis, 'fetch').writable];
            if (request.url.endsWith('/leave')) {change};
            return Response.json(heard);
        }}
        const heardByName = () => {{ try {{ return heard; }} catch {{ return undefined; }} }};");
        let [(left, _), (heard, _)] = leave_and_listen(&source);
        assert_eq!(left.unwrap().body, r#"["undefined",null,true]"#, "{change}");
        assert_eq!(heard.unwrap().body, r#"["undefined",null,true]"#, "{change}");
    }
}

#[test]
fn a_module_keeps_its_meaning() {
    for (source, expected) in [
        ("const c = await (async () => ({ a: 1 }))(); export const handle = () => Response.json(c);", json!({ "a": 1 })),
        ("const c = []; for await (const v of [1, 2]) c.push(v); export const handle = () => Response.json(c);", json!([1, 2])),
        ("export const handle = () => Response.json(1);\nexport default function () {}\n(() => {})();", json!(1)),
        ("export const handle = () => Response.json(1);\nexport default class {}\n(() => {})();", json!(1)),
        ("const run = () => Response.json(1);\nlet a = run\nexport { a as handle }\n(() => {})();", json!(1)),
        ("const page = '<!-- a -->'; export const handle = () => Response.json(page);", json!("<!-- a -->")),
        // Jobs of the top-level code run before the handler, which can also be one of their results.
        ("let c; (async () => { c = await { a: 1 }; })(); export const handle = () => Response.json(c ?? 'missing');", json!({ "a": 1 })),
        ("let handle; export { handle }; Promise.resolve().then(() => { handle = () => Response.json(1); });", json!(1)),
        ("const seen = typeof arguments; export const handle = () => Response.json(seen);", json!("undefined")),
        ("export const handle = () => Response.json(typeof this);", json!("undefined")),
    ] {
        let mut worker = worker(&Bundle::new(source), Duration::from_secs(5));
        for _ in 0..2 {
            assert_eq!(json(&mut worker, "/"), expected, "{source}");
        }
    }
    // A script reads `<!--` as a comment, which could hide the end of the function around the module. V8 refuses it in modules.
    let mut worker = worker(&Bundle::new("const r = 1<!--2;\nexport const handle = () => Response.json(r);"), Duration::from_secs(5));
    assert!(invoke(&mut worker, input("/", "alice"), Duration::from_secs(5)).is_err());
}

/// A shared realm keeps the variables at the top of the guest code, so this lists every one that something changes.
#[test]
fn the_realm_has_no_variable_that_a_request_can_change_unnoticed() {
    let source = include_str!(concat!(env!("OUT_DIR"), "/realm.js"));
    let allocator = oxc_allocator::Allocator::default();
    let parsed = oxc_parser::Parser::new(&allocator, source, oxc_span::SourceType::cjs()).parse();
    let semantic = oxc_semantic::SemanticBuilder::new().build(&parsed.program).semantic;
    let scoping = semantic.scoping();
    let realm = scoping.scope_descendants_from_root().nth(1).unwrap();
    let mut changing: Vec<_> = scoping.iter_bindings_in(realm).filter(|&symbol| scoping.symbol_is_mutated(symbol)).map(|symbol| scoping.symbol_name(symbol)).collect();
    changing.sort_unstable();
    let set_before_the_first_request = ["A", "Be", "He", "Ve", "attach", "bindings", "bufferedResponse2", "k", "queue", "v", "ze"];
    let set_when_a_request_starts = ["bufferedResponse", "requestFromHost", "requestGeneration"];
    let reset_after_a_request = ["handlingRequest", "initializationEffect", "lastTimer", "randomState", "running"];
    let mut known = [&set_before_the_first_request[..], &set_when_a_request_starts, &reset_after_a_request].concat();
    known.sort_unstable();
    assert_eq!(changing, known);
}

#[test]
fn encoded_text_counts_against_the_memory_of_the_request() {
    let source = "export function handle(request) {
        const kept = [], text = 'x'.repeat(4 << 20);
        if (request.url.endsWith('/leave')) for (let i = 0; i < 40; i++) kept.push(new TextEncoder().encode(text));
        return Response.json(kept.length);
    }";
    let mut worker = worker(&Bundle::new(source), Duration::from_secs(5));
    assert!(invoke(&mut worker, input("/leave", "alice"), Duration::from_secs(5)).is_err());
}

#[test]
fn a_script_that_ignores_the_memory_limit_ends_the_worker() {
    let mut worker = worker(&Bundle::new("export function handle() { const keep = []; for (;;) keep.push(new Array(1000)); }"), Duration::from_secs(5));
    let error = invoke(&mut worker, input("/", "alice"), Duration::from_secs(5)).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&error), "worker_memory_limit");
}

/// The request reaches the memory limit around the time that the supervisor cancels it.
#[test]
fn a_worker_that_ends_while_it_is_cancelled_is_not_used_again() {
    let source = "export function handle(request) { if (request.url.endsWith('/ok')) return Response.json(1);
        const until = performance.now() + Number(request.url.split('=')[1]); while (performance.now() < until) {}
        const keep = []; for (;;) keep.push(new Array(1000)); }";
    let bundle = Bundle::new(source);
    let mut worker = worker(&bundle, Duration::from_secs(5));
    json(&mut worker, "/ok");
    let started = std::time::Instant::now();
    assert!(invoke(&mut worker, input("/grow?at=0", "alice"), Duration::from_secs(5)).is_err());
    let grows = started.elapsed().as_millis() as i64;
    for late in [5, 20, 35, 50, 65, 80] {
        worker = self::worker(&bundle, Duration::from_secs(5));
        json(&mut worker, "/ok");
        let start = 400 + late - grows;
        assert!(invoke(&mut worker, input(&format!("/grow?at={start}"), "alice"), Duration::from_millis(400)).is_err());
        if worker.is_synchronized() {
            assert_eq!(json(&mut worker, "/ok"), json!(1), "{late} ms after the deadline");
        }
    }
}

/// Each request leaves something that V8 frees late or never, and the next one needs a good part of the limit.
#[test]
fn memory_that_a_request_leaves_does_not_fail_the_next_one() {
    let source = "
        class Put extends (function (object) { return object; }) { #kept; constructor(object, kept) { super(object); this.#kept = kept; } }
        const arrays = (mb) => Array.from({ length: mb }, (_, i) => new Array(1 << 17).fill(i + 0.5));
        const leave = {
          symbols() { for (let i = 0; i < 45; i++) Symbol.for(i + 'x'.repeat(1 << 20)).toString(); },
          resizable() { const buffer = new ArrayBuffer(1, { maxByteLength: 200 << 20 }); buffer.resize(200 << 20); new Uint8Array(buffer).fill(1); },
          field() { new Put(Array.prototype, arrays(40)); },
          buffers() { new Uint8Array(50 << 20).fill(1); },
        };
        export function handle(request) {
          const { pathname } = new URL(request.url);
          if (pathname === '/work') return Response.json(arrays(20).length);
          if (pathname === '/throw') { new Uint8Array(20 << 20); throw new Error('order 7 not found'); }
          leave[pathname.slice(1)]();
          return Response.json(null);
        }";
    let bundle = Bundle::new(source);
    for name in ["symbols", "resizable", "field", "buffers"] {
        let mut worker = worker(&bundle, Duration::from_secs(5));
        let pid = worker.pid();
        for _ in 0..2 {
            json(&mut worker, &format!("/{name}"));
            assert_eq!(json(&mut worker, "/work"), json!(20), "{name}");
            json(&mut worker, &format!("/{name}"));
            let error = invoke(&mut worker, input("/throw", "bob"), Duration::from_secs(5)).unwrap_err();
            assert_eq!(konae_functions_executor::error_code(&error), "handler_error", "{name}");
        }
        assert_eq!(worker.pid(), pid, "{name}");
    }
}

#[test]
fn source_that_nests_too_deep_fails_only_its_own_requests() {
    let bundles = Bundle(BTreeMap::from([
        ("deep".into(), format!("const value = {}1{}; export const handle = () => Response.json(value);", "(".repeat(20_000), ")".repeat(20_000))),
        ("orders".into(), "export const handle = () => Response.json(1);".into()),
    ]));
    let mut worker = worker(&bundles, Duration::from_secs(5));
    let pid = worker.pid();
    let _ = worker.invoke_with("deep", input("/", "alice"), &Budget::new(Duration::from_secs(5)), &mut |_, _| Err("forbidden".into()));
    assert_eq!(json(&mut worker, "/"), json!(1));
    assert_eq!(worker.pid(), pid);
}

#[test]
fn a_loop_after_a_long_action_can_be_cancelled() {
    let source = "export async function handle(request, context) { if (request.url.endsWith('/ok')) return Response.json(1);
        await context.actions.call('slow', {}); for (;;) {} }";
    let mut worker = worker(&Bundle::new(source), Duration::from_secs(5));
    let pid = worker.pid();
    let request = input("/", "alice");
    let error = worker.invoke_with("orders", request, &Budget::new(Duration::from_millis(1500)), &mut |_, _| {
        std::thread::sleep(Duration::from_millis(900));
        Ok(Value::Null)
    }).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&error), "deadline_exceeded");
    assert_eq!(json(&mut worker, "/ok"), json!(1));
    assert_eq!(worker.pid(), pid, "the worker had to be replaced");
}

#[test]
fn timer_delays_are_32_bit_integers() {
    let source = "export async function handle() { for (const delay of [Number.MAX_VALUE, Infinity, NaN, -1, 2 ** 32 + 1, '1']) \
        await new Promise((next) => setTimeout(next, delay)); return Response.json(1); }";
    assert_eq!(json(&mut worker(&Bundle::new(source), Duration::from_secs(5)), "/"), json!(1));
}

#[test]
fn a_bundle_that_changes_built_in_objects_runs_and_keeps_its_requests_apart() {
    for source in [
        // The change happens at the top level, where a library would install a polyfill.
        "Array.prototype.second = function () { return this[1]; }; let count = 0;
         export function handle() { Array.prototype.count = (Array.prototype.count ?? 0) + 1; return Response.json([[1, 2].second(), ++count, [].count]); }",
        "try { Object.defineProperty(Array.prototype, 'second', { value() { return this[1]; } }); } catch {} let count = 0;
         export function handle() { return Response.json([[1, 2].second(), ++count, 1]); }",
        "Promise.resolve().then(() => { Array.prototype.second = function () { return this[1]; }; }); let count = 0;
         export function handle() { return Response.json([[1, 2].second(), ++count, 1]); }",
        "Object.setPrototypeOf(Map.prototype, { second() { return 2; } }); let count = 0;
         export function handle() { return Response.json([new Map().second(), ++count, 1]); }",
        // The change happens in the handler, before it calls an action.
        "let count = 0; export async function handle() { await null; Array.prototype.second = function () { return this[1]; };
         Array.prototype.count = (Array.prototype.count ?? 0) + 1; return Response.json([[1, 2].second(), ++count, [].count]); }",
    ] {
        let mut worker = worker(&Bundle::new(source), Duration::from_secs(5));
        for _ in 0..3 {
            assert_eq!(json(&mut worker, "/"), json!([2, 1, 1]), "{source}");
        }
    }
}

/// `get-intrinsic` finds built-in objects this way, and packages such as `call-bound` and `object-inspect` use it.
#[test]
fn libraries_that_read_descriptors_find_the_built_in_methods() {
    let source = "
        const intrinsic = (object, key) => {
          const slot = Object.getOwnPropertyDescriptor(object, key);
          return 'get' in slot && !('originalValue' in slot.get) ? slot.get : object[key];
        };
        const list = [1];
        const own = Object.freeze({});
        let refused = false;
        try { own.toString = () => 'changed'; } catch (error) { refused = error instanceof TypeError; }
        export function handle() {
          intrinsic(Array.prototype, 'push').call(list, 2);
          return Response.json([list, intrinsic(Object.prototype, 'toString').call(new Date(0)), refused]);
        }";
    assert_eq!(json(&mut worker(&Bundle::new(source), Duration::from_secs(5)), "/"), json!([[1, 2], "[object Date]", true]));
}

#[test]
fn an_action_never_runs_twice_when_a_later_change_is_refused() {
    if std::env::var("KONAE_FUNCTIONS_V8_REALM").as_deref() != Ok("frozen") {
        return; // Only a frozen realm refuses the change.
    }
    let source = "export async function handle(request, context) { await context.actions.call('write', {}); Array.prototype.late = 1; return new Response('ok'); }";
    let mut worker = worker(&Bundle::new(source), Duration::from_secs(5));
    let mut calls = 0;
    let mut run = |worker: &mut Worker| {
        calls = 0;
        let reply = worker.invoke_with("orders", input("/", "alice"), &Budget::new(Duration::from_secs(5)), &mut |_, _| {
            calls += 1;
            Ok(Value::Null)
        });
        (reply, calls)
    };
    let (reply, calls) = run(&mut worker);
    let error = reply.unwrap_err();
    assert_eq!(calls, 1);
    assert_eq!(konae_functions_executor::error_code(&error), "handler_error");
    assert!(konae_functions_executor::error_detail(&error).unwrap().contains("late"));
    // The worker has learned that this bundle needs a realm of its own.
    let (reply, calls) = run(&mut worker);
    assert_eq!((reply.unwrap().body.as_str(), calls), ("ok", 1));
}

#[test]
fn ordinary_code_can_shadow_what_it_inherits() {
    let source = r#"
        function Old() {}
        Old.prototype = Object.create(Array.prototype);
        Old.prototype.constructor = Old;
        Old.prototype.push = () => 'pushed';
        Old.toString = () => 'old';
        class Failure extends Error { constructor(message) { super(message); this.name = 'Failure'; this.message += '!'; } }
        const plain = {}; plain.toString = () => 'plain'; plain.hasOwnProperty = 1; plain.valueOf = () => 7;
        const list = []; list.push = () => 'mine'; list.concat = 2;
        export function handle() {
          Error.stackTraceLimit = 1;
          return Response.json([new Old().push(), `${Old}`, String(new Failure('no')), `${plain}`, plain + 1, list.push(), Object.keys(plain)]);
        }
    "#;
    let mut worker = worker(&Bundle::new(source), Duration::from_secs(5));
    let expected = json!(["pushed", "old", "Failure: no!", "plain", 8, "mine", ["toString", "hasOwnProperty", "valueOf"]]);
    assert_eq!(json(&mut worker, "/"), expected);
}

#[test]
fn a_global_that_cannot_be_restored_costs_a_new_realm() {
    let source = r#"
        export function handle(request) {
          const found = [globalThis.kept ?? null, Object.isExtensible(globalThis), typeof globalThis.extra];
          const path = new URL(request.url).pathname;
          if (path === '/kept') Object.defineProperty(globalThis, 'kept', { value: 'secret' });
          if (path === '/sealed') { globalThis.extra = 1; Object.preventExtensions(globalThis); }
          return Response.json(found);
        }
    "#;
    let mut worker = worker(&Bundle::new(source), Duration::from_secs(5));
    for path in ["/kept", "/sealed", "/", "/"] {
        assert_eq!(json(&mut worker, path), json!([null, true, "undefined"]), "{path}");
    }
}

#[test]
fn urls_follow_the_standard() {
    let source = r#"
        const parts = (url) => [url.href, url.origin, url.protocol, url.username, url.password, url.host, url.hostname, url.port, url.pathname, url.search, url.hash];
        export function handle() {
          const url = new URL('../b?x=1&y=a%20b+c#h', 'https://me:pw@Example.com:8443/a/c/d');
          const first = parts(url);
          url.searchParams.append('ñ', '&=');
          url.searchParams.delete('x');
          const second = url.href;
          url.port = ''; url.hash = ''; url.host = 'other.test:81'; url.pathname = 'p q'; url.search = '?z=1';
          let refused; try { new URL('nope'); } catch (error) { refused = error.name; }
          return Response.json({ first, second, third: [url.href, url.searchParams.get('z'), url.searchParams.size], refused, blob: new URL('data:a,b').origin,
            params: new URLSearchParams([['a', '1'], ['b', '~!']]).toString(), plus: new URLSearchParams('q=a+b%2B').get('q'), can: URL.canParse('/x') });
        }
    "#;
    let mut worker = worker(&Bundle::new(source), Duration::from_secs(5));
    assert_eq!(json(&mut worker, "/"), json!({
        "first": ["https://me:pw@example.com:8443/a/b?x=1&y=a%20b+c#h", "https://example.com:8443", "https:", "me", "pw", "example.com:8443",
            "example.com", "8443", "/a/b", "?x=1&y=a%20b+c", "#h"],
        "second": "https://me:pw@example.com:8443/a/b?y=a+b+c&%C3%B1=%26%3D#h",
        "third": ["https://me:pw@other.test:81/p%20q?z=1", "1", 1],
        "refused": "TypeError", "blob": "null", "params": "a=1&b=%7E%21", "plus": "a b+", "can": false,
    }));
}
