use crate::worker::ChildBridge;
use anyhow::{Result, anyhow};
use deno_core::{
    JsRuntime, ModuleLoadOptions, ModuleLoadReferrer, ModuleLoadResponse, ModuleLoader,
    ModuleSpecifier, OpState, ResolutionKind, RuntimeOptions, op2, v8,
};
use deno_error::JsErrorBox;
pub use konae_functions_executor::{Input, Output};
use konae_functions_executor::{
    WorkerError,
    protocol::{BODY_CHUNK_BYTES, Capability, ResourceRequest, WorkerLimits},
    webcrypto,
};
use std::{
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[cfg(test)]
mod startup_snapshot_tests {
    use super::*;

    #[test]
    fn restored_runtime_has_bootstrap_globals_and_runtime_ops() {
        const CHILD: &str = "KONAE_SNAPSHOT_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runtime::startup_snapshot_tests::restored_runtime_has_bootstrap_globals_and_runtime_ops",
                ]).env(CHILD, "1").status().unwrap();
            assert!(status.success());
            return;
        }
        let mut js = JsRuntime::new(RuntimeOptions {
            startup_snapshot: Some(include_bytes!(concat!(
                env!("OUT_DIR"),
                "/startup_snapshot.bin"))), extensions: runtime_extensions(),..Default::default() });
        let state = js
            .execute_script(
                "worker:snapshot-test",
                "(() => { const bootstrap = globalThis.__functions_bootstrap; delete globalThis.__functions_bootstrap; delete globalThis.Deno; delete globalThis.__bootstrap; return JSON.stringify({request: typeof Request, response: typeof Response, deno: typeof Deno, bootstrap: typeof __bootstrap, invoke: typeof bootstrap.invoke, timeout: typeof AbortSignal.timeout, timer: typeof setTimeout, queueMicrotask: typeof queueMicrotask, performance: typeof performance, structuredClone: typeof structuredClone, cryptoKey: typeof CryptoKey, cryptoGetter: typeof Object.getOwnPropertyDescriptor(globalThis, 'crypto').get}); })()",
).unwrap();
        deno_core::scope!(scope, js);
        let value = v8::Local::new(scope, state);
        let text = value.to_rust_string_lossy(scope);
        assert!(text.contains("\"request\":\"function\""));
        assert!(text.contains("\"response\":\"function\""));
        assert!(text.contains("\"deno\":\"undefined\""));
        assert!(text.contains("\"bootstrap\":\"undefined\""));
        assert!(text.contains("\"invoke\":\"function\""));
        assert!(text.contains("\"timeout\":\"function\""));
        assert!(text.contains("\"timer\":\"function\""));
        assert!(text.contains("\"queueMicrotask\":\"function\""));
        assert!(text.contains("\"performance\":\"object\""));
        assert!(text.contains("\"structuredClone\":\"function\""));
        assert!(text.contains("\"cryptoKey\":\"function\""));
        assert!(text.contains("\"cryptoGetter\":\"function\""));
    }
}

#[op2]
#[serde]
fn op_worker_call(
    state: &mut OpState,
    #[serde] capability: Capability,
    #[string] operation: String,
    #[serde] args: serde_json::Value,
) -> Result<serde_json::Value, JsErrorBox> {
    state
        .borrow::<Arc<ChildBridge>>()
        .call(capability, operation, args)
        .map_err(JsErrorBox::generic)
}
#[op2(fast)]
fn op_worker_failure(state: &mut OpState, #[string] code: String) {
    state.borrow::<Arc<ChildBridge>>().record_error(&code);
}
#[op2]
#[serde]
fn op_worker_body_read(
    state: &mut OpState,
    #[serde] capability: Capability,
    #[number] sequence: u64,
    #[number] maximum: usize,
) -> Result<konae_functions_executor::protocol::BodyChunk, JsErrorBox> {
    state
        .borrow::<Arc<ChildBridge>>()
        .read_body(capability, sequence, maximum)
        .map_err(JsErrorBox::generic)
}

#[derive(serde::Serialize)]
struct ResourceChunk {
    bytes: deno_core::ToJsBuffer,
    done: bool,
}

