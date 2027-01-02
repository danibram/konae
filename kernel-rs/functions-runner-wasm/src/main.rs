mod bridge;
mod crypto;
mod engine_config;
mod starling;

use anyhow::{Result, bail};
use bridge::{Bridge, Cancellations, Channel, Request};
use konae_functions_executor::protocol::{self, ChildMessage, ParentMessage};
use starling::{Compiler, Invocation, PreparedComponents};
use std::{
    fs::File,
    io::Read,
    os::fd::FromRawFd,
    sync::{Arc, Mutex},
    thread,
    time::Instant,
};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--function-worker") => worker(),
        Some("--functions-ipc-abi") => {
            println!("{}", protocol::ABI);
            Ok(())
        }
        Some("--native-target") => native_target(),
        Some("--compile-component") => compile_component(std::path::Path::new(
            &args.next().ok_or_else(|| anyhow::anyhow!("expected output path"))?,
        )),
        _ => bail!("expected --function-worker"),
    }
}

fn native_target() -> Result<()> {
    let engine = wasmtime::Engine::new(&engine_config::starling())?;
    println!("{}", serde_json::json!({ "wasmtime": "48.0.11", "targetFingerprint": native_fingerprint(&engine), }));
    Ok(())
}

fn native_fingerprint(engine: &wasmtime::Engine) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    engine.precompile_compatibility_hash().hash(&mut hash);
    format!("{:016x}", hash.finish())
}

#[cfg(test)]
#[test]
fn native_fingerprint_tracks_engine_configuration() {
    let mut config = engine_config::starling();
    let first = wasmtime::Engine::new(&config).unwrap();
    assert_eq!(native_fingerprint(&first), native_fingerprint(&wasmtime::Engine::new(&config).unwrap()));
    let mut other = engine_config::starling();
    other.memory_init_cow(!first.get_memory_init_cow());
    let other = wasmtime::Engine::new(&other).unwrap();
    assert_ne!(native_fingerprint(&first), native_fingerprint(&other));
    config.epoch_interruption(false);
    let second = wasmtime::Engine::new(&config).unwrap();
    assert_ne!(native_fingerprint(&first), native_fingerprint(&second));
}

fn compile_component(output: &std::path::Path) -> Result<()> {
    use std::io::Read;
    anyhow::ensure!(output.is_absolute(), "output path must be absolute");
    let mut bytes = Vec::new();
    std::io::stdin().take(64 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() <= 64 * 1024 * 1024, "portable component exceeds 64 MiB");
    let engine = wasmtime::Engine::new(&engine_config::starling())?;
    let component = wasmtime::component::Component::new(&engine, &bytes)?;
    let native = component.serialize()?;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new().mode(0o600).write(true).create_new(true).open(output)?;
    use std::io::Write;
    file.write_all(&native)?;
    file.sync_all()?;
    Ok(())
}

fn inherited_pipe(components: &std::collections::BTreeMap<String, u32>) -> Result<File> {
    let fd = std::env::var(protocol::INTERRUPT_FD_ENV)?.parse::<u32>()?;
    anyhow::ensure!(!components.values().any(|component| *component == fd), "invalid_init");
    let raw = i32::try_from(fd)?;
    let mut status = std::mem::MaybeUninit::<libc::stat>::zeroed();
    let inherited = unsafe { libc::fcntl(raw, libc::F_GETFD) } == 0;
    let is_pipe = raw > 2
        && inherited
        && unsafe { libc::fstat(raw, status.as_mut_ptr()) } == 0
        && unsafe { status.assume_init() }.st_mode & libc::S_IFMT == libc::S_IFIFO;
    let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
    anyhow::ensure!(is_pipe && flags >= 0 && flags & libc::O_ACCMODE == libc::O_RDONLY, "invalid_init");
    Ok(unsafe { File::from_raw_fd(raw) })
}

fn cancel_on_interrupt(mut interrupts: File, cancellations: Arc<Cancellations>, engine: wasmtime::Engine) {
    thread::spawn(move || {
        let mut request = [0; 8];
        while interrupts.read_exact(&mut request).is_ok() {
            cancellations.cancel(u64::from_be_bytes(request));
            engine.increment_epoch();
        }
        cancellations.cancel(u64::MAX);
        engine.increment_epoch();
    });
}

