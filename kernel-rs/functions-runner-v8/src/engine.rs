//! One V8 isolate that serves the requests of one app version, one at a time.
//!
//! Every request runs the module's top-level code again, so no request sees a variable that another one set.
//! `Reuse::Frozen` runs it in a realm whose built-in objects are frozen and shared by the requests.
//! `Reuse::None` runs it in a realm restored from the snapshot for that request.
use crate::{bundle, host, ipc::Ipc};
use konae_functions_executor::{
    Input, Output, WorkerError, WorkerLimits,
    protocol::Capability,
};
use std::{
    alloc::Layout,
    collections::{BTreeMap, HashMap},
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    time::Duration,
};
use v8::{Global, Local, PinScope as Scope};

static SNAPSHOT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/realm.bin"));
/// Room for V8 to unwind the script that it stopped for reaching the heap limit.
const UNWINDING_BYTES: usize = 32 << 20;
const IDLE_GARBAGE_BYTES: usize = 8 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reuse {
    Frozen,
    None,
}

pub struct Memory {
    ipc: &'static Ipc,
    limit: usize,
    buffers: AtomicUsize,
    exceeded: AtomicBool,
    /// The last buffer did not fit, not even after V8 collected garbage, so the script got a `RangeError`.
    denied: AtomicBool,
    isolate: std::sync::OnceLock<v8::IsolateHandle>,
}

impl Memory {
    fn exceed(&self) {
        self.exceeded.store(true, Relaxed);
        if let Some(isolate) = self.isolate.get() {
            isolate.terminate_execution();
        }
    }

    /// A buffer that counts against the limit of the worker. `None` when it does not fit.
    pub fn buffer(self: &Arc<Self>, bytes: &[u8]) -> Option<v8::SharedRef<v8::BackingStore>> {
        unsafe extern "C" fn release(data: *mut c_void, length: usize, memory: *mut c_void) {
            let memory = unsafe { Arc::from_raw(memory.cast::<Memory>().cast_const()) };
            unsafe { free(&memory, data, length) };
        }
        let data = unsafe { allocate_zeroed(self, bytes.len()) };
        if data.is_null() {
            return None;
        }
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast(), bytes.len()) };
        let memory = Arc::into_raw(self.clone()).cast_mut().cast();
        Some(unsafe { v8::ArrayBuffer::new_backing_store_from_ptr(data, bytes.len(), release, memory) }.make_shared())
    }
}

/// Buffers from this size on come from the system and return to it, so that an idle worker is small again.
const MAPPED_BYTES: usize = 1 << 20;

const fn layout(length: usize) -> Layout {
    unsafe { Layout::from_size_align_unchecked(if length == 0 { 1 } else { length }, 16) }
}
unsafe extern "C" fn allocate_zeroed(memory: &Memory, length: usize) -> *mut c_void {
    let refuse = || {
        memory.buffers.fetch_sub(length, Relaxed);
        memory.denied.store(true, Relaxed);
        std::ptr::null_mut()
    };
    if memory.buffers.fetch_add(length, Relaxed) + length > memory.limit {
        return refuse();
    }
    let data: *mut c_void = if length < MAPPED_BYTES {
        unsafe { std::alloc::alloc_zeroed(layout(length)).cast() }
    } else {
        let (access, kind) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON);
        unsafe { libc::mmap(std::ptr::null_mut(), length, access, kind, -1, 0) }
    };
    if data.is_null() || data == libc::MAP_FAILED {
        return refuse();
    }
    memory.denied.store(false, Relaxed);
    data
}
unsafe extern "C" fn free(memory: &Memory, data: *mut c_void, length: usize) {
    memory.buffers.fetch_sub(length, Relaxed);
    if length < MAPPED_BYTES {
        unsafe { std::alloc::dealloc(data.cast(), layout(length)) };
    } else {
        unsafe { libc::munmap(data, length) };
    }
}
unsafe extern "C" fn drop_memory(memory: *const Memory) {
    drop(unsafe { Arc::from_raw(memory) });
}
static ALLOCATOR: v8::RustAllocatorVtable<Memory> = v8::RustAllocatorVtable {
    allocate: allocate_zeroed,
    allocate_uninitialized: allocate_zeroed,
    free,
    drop: drop_memory,
};
unsafe extern "C" fn near_heap_limit(memory: *mut c_void, current: usize, _: usize) -> usize {
    let memory = unsafe { &*memory.cast::<Memory>() };
    if memory.exceeded.load(Relaxed) {
        // The script was told to stop and used the room for that as well. Compiled loops can do it.
        memory.ipc.abandon("worker_memory_limit");
    }
    memory.exceed();
    current + UNWINDING_BYTES
}