#[op2]
#[serde]
fn op_worker_resource(
    state: &mut OpState,
    #[serde] capability: Capability,
    handle: u32,
    #[number] maximum: usize,
) -> Result<ResourceChunk, JsErrorBox> {
    let request = if maximum == 0 {
        ResourceRequest::Close } else { ResourceRequest::Read { maximum } };
    let chunk = state.borrow::<Arc<ChildBridge>>().resource(capability, handle, request, Vec::new()).map_err(JsErrorBox::generic)?;
    Ok(ResourceChunk { bytes: chunk.bytes.into(), done: chunk.done })
}

#[op2]
fn op_worker_resource_write(
    state: &mut OpState,
    #[serde] capability: Capability,
    handle: u32,
    #[buffer] bytes: &[u8],
) -> Result<(), JsErrorBox> {
    let bridge = state.borrow::<Arc<ChildBridge>>();
    if bytes.is_empty() || bytes.len() > BODY_CHUNK_BYTES {
        bridge.record_error("worker_protocol_error");
        return Err(JsErrorBox::generic("worker_protocol_error"));
    }
    bridge.resource(capability, handle, ResourceRequest::Write, bytes.to_vec()).map_err(JsErrorBox::generic)?;
    Ok(())
}

fn crypto_error(code: webcrypto::CryptoError) -> JsErrorBox {
    JsErrorBox::new(format!("DOMException{code}"), "Web Crypto operation failed.")
}

#[op2]
#[buffer]
fn op_crypto_digest(
    #[string] name: String,
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    webcrypto::digest(&name, data).map_err(crypto_error)
}

#[op2]
#[buffer]
fn op_crypto_random_bytes(length: u32) -> Result<Vec<u8>, JsErrorBox> {
    webcrypto::random_bytes(length).map_err(crypto_error)
}

#[op2]
#[string]
fn op_crypto_import_key(
    state: &mut OpState,
    #[string] options: String,
    #[buffer] bytes: &[u8],
) -> Result<String, JsErrorBox> {
    state
        .borrow_mut::<webcrypto::Keys>()
        .import(&options, bytes.to_vec())
        .map_err(crypto_error)
}

#[op2]
#[buffer]
fn op_crypto_export_key(
    state: &mut OpState,
    id: u32,
    #[string] format: String,
) -> Result<Vec<u8>, JsErrorBox> {
    state
        .borrow::<webcrypto::Keys>()
        .export(id, &format)
        .map_err(crypto_error)
}

#[op2]
#[buffer]
fn op_crypto_sign(
    state: &mut OpState,
    id: u32,
    #[string] algorithm: String,
    #[string] hash: String,
    salt: u32,
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    state
        .borrow::<webcrypto::Keys>()
        .sign(id, &algorithm, &hash, salt, data)
        .map_err(crypto_error)
}

#[op2(fast)]
fn op_crypto_verify(
    state: &mut OpState,
    id: u32,
    #[string] algorithm: String,
    #[string] hash: String,
    salt: u32,
    #[buffer] data: &[u8],
    #[buffer] signature: &[u8],
) -> Result<bool, JsErrorBox> {
    state
        .borrow::<webcrypto::Keys>()
        .verify(id, &algorithm, &hash, salt, data, signature)
        .map_err(crypto_error)
}

#[op2(fast)]
fn op_crypto_clear(state: &mut OpState) {
    state.borrow_mut::<webcrypto::Keys>().clear();
}

deno_core::extension!(
    functions_bridge,
    ops = [
        op_worker_call,
        op_worker_failure,
        op_worker_body_read,
        op_worker_resource,
        op_worker_resource_write,
        op_crypto_digest,
        op_crypto_random_bytes,
        op_crypto_import_key,
        op_crypto_export_key,
        op_crypto_sign,
        op_crypto_verify,
        op_crypto_clear ]);

fn runtime_extensions() -> Vec<deno_core::Extension> {
    vec![
        deno_webidl::deno_webidl::init(),
        deno_web::deno_web::init(Arc::new(deno_web::BlobStore::default()), None, false, Default::default()),
        deno_net::deno_net::init(None, None),
        deno_fetch::deno_fetch::init(Default::default()),
        functions_bridge::init(),
    ]
}

