//! Cases that hold for every runner. The file that includes this one starts the workers.
use super::{Bundle, fixtures, input, invoke, try_worker_with_limits, worker, worker_with_limits};
use konae_functions_executor::{Budget, Worker, protocol::{Input, WorkerLimits}};
use serde_json::{Value, json};
use std::{fs, time::Duration};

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
    assert!([".js:", " (orders.mjs:"].iter().any(|frame| detail.contains(frame)), "{detail}");
    assert!(!detail.contains("/Users/"), "{detail}");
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
        assert_eq!(body, json!({ "count": 1, "actor": actor, "actionCall": "function", "hasData": false, "hasGenericCall": false }));
        assert_eq!(worker.pid(), Some(pid));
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
        let reply = worker.invoke_with(
            "orders",
            input("/", actor),
            &Budget::new(timeout),
            &mut |op, args| {
                assert_eq!(op, "action");
                calls += 1;
                let value = json!([actor, "é", 42]);
                if calls == 1 {
                    assert_eq!(args, json!({"name":"first", "input":{"actor":actor}}));
                    return Ok(value);
                }
                assert_eq!(args, json!({"name":"second", "input":{"first":value}}));
                if actor == "dave" {
                    Err("forbidden".into())
                } else {
                    Ok(value)
                }
            },
        );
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
    let first: Value = serde_json::from_str(&invoke(&mut worker, input("/", "alice"), Duration::from_secs(5)).unwrap().body).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    let second: Value = serde_json::from_str(
        &invoke(&mut worker, input("/", "alice"), Duration::from_secs(5)).unwrap().body).unwrap();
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
    let buffered: Value = serde_json::from_str(&invoke(&mut worker, input("/buffered", "alice"), timeout).unwrap().body).unwrap();
    assert_eq!(buffered["original"], "é");
    assert_eq!(buffered["copy"], "é");
    assert_eq!(buffered["originalStatus"], 201);
    assert_eq!(buffered["copyStatus"], 201);
    assert_eq!(buffered["originalHeader"], Value::Null);
    assert_eq!(buffered["copyHeader"], "yes");

    let streamed: Value = serde_json::from_str(&invoke(&mut worker, input("/stream", "alice"), timeout).unwrap().body).unwrap();
    assert_eq!(streamed, json!({"left": "AB", "right": "AB"}));
    assert_eq!(invoke(&mut worker, input("/used", "alice"), timeout).unwrap().body, "TypeError");
    let globals: Value = serde_json::from_str(&invoke(&mut worker, input("/globals", "alice"), timeout).unwrap().body).unwrap();
    assert_eq!(globals["order"], json!(["sync", "micro"]));
    assert_eq!(globals["structuredClone"], "function");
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
    for (path, expected) in [
        ("/overridden", "overridden"),
        ("/exposed", "observed"),
        ("/buffered", "á🌎"),
    ] {
        let response = invoke(&mut worker, input(path, "alice"), timeout).unwrap();
        assert_eq!(response.body, expected, "{path}");
    }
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

    let crypto: Value = serde_json::from_str(&invoke(&mut worker, input("/crypto", "alice"), timeout).unwrap().body).unwrap();
    assert_eq!(crypto["digest"], "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(crypto["verified"], true);
    assert_eq!(crypto["key"], true);
    assert_eq!(crypto["random"].as_array().unwrap().len(), 16);
    assert_eq!(crypto["uuid"].as_str().unwrap().len(), 36);
    let crypto_next: Value = serde_json::from_str(&invoke(&mut worker, input("/crypto", "alice"), timeout).unwrap().body).unwrap();
    assert_ne!(crypto["random"], crypto_next["random"]);

    let timer: Value = serde_json::from_str(&invoke(&mut worker, input("/timer", "alice"), timeout).unwrap().body).unwrap();
    assert!(timer["elapsed"].as_f64().unwrap() >= 20.0);
    assert!(timer["wallElapsed"].as_f64().unwrap() >= 20.0);
    assert_eq!(
        serde_json::from_str::<Value>(&invoke(&mut worker, input("/interval", "alice"), timeout).unwrap().body).unwrap()["count"], 3);
    let pending = invoke(&mut worker, input("/pending", "alice"), Duration::from_millis(50)).unwrap_err();
    assert_eq!(konae_functions_executor::error_code(&pending), "deadline_exceeded");
    assert_eq!(invoke(&mut worker, input("/retire", "alice"), timeout).unwrap().body, "retired");
    let after: Value = serde_json::from_str(&invoke(&mut worker, input("/after", "alice"), timeout).unwrap().body).unwrap();
    assert_eq!(after, json!({"timer": "function", "retired": false, "intervalRetired": false}));
}