struct Realm {
    // The context uses the queue, so it is dropped first.
    context: Global<v8::Context>,
    start: Global<v8::Function>,
    next_timer: Global<v8::Function>,
    fire_timer: Global<v8::Function>,
    initialization_failed: Global<v8::Function>,
    audit: Global<v8::Function>,
    restore: Option<Global<v8::Function>>,
    factories: HashMap<String, Global<v8::Function>>,
    queue: v8::UniqueRef<v8::MicrotaskQueue>,
}

/// How to run the top-level code of one bundle.
enum Program {
    /// A function that returns the exports. V8 keeps its compiled code between realms.
    Factory { script: Global<v8::UnboundScript>, reuse: Reuse },
    Module(String),
}

pub struct Engine {
    ipc: &'static Ipc,
    limits: WorkerLimits,
    reuse: Reuse,
    sources: BTreeMap<String, String>,
    /// `None` only while a new one replaces it, because V8 wants the old isolate gone first.
    live: Option<Live>,
}

/// The isolate is the last field, because everything before it lives in its heap.
struct Live {
    programs: HashMap<String, Program>,
    realm: Option<Realm>,
    memory: Arc<Memory>,
    /// What the isolate used when it was new, with the bundles it compiled since.
    new_bytes: usize,
    /// What it used after the last collection.
    idle_bytes: usize,
    isolate: v8::OwnedIsolate,
}

enum Ran {
    Done(String),
    /// The script failed. The text is for the owner of the app.
    Failed(String),
    /// The script tried to change a frozen object, so its bundle needs realms of its own.
    Refused(String),
    Stopped,
}

impl Engine {
    pub fn new(ipc: &'static Ipc, limits: WorkerLimits, reuse: Reuse, sources: BTreeMap<String, String>) -> Self {
        let live = Some(Live::new(ipc, &limits, reuse));
        Self { ipc, limits, reuse, sources, live }
    }

    pub fn has(&self, function: &str) -> bool {
        self.sources.contains_key(function)
    }

    pub fn invoke(&mut self, capability: Capability, function: &str, input: &Input) -> anyhow::Result<Output> {
        let input = serde_json::to_string(input)?;
        self.request(capability, function, Some(&input))
    }

    pub fn spin(&mut self, capability: Capability) -> anyhow::Result<Output> {
        let function = self.sources.keys().next().cloned().unwrap_or_default();
        self.request(capability, &function, None)
    }

    /// Prepares the next request and frees what the last one left, at once when that is a lot.
    pub fn rest(&mut self) {
        let limit = self.limits.heap_bytes;
        let live = self.live.as_mut().unwrap();
        live.prepare(self.reuse);
        let garbage = live.used_bytes().saturating_sub(live.idle_bytes);
        if garbage > limit / 2 || garbage > IDLE_GARBAGE_BYTES && self.ipc.idle_for(Duration::from_millis(20)) {
            live.isolate.low_memory_notification();
            live.idle_bytes = live.used_bytes();
            // Some of it lives as long as the isolate, such as the names given to `Symbol.for`.
            if live.idle_bytes > live.new_bytes + limit / 4 {
                self.renew();
            }
        }
    }

    fn renew(&mut self) {
        self.live = None;
        self.live = Some(Live::new(self.ipc, &self.limits, self.reuse));
    }