struct RejectUserModules {
    denied: Arc<AtomicBool>,
    entry: ModuleSpecifier,
}

impl ModuleLoader for RejectUserModules {
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        kind: ResolutionKind,
    ) -> std::result::Result<ModuleSpecifier, JsErrorBox> {
        if kind == ResolutionKind::MainModule && referrer == "." && specifier == self.entry.as_str()
        {
            return Ok(self.entry.clone());
        }
        self.denied.store(true, Ordering::SeqCst);
        Err(JsErrorBox::generic("function_import_forbidden"))
    }

    fn load(
        &self,
        _module_specifier: &ModuleSpecifier,
        _maybe_referrer: Option<&ModuleLoadReferrer>,
        _options: ModuleLoadOptions,
    ) -> ModuleLoadResponse {
        self.denied.store(true, Ordering::SeqCst);
        ModuleLoadResponse::Sync(Err(JsErrorBox::generic("function_import_forbidden")))
    }
}

struct RegisteredIsolate {
    js: JsRuntime,
    bridge: Arc<ChildBridge>,
    capability: Capability,
}

impl RegisteredIsolate {
    fn new(mut js: JsRuntime, bridge: Arc<ChildBridge>) -> Self {
        let capability = bridge.register_isolate(js.v8_isolate().thread_safe_handle());
        Self {
            js,
            bridge,
            capability,
        }
    }
}

impl Drop for RegisteredIsolate {
    fn drop(&mut self) {
        self.bridge.unregister_isolate(&self.capability);
    }
}