#[test]
fn request_webcrypto_imports_fixture_jwks_and_verifies_signatures() {
    let keys: Value = serde_json::from_str(&fs::read_to_string("../../spikes/node-compat/test-jwks.json").unwrap()).unwrap();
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
        json!({ "ES256": {"nativeKeys": true, "verified": true}, "RS256": {"nativeKeys": true, "verified": true}, }));
}

#[test]
fn no_instance_outlives_its_request() {
    let bundle = Bundle::new(&fixtures::holds_memory("new Uint8Array(32 << 20).fill(7)"));
    let mut worker = worker(&bundle, Duration::from_secs(5));
    let pid = worker.pid().unwrap();
    let body = |worker: &mut Worker, path| { invoke(worker, input(path, "alice"), Duration::from_secs(5)).unwrap().body };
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
    let output = invoke(
        &mut local_worker,
        input("/", "alice"),
        Duration::from_secs(2),
).unwrap_or_else(|error| panic!("{error}; {}", local_worker.diagnostics()));
    assert_eq!(output.body, "[]");
}

#[test]
fn executor_refuses_a_worker_over_its_resident_memory_budget() {
    let bundle = Bundle::new("export function handle() { return new Response('ok'); }");
    let timeout = Duration::from_secs(5);
    let limits = WorkerLimits { heap_bytes: 1024 * 1024, rss_bytes: 1024 * 1024,..WorkerLimits::default() };
    let error = try_worker_with_limits(&bundle, timeout, limits)
.and_then(|mut worker| invoke(&mut worker, input("/", "alice"), timeout)).unwrap_err();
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
    let split = invoke(&mut worker, input("/split", ""), timeout).unwrap_or_else(|error| panic!("{error}; {}", worker.diagnostics()));
    assert_eq!(split.body, "🦊");
    let bom = invoke(&mut worker, input("/bom", ""), timeout).unwrap();
    assert_eq!(bom.body, "ok");
    let framing = invoke(&mut worker, input("/framing", ""), timeout).unwrap();
    assert_eq!(
        framing.headers,
        vec![ ("content-length".into(), "1".into()), ("content-type".into(), "text/plain;charset=UTF-8".into()), ]);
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
    let limits = WorkerLimits { response_bytes: 1024 * 1024,..WorkerLimits::default() };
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

#[test]
fn body_chunks_keep_their_bytes_under_the_default_heap() {
    use konae_functions_executor::{RequestBody, RequestBodyChunk};
    use std::sync::{ Arc, Mutex, atomic::{AtomicBool, Ordering}, };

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
    let request = Input { method: "POST".into(),..input("/", "") };
    let result = worker
        .invoke_with_body(
            "orders",
            request,
            body.clone(),
            &Budget::new(timeout),
            &mut |_, _| Err("forbidden".into()),
        )
        .unwrap_or_else(|error| {
            panic!(
                "After {} bytes: {error:#}, detail={:?}",
                body.0.lock().unwrap(),
                konae_functions_executor::error_detail(&error)) });
    assert_eq!(
        serde_json::from_str::<Value>(&result.body).unwrap(),
        json!({
            "total": LENGTH,
            "first": 0,
            "last": (LENGTH - 1) / 65536 % 256,
            "checksum": (0..LENGTH).fold(0u32, |sum, index| sum.wrapping_add(((index / 65536) % 256) as u32)) }));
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
    let output = invoke(
        &mut local_worker,
        input("/", "alice"),
        Duration::from_secs(2),
).unwrap_or_else(|error| panic!("{error}; {}", local_worker.diagnostics()));
    assert_eq!(
        serde_json::from_str::<Value>(&output.body).unwrap(),
        json!({
            "name": "Madrid 🦊", "filename": "binary.bin", "type": "application/octet-stream",
            "binary": [0, 255], "aborted": true, "utf8": "🇪🇸" }));
    let output = invoke(
        &mut local_worker,
        input("/raw", "alice"),
        Duration::from_secs(2),
).unwrap_or_else(|error| panic!("{error}; {}", local_worker.diagnostics()));
    assert_eq!(
        serde_json::from_str::<Value>(&output.body).unwrap(),
        json!({"name": "Madrid 🦊", "filename": "binary.bin", "type": "application/octet-stream", "binary": [0, 255]}));
}