    fn request(&mut self, capability: Capability, function: &str, input: Option<&str>) -> anyhow::Result<Output> {
        let live = self.live.as_mut().unwrap();
        self.ipc.begin(&capability, live.isolate.thread_safe_handle());
        let mut run = || live.run(self.ipc, self.reuse, &self.limits, function, &self.sources[function], input);
        host::begin(self.ipc, capability.clone(), &self.limits);
        let mut ran = run();
        if matches!(ran, Ran::Refused(_)) && !host::acted() {
            host::end();
            host::begin(self.ipc, capability, &self.limits);
            ran = run();
        }
        let cancelled = self.ipc.end();
        let denied = live.memory.denied.swap(false, Relaxed);
        let exceeded = live.memory.exceeded.load(Relaxed) || denied && !matches!(ran, Ran::Done(_));
        let request = host::end();
        if exceeded || matches!(ran, Ran::Stopped) {
            self.renew();
        }
        let error = |code: &str| Err(WorkerError::new(code).into());
        if exceeded {
            return error("worker_memory_limit");
        }
        if cancelled {
            return error("cancelled");
        }
        if let Some((code, detail)) = request.failure {
            return Err(WorkerError::with_detail(code, detail).into());
        }
        let reply = match ran {
            Ran::Done(reply) => reply,
            Ran::Failed(detail) | Ran::Refused(detail) => {
                return Err(WorkerError::with_detail("handler_error", Some(detail)).into());
            }
            Ran::Stopped => return error("worker_execution_failed"),
        };
        let mut output: Output = serde_json::from_str(&reply).map_err(|_| WorkerError::new("invalid_response"))?;
        let mut body = request.response;
        if body.starts_with(b"\xef\xbb\xbf") {
            body.drain(..3);
        }
        output.body = String::from_utf8(body).map_err(|_| WorkerError::new("invalid_response"))?;
        Ok(output)
    }
}

impl Live {
    fn new(ipc: &'static Ipc, limits: &WorkerLimits, reuse: Reuse) -> Self {
        let memory = Arc::new(Memory {
            ipc,
            limit: limits.heap_bytes,
            buffers: AtomicUsize::new(0),
            exceeded: AtomicBool::new(false),
            denied: AtomicBool::new(false),
            isolate: Default::default(),
        });
        let allocator = unsafe { v8::new_rust_allocator(Arc::into_raw(memory.clone()), &ALLOCATOR) };
        let params = v8::CreateParams::default()
            .heap_limits(0, limits.heap_bytes)
            .array_buffer_allocator(allocator)
            .external_references(host::references().into())
            .snapshot_blob(SNAPSHOT.into())
            .allow_atomics_wait(false);
        let mut isolate = v8::Isolate::new(params);
        isolate.set_microtasks_policy(v8::MicrotasksPolicy::Explicit);
        isolate.set_host_import_module_dynamically_callback(refuse_import);
        let _ = memory.isolate.set(isolate.thread_safe_handle());
        isolate.set_slot(memory.clone());
        isolate.add_near_heap_limit_callback(near_heap_limit, Arc::as_ptr(&memory).cast_mut().cast());
        let mut live = Self { programs: HashMap::new(), realm: None, memory, new_bytes: 0, idle_bytes: 0, isolate };
        live.prepare(reuse);
        live.new_bytes = live.used_bytes();
        live.idle_bytes = live.new_bytes;
        live
    }

    /// Creates the realm of the next request before it arrives. No app code has run in it.
    fn prepare(&mut self, reuse: Reuse) {
        if self.realm.is_none() {
            self.realm = Some(Realm::new(&mut self.isolate, reuse == Reuse::Frozen));
        }
    }

    fn used_bytes(&mut self) -> usize {
        let heap = self.isolate.get_heap_statistics();
        // Resizable buffers do not go through our allocator.
        heap.used_heap_size() + heap.external_memory().max(self.memory.buffers.load(Relaxed))
    }

