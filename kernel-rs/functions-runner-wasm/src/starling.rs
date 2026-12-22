use crate::bridge::Bridge;
use anyhow::{Result, ensure};
use konae_functions_executor::{
    WorkerError,
    protocol::{
        ALLOWED_COMPONENT_IMPORTS, BODY_CHUNK_BYTES, Input, MAX_OPERATION_BYTES, Output,
        ResourceRequest, WorkerLimits, select_worker_function, worker_function_name,
    },
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::File,
    os::{
        fd::FromRawFd,
        unix::fs::MetadataExt,
    },
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, UNIX_EPOCH},
};
use wasmtime::{
    Engine, Store, UpdateDeadline,
    component::{
        Component, Instance, InstancePre, Linker, Resource, ResourceAny, ResourceType, TypedFunc,
        Val,
    },
};

const MAX_COMPONENT_BYTES: u64 = 512 * 1024 * 1024;
const MAX_RANDOM_BYTES: u64 = 1 << 20;
static TEST_RANDOM_SEED_INDEX: AtomicU64 = AtomicU64::new(0);

pub struct Compiler {
    pub engine: Engine,
}

impl Compiler {
    pub fn new() -> Result<Self> {
        let engine = Engine::new(&crate::engine_config::starling())?;
        Ok(Self { engine })
    }
}

fn link_worker_imports(linker: &mut Linker<Bridge>) -> wasmtime::Result<()> {
    let mut host = linker.instance("konae:worker/host")?;
    host.func_wrap("op-worker-call", |mut store, (args,): (String,)| {
        call_operation(store.data_mut(), "action", &args)
    })?;
    host.func_wrap(
        "op-worker-operation",
        |mut store, (operation, args): (String, String)| {
            call_operation(store.data_mut(), &operation, &args)
        },
    )?;
    host.func_wrap(
        "op-worker-resource-read",
        |mut store, (handle,): (u32,)| -> wasmtime::Result<((Vec<u8>, bool),)> {
            let chunk = store.data_mut().resource(
                handle,
                ResourceRequest::Read {
                    maximum: BODY_CHUNK_BYTES,
                },
                Vec::new(),
            )?;
            Ok(((chunk.bytes, chunk.done),))
        },
    )?;
    host.func_wrap(
        "op-worker-resource-close",
        |mut store, (handle,): (u32,)| -> wasmtime::Result<()> {
            store
                .data_mut()
                .resource(handle, ResourceRequest::Close, Vec::new())?;
            Ok(())
        },
    )?;
    host.func_wrap(
        "op-worker-resource-write",
        |mut store, (handle, bytes): (u32, Vec<u8>)| -> wasmtime::Result<()> {
            let bridge = store.data_mut();
            if bytes.is_empty() || bytes.len() > BODY_CHUNK_BYTES {
                bridge.failure("worker_protocol_error");
                wasmtime::bail!("worker_protocol_error");
            }
            bridge.resource(handle, ResourceRequest::Write, bytes)?;
            Ok(())
        },
    )?;
    host.func_wrap(
        "op-worker-body-read",
        |mut store, ()| -> wasmtime::Result<((Vec<u8>, bool),)> {
            let chunk = store.data_mut().body(BODY_CHUNK_BYTES)?;
            Ok(((chunk.bytes, chunk.done),))
        },
    )?;
    host.func_wrap(
        "op-worker-response-chunk",
        |mut store, (bytes,): (Vec<u8>,)| -> wasmtime::Result<(bool,)> {
            Ok((store.data_mut().response_chunk(bytes)?,))
        },
    )?;
    host.func_wrap(
        "op-worker-failure",
        |mut store, (code, detail): (String, Option<String>)| -> wasmtime::Result<()> {
            let code = match code.as_str() {
                "unsupported_runtime_api" => "unsupported_runtime_api",
                "function.wasm-init-effect" => "function.wasm-init-effect",
                "function.initialization-cannot-snapshot" => {
                    "function.initialization-cannot-snapshot"
                }
                "response_too_large" => "response_too_large",
                "function_handle_missing" => "function_handle_missing",
                "handler_error" => "handler_error",
                _ => "invalid_response",
            };
            if code == "handler_error" {
                store.data_mut().failure_with_detail(code, detail);
            } else {
                store.data_mut().failure(code);
            }
            Ok(())
        },
    )?;
    host.func_wrap("now-ms", |store, ()| -> wasmtime::Result<(f64,)> {
        store.data().check()?;
        Ok((store.data().wall_ms()?,))
    })?;
    host.func_wrap("random-seed", |_store, ()| -> wasmtime::Result<(u64,)> {
        if let Some(seed) = std::env::var_os("KONAE_STARLING_TEST_SEED") {
            let seed = seed.to_string_lossy().parse::<u64>()?;
            return Ok(
                (seed.wrapping_add(TEST_RANDOM_SEED_INDEX.fetch_add(1, Ordering::Relaxed)),),
            );
        }
        let mut bytes = [0u8; 8];
        let result = unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) };
        if result != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok((u64::from_le_bytes(bytes),))
    })?;
    link_request_web_imports(linker)?;
    crate::crypto::link(linker)
}