pub struct Runtime {
    isolate: RegisteredIsolate,
    invoke: v8::Global<v8::Function>,
    cancel: v8::Global<v8::Function>,
    handler: v8::Global<v8::Value>,
    response_bytes: usize,
}
impl Runtime {
    pub async fn new(
        function: &str,
        source: String,
        limits: &WorkerLimits,
        bridge: Arc<ChildBridge>,
    ) -> Result<Self> {
        let extensions = runtime_extensions();
        let specifier =
            deno_core::ModuleSpecifier::parse(&format!("file:///function/{function}.mjs"))?;
        let rejected_import = Arc::new(AtomicBool::new(false));
        let mut isolate = RegisteredIsolate::new(
            JsRuntime::new(RuntimeOptions {
                startup_snapshot: Some(include_bytes!(concat!(
                    env!("OUT_DIR"),
                    "/startup_snapshot.bin"
                ))),
                create_params: Some(v8::CreateParams::default().heap_limits(0, limits.heap_bytes)),
                module_loader: Some(Rc::new(RejectUserModules {
                    denied: rejected_import.clone(),
                    entry: specifier.clone(),
                })),
                extensions,
..Default::default() }), bridge);
        let js = &mut isolate.js;
        js.op_state()
            .borrow_mut()
            .put(deno_permissions::PermissionsContainer::new(
                Arc::new(deno_permissions::RuntimePermissionDescriptorParser::new(
                    sys_traits::impls::RealSys,
                )),
                deno_permissions::Permissions::none_without_prompt(),
            ));
        js.op_state().borrow_mut().put(isolate.bridge.clone());
        js.op_state().borrow_mut().put(webcrypto::Keys::default());
        let bootstrap = js.execute_script(
            "worker:bootstrap-result",
            "(() => { const value = globalThis.__functions_bootstrap; delete globalThis.__functions_bootstrap; delete globalThis.Deno; delete globalThis.__bootstrap; delete globalThis.WebAssembly; return value; })()",
        )?;
        let (invoke, cancel) = {
            deno_core::scope!(scope, js);
            let object = v8::Local::new(scope, bootstrap).to_object(scope).ok_or_else(|| anyhow!("bootstrap_invalid"))?;
            let function = |name: &str| -> Result<v8::Global<v8::Function>> {
                let key = v8::String::new(scope, name).unwrap();
                let value = object.get(scope, key.into()).ok_or_else(|| anyhow!("bootstrap_invalid"))?;
                let callback = v8::Local::<v8::Function>::try_from(value).map_err(|_| anyhow!("bootstrap_invalid"))?;
                Ok(v8::Global::new(scope, callback)) };
            (function("invoke")?, function("cancel")?) };
        let id = match js.load_main_es_module_from_code(&specifier, source).await {
            Ok(id) => id,
            Err(_error) if rejected_import.load(Ordering::SeqCst) => {
                return Err(WorkerError::new("function_import_forbidden").into());
            }
            Err(error) => return Err(error.into()),
        };
        let evaluation = js.mod_evaluate(id);
        js.run_event_loop(Default::default()).await?;
        evaluation.await?;
        if isolate.bridge.error().as_deref() == Some("unsupported_runtime_api") {
            return Err(WorkerError::new("unsupported_runtime_api").into());
        }
        let namespace = js.get_module_namespace(id)?;
        let handler = {
            deno_core::scope!(scope, js);
            let object = v8::Local::new(scope, namespace);
            let key = v8::String::new(scope, "handle").unwrap();
            let handler = object.get(scope, key.into()).ok_or_else(|| anyhow!("handler_missing"))?;
            if !handler.is_function() {
                return Err(anyhow!("handler_missing"));
            }
            v8::Global::new(scope, handler) };
        Ok(Self { isolate, invoke, cancel, handler, response_bytes: limits.response_bytes })
    }
    pub async fn invoke(&mut self, input: Input, capability: Capability) -> Result<Output> {
        let args = {
            deno_core::scope!(scope, self.isolate.js);
            let input = deno_core::serde_v8::to_v8(scope, input)?;
            let input = v8::Global::new(scope, input);
            let capability = deno_core::serde_v8::to_v8(scope, capability)?;
            let capability = v8::Global::new(scope, capability);
            let limit: v8::Local<v8::Value> = v8::Number::new(scope, self.response_bytes as f64).into();
            vec![ self.handler.clone(), input, capability, v8::Global::new(scope, limit), ] };
        let invoke = self.invoke.clone();
        let result = self.run(&invoke, args).await;
        let pending = self.isolate.js.runtime_activity_stats_factory().capture(&deno_core::stats::RuntimeActivityStatsFilter::all()).dump();
        if !pending.active.is_empty() {
            self.isolate.bridge.record_error("pending_work");
            return Err(anyhow!("pending_work"));
        }
        let text = match result {
            Ok(text) => text,
            Err(error) if self.isolate.bridge.error().is_none() => {
                return Err(WorkerError::with_detail("handler_error", Some(format!("{error:#}"))).into());
            }
            Err(error) => return Err(error),
        };
        serde_json::from_str(&text).map_err(|error| { WorkerError::with_detail("handler_error", Some(error.to_string())).into() })
    }
    pub async fn spin(&mut self, _capability: Capability) -> Result<Output> {
        let result = self.isolate.js.execute_script("worker:loop", "while (true) {}".to_owned());
        result?;
        Err(anyhow!("loop_returned"))
    }
    async fn run(
        &mut self,
        callback: &v8::Global<v8::Function>,
        args: Vec<v8::Global<v8::Value>>,
    ) -> Result<String> {
        let pending = self.isolate.js.call_with_args(callback, &args);
        tokio::pin!(pending);
        let mut aborted = false;
        let value = loop {
            let step = tokio::select! {
                result = self.isolate.js.with_event_loop_future(&mut pending, Default::default()) => Some(result),
                _ = tokio::time::sleep(Duration::from_millis(2)) => None,
            };
            if let Some(result) = step {
                break result?;
            }
            if !aborted && self.isolate.bridge.cancelled() {
                aborted = true;
                let abort = self.isolate.js.call_with_args(&self.cancel, &[]);
                self.isolate.js.with_event_loop_future(abort, Default::default()).await?;
            }
        };
        if let Some(error) = self.isolate.bridge.error() {
            return Err(anyhow!(error));
        }
        deno_core::scope!(scope, self.isolate.js);
        let value = v8::Local::new(scope, value);
        deno_core::serde_v8::from_v8(scope, value).map_err(Into::into)
    }
}