    fn run(&mut self, ipc: &Ipc, reuse: Reuse, limits: &WorkerLimits, function: &str, source: &str, input: Option<&str>) -> Ran {
        if !self.programs.contains_key(function) {
            let before = self.used_bytes();
            let Some(program) = self.compile(reuse, function, source) else { return Ran::Stopped };
            let compiled = self.used_bytes().saturating_sub(before);
            self.new_bytes += compiled;
            self.idle_bytes += compiled;
            self.programs.insert(function.to_owned(), program);
        }
        let program = self.programs.get_mut(function).unwrap();
        let frozen = matches!(program, Program::Factory { reuse: Reuse::Frozen, .. });
        let mut realm = match self.realm.take_if(|realm| realm.restore.is_some() == frozen) {
            Some(realm) => realm,
            None => Realm::new(&mut self.isolate, frozen),
        };
        let ran = realm.run(ipc, &mut self.isolate, function, program, input, limits.response_bytes);
        if !frozen {
            return ran;
        }
        if matches!(ran, Ran::Refused(_)) {
            let Program::Factory { reuse, .. } = program else { unreachable!() };
            *reuse = Reuse::None;
        }
        // `Ran::Done` comes right after the last job of the request ran. Any other end can leave jobs in the queue,
        // and the next request would run them as its own. The next request gets a new realm then, and also
        // when this one could not be restored.
        if matches!(ran, Ran::Done(_)) && realm.restore(&mut self.isolate) {
            self.realm = Some(realm);
        }
        ran
    }

    /// Decides once per bundle whether its requests can share a frozen realm. `None` when V8 stopped the script.
    fn compile(&mut self, reuse: Reuse, function: &str, source: &str) -> Option<Program> {
        let module = || Some(Program::Module(source.to_owned()));
        let Some(text) = bundle::factory(source) else { return module() };
        let realm = Realm::new(&mut self.isolate, false);
        v8::scope!(let scope, &mut self.isolate);
        let context = Local::new(scope, &realm.context);
        let scope = &mut v8::ContextScope::new(scope, context);
        v8::tc_scope!(let scope, scope);
        let name = v8::String::new(scope, &format!("file:///function/{function}.mjs")).unwrap();
        let origin = v8::ScriptOrigin::new(
            scope, name.into(), 0, -(bundle::PREFIX.len() as i32), false, 0, None, false, false, false, None,
        );
        let code = v8::String::new(scope, &text).unwrap();
        let Some(script) = v8::Script::compile(scope, code, Some(&origin)) else { return module() };
        let unbound = script.get_unbound_script(scope);
        let script = Global::new(scope, unbound);
        if reuse == Reuse::None {
            return Some(Program::Factory { script, reuse: Reuse::None });
        }
        // Run the top-level code once in a realm that is not frozen, and see whether it changes the built-in objects.
        let receiver = v8::undefined(scope).into();
        let changed = call(scope, &realm.audit, &[]).and_then(|changed| Local::<v8::Function>::try_from(changed).ok());
        let factory = unbound.bind_to_current_context(scope).run(scope).and_then(|value| Local::<v8::Function>::try_from(value).ok());
        let fit = changed.zip(factory).is_some_and(|(changed, factory)| {
            factory.call(scope, receiver, &[]);
            realm.queue.perform_checkpoint(scope);
            if scope.has_terminated() || scope.is_execution_terminating() {
                return false;
            }
            scope.reset();
            changed.call(scope, receiver, &[]).is_some_and(|changed| changed.is_false())
        });
        (!scope.has_terminated()).then_some(Program::Factory { script, reuse: if fit { Reuse::Frozen } else { Reuse::None } })
    }
}

fn refuse_import<'s>(
    scope: &mut Scope<'s, '_>, _: Local<'s, v8::Data>, _: Local<'s, v8::Value>, _: Local<'s, v8::String>, _: Local<'s, v8::FixedArray>,
) -> Option<Local<'s, v8::Promise>> {
    let message = v8::String::new(scope, "function_import_forbidden").unwrap();
    let error = v8::Exception::error(scope, message);
    scope.throw_exception(error);
    None
}

fn call<'s>(scope: &mut Scope<'s, '_>, function: &Global<v8::Function>, args: &[Local<v8::Value>]) -> Option<Local<'s, v8::Value>> {
    let function = Local::new(scope, function);
    let receiver = v8::undefined(scope).into();
    function.call(scope, receiver, args)
}