fn worker() -> Result<()> {
    let sandbox = std::env::var("KONAE_INTERNAL_FUNCTIONS_SANDBOX").unwrap_or_default();
    if sandbox == "linux-v1" {
        bail!("the Wasm runner requires the Wasm launch policy");
    }
    #[cfg(target_os = "linux")]
    if sandbox != "wasm-v1" && sandbox != "disabled" {
        bail!("the Wasm runner requires the Wasm launch policy");
    }
    let mut channel = Channel::standard_streams()?;
    let ParentMessage::InitPrepared { abi, generation, limits, components } = channel.receive()? else {
        bail!("init_prepared_required");
    };
    if let Err(code) = protocol::validate_worker_init(&abi, &limits, || PreparedComponents::accepts(&components)) {
        channel.send(&ChildMessage::Failure { capability: None, code: code.into(), detail: None })?;
        bail!("{code}");
    }

    let Ok(interrupts) = inherited_pipe(&components) else {
        channel.send(&ChildMessage::Failure { capability: None, code: "invalid_init".into(), detail: None })?;
        bail!("invalid_init");
    };
    let compiler = Compiler::new()?;
    let cancellations = Arc::new(Cancellations::default());
    cancel_on_interrupt(interrupts, cancellations.clone(), compiler.engine.clone());

    // Cancel and EOF already interrupt Wasm immediately. Each new invocation
    // moves the fallback deadline later, so the sleeper never needs waking early.
    let watchdog = Arc::new(Mutex::new(Instant::now() + bridge::RUNNER_WATCHDOG));
    let deadline = watchdog.clone();
    let engine = compiler.engine.clone();
    thread::spawn(move || {
        loop {
            let next = *deadline.lock().unwrap();
            thread::sleep(next.saturating_duration_since(Instant::now()));
            let mut deadline = deadline.lock().unwrap();
            let now = Instant::now();
            if now >= *deadline {
                engine.increment_epoch();
                *deadline = now + bridge::RUNNER_WATCHDOG;
            }
        }
    });
    let mut prepared = PreparedComponents::open(components, &limits)?;
    channel.send(&ChildMessage::Ready {
        abi,
        generation: generation.clone(),
        engine: Some(protocol::EngineKind::Starlingmonkey),
    })?;

    let channel = Arc::new(Mutex::new(channel));
    let mut last_request = 0;
    loop {
        let Ok(message) = channel.lock().unwrap().receive() else { break };
        let (capability, invocation, arrived) = match message {
            ParentMessage::Invoke { capability, function, input, arrived } => {
                (capability, Some((function, input)), arrived)
            }
            ParentMessage::Spin { capability } => (capability, None, None),
            ParentMessage::Cancel { .. } => continue,
            message => match message.reply_capability() {
                Some(late) if late.generation == generation && late.request <= last_request => continue,
                _ => break,
            },
        };
        if capability.generation != generation {
            break;
        }
        last_request = capability.request;
        let request = Request { capability: capability.clone(), cancellations: cancellations.clone() };
        let bridge = Bridge::new(
            store_limits(limits.heap_bytes),
            Some(request),
            channel.clone(),
            arrived,
            limits.operation_limit,
            limits.response_bytes,
        );
        *watchdog.lock().unwrap() = bridge.watchdog_deadline;
        let mut instance = None;
        let result = (|| {
            bridge.check()?;
            let function = invocation.as_ref().map(|(name, _)| name.as_str());
            let component = prepared.load(&compiler, function)?;
            let guest = instance.insert(Invocation::new(&compiler, bridge, &limits, component)?);
            if let Some((_, input)) = invocation {
                guest.invoke(input, limits.response_bytes)
            } else {
                guest.spin()?;
                bail!("unexpected_spin_result")
            }
        })();
        let response = ChildMessage::from_invocation(capability, result, None, "worker_execution_failed");
        channel.lock().unwrap().send(&response)?;
        drop(instance);
    }
    Ok(())
}

fn store_limits(heap: usize) -> wasmtime::StoreLimits {
    wasmtime::StoreLimitsBuilder::new()
        .memory_size(heap)
        .trap_on_grow_failure(true)
        .instances(8)
        .memories(4)
        .tables(8)
        .build()
}