fn call_operation(bridge: &mut Bridge, operation: &str, args: &str) -> wasmtime::Result<(String,)> {
    if args.len() > MAX_OPERATION_BYTES {
        bridge.failure("operation_too_large");
        return Ok((r#"{"Err":"operation_too_large"}"#.into(),));
    }
    let bytes = bridge.call(operation, serde_json::from_str::<Value>(args)?)?;
    Ok((String::from_utf8(bytes)?,))
}

const WORKER_OVERHEAD_RESERVE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_INHERITED_COMPONENTS: usize = 32;

pub struct PreparedComponents {
    descriptors: BTreeMap<String, ComponentDescriptor>,
    component_budget: u64,
    loaded_lru: VecDeque<LoadedComponent>,
}

#[cfg(not(wasmtime_open_file))]
mod raw;

struct LoadedComponent {
    identity: (u64, u64),
    size: u64,
    component: InstancePre<Bridge>,
    #[cfg(not(wasmtime_open_file))]
    _mapping: raw::MappedComponent,
}

struct ComponentDescriptor {
    file: File,
    identity: (u64, u64),
    size: u64,
}

impl ComponentDescriptor {
    fn open(fd: u32) -> Result<Self> {
        let raw = i32::try_from(fd)?;
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
        ensure!(
            flags >= 0 && flags & libc::O_ACCMODE == libc::O_RDONLY,
            "component descriptor is not read-only"
        );
        let file = unsafe { File::from_raw_fd(raw) };
        let metadata = file.metadata()?;
        let size = metadata.len();
        ensure!(
            metadata.is_file() && size > 0 && size <= MAX_COMPONENT_BYTES,
            "invalid prepared component descriptor"
        );
        Ok(Self {
            file,
            identity: (metadata.dev(), metadata.ino()),
            size,
        })
    }
}

impl PreparedComponents {
    pub fn accepts(components: &BTreeMap<String, u32>) -> bool {
        let mut descriptors = BTreeSet::new();
        !components.is_empty()
            && components.len() <= MAX_INHERITED_COMPONENTS
            && components.iter().all(|(name, fd)| {
                worker_function_name(name)
                    && *fd > 2
                    && descriptors.insert(*fd)
            })
    }

    pub fn open(components: BTreeMap<String, u32>, limits: &WorkerLimits) -> Result<Self> {
        let descriptors = components
            .into_iter()
            .map(|(name, fd)| Ok((name, ComponentDescriptor::open(fd)?)))
            .collect::<Result<_>>()?;
        Ok(Self {
            descriptors,
            component_budget: (limits.rss_bytes as u64)
                .saturating_sub(limits.heap_bytes as u64)
                .saturating_sub(WORKER_OVERHEAD_RESERVE_BYTES),
            loaded_lru: VecDeque::new(),
        })
    }

    // Most of a mapped component never becomes resident. The Kernel limits RSS,
    // so file sizes only stand in for it where the worker cannot read its own.
    fn used_bytes(&self) -> u64 {
        resident_bytes().unwrap_or_else(|| self.loaded_lru.iter().map(|loaded| loaded.size).sum())
    }

    pub fn load(
        &mut self,
        compiler: &Compiler,
        name: Option<&str>,
    ) -> Result<&InstancePre<Bridge>> {
        let (name, descriptor) = select_worker_function(&self.descriptors, name).map_err(WorkerError::new)?;
        if let Some(index) = self
            .loaded_lru
            .iter()
            .position(|loaded| loaded.identity == descriptor.identity)
        {
            let loaded = self.loaded_lru.remove(index).unwrap();
            self.loaded_lru.push_back(loaded);
        } else {
            while !self.loaded_lru.is_empty()
                && (self.loaded_lru.len() >= crate::engine_config::MAX_LOADED_COMPONENTS as usize
                    || self.used_bytes() + descriptor.size > self.component_budget)
            {
                self.loaded_lru.pop_front();
            }
            let roll = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
            let pick = |k: &str| roll.lines().find(|l| l.starts_with(k)).map(|l| l.split_whitespace().nth(1).unwrap_or("?").to_owned()).unwrap_or_default();
            eprintln!("PROBE used={} size={} budget={} kept={} rss_kb={} anon_kb={} cow={}", self.used_bytes() >> 20, descriptor.size >> 20,
                self.component_budget >> 20, self.loaded_lru.len(), pick("Rss:"), pick("Anonymous:"), cfg!(wasmtime_open_file));
            ensure!(descriptor.file.metadata()?.len() == descriptor.size, "prepared component size changed");
            // SAFETY: The Kernel verifies each native artifact and only passes
            // read-only descriptors. Eviction unlinks files without rewriting them.
            #[cfg(wasmtime_open_file)]
            let component = unsafe {
                Component::deserialize_open_file(&compiler.engine, descriptor.file.try_clone()?)
            };
            #[cfg(not(wasmtime_open_file))]
            let mapping = raw::MappedComponent::map(&descriptor.file, descriptor.size)?;
            // SAFETY: LoadedComponent keeps the mapping alive until after the component drops.
            #[cfg(not(wasmtime_open_file))]
            let component = unsafe {
                Component::deserialize_raw(&compiler.engine, mapping.as_non_null())
            };
            let component = component.map_err(|error| {
                WorkerError::with_detail(
                    "worker_execution_failed",
                    Some(format!("Load the prepared StarlingMonkey component: {error:#}")),
                )
            })?;
            let component = Invocation::link(compiler, component)?;
            eprintln!("konae-functions-runner-wasm: loaded {name}");
            self.loaded_lru.push_back(LoadedComponent {
                identity: descriptor.identity,
                size: descriptor.size,
                component,
                #[cfg(not(wasmtime_open_file))]
                _mapping: mapping,
            });
        }
        Ok(&self.loaded_lru.back().unwrap().component)
    }
}

#[cfg(target_os = "linux")]
fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages = statm.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    let page_size = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?;
    Some(pages * page_size)
}

#[cfg(not(target_os = "linux"))]
fn resident_bytes() -> Option<u64> {
    None
}

pub struct Invocation {
    instance: Instance,
    store: Store<Bridge>,
}

impl Invocation {
    fn link(compiler: &Compiler, component: Component) -> Result<InstancePre<Bridge>> {
        let imports = component
            .component_type()
            .imports(&compiler.engine)
            .map(|(name, _)| name.to_owned())
            .collect::<BTreeSet<_>>();
        let unsupported = imports
            .iter()
            .filter(|name| !ALLOWED_COMPONENT_IMPORTS.contains(&name.as_str()))
            .collect::<Vec<_>>();
        ensure!(
            unsupported.is_empty(),
            "Prepared component imports unsupported host interfaces: {}",
            unsupported
                .iter()
                .map(|name| name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        ensure!(
            ["0.2.10", "0.2.12"].iter().any(|version| {
                imports.contains(&format!("wasi:clocks/monotonic-clock@{version}"))
            }) && ["0.2.10", "0.2.12"]
                .iter()
                .any(|version| { imports.contains(&format!("wasi:io/poll@{version}")) })
                && ["0.2.10", "0.2.12"]
                    .iter()
                    .any(|version| { imports.contains(&format!("wasi:random/random@{version}")) }),
            "Prepared component is missing request Web API imports"
        );
        let mut linker = Linker::<Bridge>::new(&compiler.engine);
        linker.allow_shadowing(true);
        linker.define_unknown_imports_as_traps(&component)?;
        link_worker_imports(&mut linker)?;
        Ok(linker.instantiate_pre(&component)?)
    }

    pub fn new(
        compiler: &Compiler,
        bridge: Bridge,
        _limits: &WorkerLimits,
        component: &InstancePre<Bridge>,
    ) -> Result<Self> {
        let mut store = Store::new(&compiler.engine, bridge);
        store.limiter(|bridge| &mut bridge.limits);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|context| {
            context.data().check()?;
            Ok(UpdateDeadline::Continue(1))
        });
        store.data().check()?;
        let instance = component.instantiate(&mut store).map_err(memory_error)?;
        Ok(Self { instance, store })
    }

    pub fn invoke(&mut self, input: Input, limit: usize) -> Result<Output> {
        let input = serde_json::to_string(&input)?;
        let function: TypedFunc<(&str, u32), (String,)> =
            self.instance.get_typed_func(&mut self.store, "handle")?;
        let result = function.call(&mut self.store, (&input, limit as u32));
        self.store.data_mut().crypto.clear();
        if let Some(code) = self.store.data().failure.as_ref() {
            return Err(WorkerError::with_detail(
                code.clone(),
                self.store.data().failure_detail.clone(),
            )
            .into());
        }
        let (output,) = result.map_err(|error| {
            let error = anyhow::Error::from(error);
            if is_memory_error(&error) {
                memory_error(error)
            } else {
                match self.store.data().check() {
                    Err(failure) => failure.into(),
                    Ok(()) => WorkerError::with_detail("handler_error", Some(format!("{error:#}"))).into(),
                }
            }
        })?;
        self.store.data().check()?;
        ensure!(
            output.len() <= limit * 6 + 128 * 1024,
            "Oversized component output"
        );
        let mut response: Output =
            serde_json::from_str(&output).map_err(|_| WorkerError::new("invalid_response"))?;
        let mut body = String::from_utf8(self.store.data_mut().take_response())
            .map_err(|_| WorkerError::new("invalid_response"))?;
        if body.starts_with('\u{feff}') {
            body.remove(0);
        }
        response.body = body;
        self.store.data_mut().clear_pollables();
        self.store.data_mut().request = None;
        Ok(response)
    }

    pub fn spin(&mut self) -> Result<()> {
        self.call("spin")
    }

    fn call(&mut self, name: &str) -> Result<()> {
        let function: TypedFunc<(), ()> = self.instance.get_typed_func(&mut self.store, name)?;
        function.call(&mut self.store, ())?;
        Ok(())
    }
}

fn link_request_web_imports(linker: &mut Linker<Bridge>) -> wasmtime::Result<()> {
    link_request_web_imports_version(linker, "0.2.10")?;
    link_request_web_imports_version(linker, "0.2.12")
}

fn link_request_web_imports_version(linker: &mut Linker<Bridge>, version: &str) -> wasmtime::Result<()> {
    let mut clocks = linker.instance(&format!("wasi:clocks/monotonic-clock@{version}"))?;
    clocks.func_new("now", |store, _, _, results| {
        results[0] = Val::U64(store.data().monotonic_ns());
        Ok(())
    })?;
    clocks.func_new("resolution", |_store, _, _, results| {
        results[0] = Val::U64(1);
        Ok(())
    })?;
    for (name, absolute, invalid) in [
        ("subscribe-duration", false, "invalid clock duration"),
        ("subscribe-instant", true, "invalid clock instant"),
    ] {
        clocks.func_new(name, move |mut store, _, params, results| {
            let Val::U64(nanos) = params[0] else { wasmtime::bail!("{invalid}"); };
            let wait = if absolute { nanos.saturating_sub(store.data().monotonic_ns()) } else { nanos };
            let deadline = Instant::now()
                .checked_add(Duration::from_nanos(wait))
                .ok_or_else(|| wasmtime::format_err!("timer duration overflow"))?;
            let id = store.data_mut().add_pollable(deadline)?;
            results[0] = Val::Resource(ResourceAny::try_from_resource(
                Resource::<()>::new_own(id),
                &mut store,
            )?);
            Ok(())
        })?;
    }

    let mut wall = linker.instance(&format!("wasi:clocks/wall-clock@{version}"))?;
    wall.func_new("now", |store, _, _, results| {
        let since_epoch = store.data().wall_time()?.duration_since(UNIX_EPOCH)?;
        results[0] = Val::Record(vec![
            ("seconds".into(), Val::U64(since_epoch.as_secs())),
            ("nanoseconds".into(), Val::U32(since_epoch.subsec_nanos())),
        ]);
        Ok(())
    })?;
    wall.func_new("resolution", |_store, _, _, results| {
        results[0] = Val::Record(vec![
            ("seconds".into(), Val::U64(0)),
            ("nanoseconds".into(), Val::U32(1)),
        ]);
        Ok(())
    })?;

    let mut random = linker.instance(&format!("wasi:random/random@{version}"))?;
    random.func_new("get-random-u64", |mut store, _, _, results| {
        require_live_request(&mut store)?;
        let mut bytes = [0u8; 8];
        fill_entropy(&mut bytes)?;
        results[0] = Val::U64(u64::from_le_bytes(bytes));
        Ok(())
    })?;
    random.func_new("get-random-bytes", |mut store, _, params, results| {
        require_live_request(&mut store)?;
        let Val::U64(length) = params[0] else {
            wasmtime::bail!("invalid random byte count")
        };
        if length > MAX_RANDOM_BYTES {
            wasmtime::bail!("random request exceeds its limit: {length}");
        }
        let mut bytes = vec![0; length as usize];
        fill_entropy(&mut bytes)?;
        results[0] = Val::List(bytes.into_iter().map(Val::U8).collect());
        Ok(())
    })?;

    let mut poll = linker.instance(&format!("wasi:io/poll@{version}"))?;
    poll.resource("pollable", ResourceType::host::<()>(), |mut store, rep| {
        store.data_mut().remove_pollable(rep);
        Ok(())
    })?;
    poll.func_wrap(
        "poll",
        |store, (resources,): (Vec<Resource<()>>,)| -> wasmtime::Result<(Vec<u32>,)> {
            wasmtime::ensure!(!resources.is_empty(), "cannot poll an empty list");
            loop {
                store.data().check()?;
                let now = Instant::now();
                let mut ready = Vec::new();
                let mut next_deadline = None;
                for (index, resource) in resources.iter().enumerate() {
                    let deadline = store.data().pollable_deadline(resource.rep())?;
                    if deadline <= now {
                        ready.push(index as u32);
                    } else {
                        next_deadline =
                            Some(next_deadline.map_or(deadline, |old: Instant| old.min(deadline)));
                    }
                }
                if !ready.is_empty() {
                    return Ok((ready,));
                }
                let delay = next_deadline
                    .map(|at| at.saturating_duration_since(Instant::now()))
                    .unwrap_or(Duration::from_millis(1))
                    .min(Duration::from_millis(1));
                std::thread::sleep(delay.max(Duration::from_micros(100)));
            }
        },
    )?;
    poll.func_wrap(
        "[method]pollable.ready",
        |store, (resource,): (Resource<()>,)| -> wasmtime::Result<(bool,)> {
            Ok((store.data().pollable_deadline(resource.rep())? <= Instant::now(),))
        },
    )?;
    poll.func_wrap(
        "[method]pollable.block",
        |store, (resource,): (Resource<()>,)| -> wasmtime::Result<()> {
            let deadline = store.data().pollable_deadline(resource.rep())?;
            loop {
                store.data().check()?;
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Ok(());
                }
                std::thread::sleep(remaining.min(Duration::from_millis(1)));
            }
        },
    )?;
    Ok(())
}

fn require_live_request(store: &mut wasmtime::StoreContextMut<'_, Bridge>) -> wasmtime::Result<()> {
    store.data().check()?;
    wasmtime::ensure!(store.data().request.is_some(), "request capability expired");
    Ok(())
}

pub(crate) fn fill_entropy(output: &mut [u8]) -> wasmtime::Result<()> {
    for chunk in output.chunks_mut(256) {
        let result = unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), chunk.len()) };
        if result != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

fn memory_error(error: impl Into<anyhow::Error>) -> anyhow::Error {
    let error = error.into();
    if is_memory_error(&error) {
        WorkerError::new("worker_memory_limit").into()
    } else {
        error
    }
}

fn is_memory_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        let message = cause.to_string();
        message.starts_with("forcing trap when growing memory")
            || message.starts_with("forcing a memory growth failure")
            || message.starts_with("resource limit exceeded")
    })
}