fn describe(scope: &mut Scope, error: Local<v8::Value>) -> String {
    let stack = error.to_object(scope).and_then(|object| {
        let key = v8::String::new(scope, "stack").unwrap();
        object.get(scope, key.into()).filter(|stack| stack.is_string())
    });
    let mut text = stack.unwrap_or(error).to_rust_string_lossy(scope).replace("file:///function/", "");
    text.truncate(text.floor_char_boundary(4096));
    text
}

/// V8's words when strict code changes a frozen object.
fn refused_change(scope: &mut Scope, error: Local<v8::Value>) -> bool {
    if !error.is_native_error() {
        return false;
    }
    let text = error.to_rust_string_lossy(scope);
    text.starts_with("TypeError: ")
        && ["Cannot assign to read only property", "Cannot add property", "Cannot redefine property", "Cannot define property",
            "Cannot delete property", "is not extensible"].iter().any(|words| text.contains(words))
}

impl Realm {
    fn new(isolate: &mut v8::OwnedIsolate, frozen: bool) -> Self {
        let mut queue = v8::MicrotaskQueue::new(isolate, v8::MicrotasksPolicy::Explicit);
        v8::scope!(let scope, isolate);
        let options = v8::ContextOptions { microtask_queue: Some(&mut *queue), ..Default::default() };
        let context = v8::Context::from_snapshot(scope, 0, options).expect("the realm snapshot matches this binary");
        let scope = &mut v8::ContextScope::new(scope, context);
        let global = context.global(scope);
        let key = v8::String::new(scope, "__realm").unwrap();
        let exports = global.get(scope, key.into()).unwrap().cast::<v8::Object>();
        let export = |scope: &mut Scope, name: &str| {
            let key = v8::String::new(scope, name).unwrap();
            let function = exports.get(scope, key.into()).unwrap().cast::<v8::Function>();
            Global::new(scope, function)
        };
        let open = export(scope, "open");
        call(scope, &open, &[]).expect("the realm opens");
        let harden = export(scope, "harden");
        let restore = frozen.then(|| {
            let restore = call(scope, &harden, &[]).expect("the realm can be frozen").cast::<v8::Function>();
            Global::new(scope, restore)
        });
        Self {
            context: Global::new(scope, context),
            start: export(scope, "start"),
            next_timer: export(scope, "nextTimer"),
            fire_timer: export(scope, "fireTimer"),
            initialization_failed: export(scope, "initializationFailed"),
            audit: export(scope, "audit"),
            restore,
            factories: HashMap::new(),
            queue,
        }
    }

    fn restore(&self, isolate: &mut v8::OwnedIsolate) -> bool {
        let Some(restore) = &self.restore else { return false };
        v8::scope!(let scope, isolate);
        let context = Local::new(scope, &self.context);
        let scope = &mut v8::ContextScope::new(scope, context);
        call(scope, restore, &[]).is_some_and(|restored| restored.is_true())
    }

    fn run(&mut self, ipc: &Ipc, isolate: &mut v8::OwnedIsolate, function: &str, program: &Program, input: Option<&str>, limit: usize) -> Ran {
        v8::scope!(let scope, isolate);
        let context = Local::new(scope, &self.context);
        let scope = &mut v8::ContextScope::new(scope, context);
        v8::tc_scope!(let scope, scope);
        macro_rules! stop {
            () => {{
                if !scope.can_continue() {
                    return Ran::Stopped;
                }
                let error = scope.exception().unwrap_or_else(|| v8::undefined(scope).into());
                scope.reset();
                return self.failed(scope, error);
            }};
        }
        let app = match program {
            Program::Factory { script, .. } => {
                if !self.factories.contains_key(function) {
                    let script = Local::new(scope, script).bind_to_current_context(scope);
                    let Some(factory) = script.run(scope) else { stop!() };
                    self.factories.insert(function.to_owned(), Global::new(scope, factory.cast::<v8::Function>()));
                }
                call(scope, &self.factories[function], &[]).and_then(|exports| {
                    // The jobs of the top-level code run before anything reads the exports, as in a module.
                    self.queue.perform_checkpoint(scope);
                    let receiver = v8::undefined(scope).into();
                    exports.cast::<v8::Function>().call(scope, receiver, &[])
                })
            }
            Program::Module(source) => match self.module(scope, function, source) {
                Some(app) => Some(app),
                None if scope.has_caught() => None,
                None => return Ran::Failed("The top-level code did not finish.".into()),
            },
        };
        let Some(app) = app else {
            if call(scope, &self.initialization_failed, &[]).is_some_and(|failed| failed.is_true()) {
                host::fail("unsupported_runtime_api", None);
            }
            stop!()
        };
        if call(scope, &self.initialization_failed, &[]).is_none_or(|failed| failed.is_true()) {
            host::fail("unsupported_runtime_api", None);
            return Ran::Stopped;
        }
        let Some(input) = input else {
            let code = v8::String::new(scope, "while (true) {}").unwrap();
            v8::Script::compile(scope, code, None).unwrap().run(scope);
            return Ran::Stopped;
        };
        let input = v8::String::new(scope, input).unwrap();
        let limit = v8::Number::new(scope, limit as f64);
        let Some(promise) = call(scope, &self.start, &[app, input.into(), limit.into()]) else { stop!() };
        let promise = promise.cast::<v8::Promise>();
        loop {
            self.queue.perform_checkpoint(scope);
            if scope.is_execution_terminating() {
                return Ran::Stopped;
            }
            match promise.state() {
                v8::PromiseState::Fulfilled => return Ran::Done(promise.result(scope).to_rust_string_lossy(scope)),
                v8::PromiseState::Rejected => {
                    let error = promise.result(scope);
                    return self.failed(scope, error);
                }
                v8::PromiseState::Pending => {}
            }
            let Some(wait) = call(scope, &self.next_timer, &[]).and_then(|wait| wait.number_value(scope)) else { stop!() };
            if wait < 0.0 {
                return Ran::Failed("The handler waits for a promise that nothing can settle.".into());
            }
            if wait > 0.0 && ipc.sleep(Duration::from_secs_f64(wait / 1000.0)).is_err() {
                return Ran::Stopped;
            }
            if call(scope, &self.fire_timer, &[]).is_none() {
                stop!();
            }
        }
    }

    fn failed(&self, scope: &mut Scope, error: Local<v8::Value>) -> Ran {
        let detail = describe(scope, error);
        if self.restore.is_some() && refused_change(scope, error) { Ran::Refused(detail) } else { Ran::Failed(detail) }
    }

    fn module<'s>(&self, scope: &mut Scope<'s, '_>, function: &str, source: &str) -> Option<Local<'s, v8::Value>> {
        let name = v8::String::new(scope, &format!("file:///function/{function}.mjs")).unwrap();
        let origin = v8::ScriptOrigin::new(scope, name.into(), 0, 0, false, 0, None, false, false, true, None);
        let code = v8::String::new(scope, source)?;
        let module = v8::script_compiler::compile_module(scope, &mut v8::script_compiler::Source::new(code, Some(&origin)))?;
        if module.get_module_requests().length() > 0 {
            host::fail("function_import_forbidden", None);
            refuse_import_error(scope);
            return None;
        }
        module.instantiate_module(scope, |_, _, _, _| None)?;
        let evaluation = module.evaluate(scope)?.cast::<v8::Promise>();
        self.queue.perform_checkpoint(scope);
        match evaluation.state() {
            v8::PromiseState::Fulfilled => Some(module.get_module_namespace()),
            v8::PromiseState::Rejected => {
                let error = evaluation.result(scope);
                scope.throw_exception(error);
                None
            }
            v8::PromiseState::Pending => None,
        }
    }
}

fn refuse_import_error(scope: &mut Scope) {
    let message = v8::String::new(scope, "function_import_forbidden").unwrap();
    let error = v8::Exception::error(scope, message);
    scope.throw_exception(error);
}
