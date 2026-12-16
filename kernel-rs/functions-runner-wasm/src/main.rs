mod bridge;
mod crypto;
mod engine_config;
mod replies;
mod starling;

use anyhow::{Result, bail};
use bridge::{Bridge, Request};
use konae_functions_executor::protocol::{self, ChildMessage, ParentMessage};
use starling::{Compiler, Invocation, PreparedComponents};
use std::{
    io,
    sync::{Arc, Mutex, mpsc},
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
            &args
                .next()
                .ok_or_else(|| anyhow::anyhow!("expected output path"))?,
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

enum Command {
    Invoke(Arc<Request>, String, protocol::Input),
    Spin(Arc<Request>),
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
    let mut input = io::stdin();
    let (abi, generation, limits, components) = match protocol::read_parent(&mut input)? {
        ParentMessage::InitPrepared {
            abi,
            generation,
            limits,
            components,
        } => (abi, generation, limits, components),
        _ => bail!("init_prepared_required"),
    };
    if let Err(code) = protocol::validate_worker_init(&abi, &limits, || {
        {
            PreparedComponents::accepts(&components)
        }
    }) {
        send(&ChildMessage::Failure {
            capability: None,
            code: code.into(),
            detail: None,
        })?;
        bail!("{code}");
    }

    let (command_tx, command_rx) = mpsc::sync_channel(1);
    let (replies_tx, replies_rx) = mpsc::sync_channel(1);
    let replies = Arc::new(replies::Replies::open(replies_rx, &components)?);
    let direct_replies = replies.is_direct();
    let compiler = Compiler::new()?;
    let active: Arc<Mutex<Option<Arc<Request>>>> = Arc::new(Mutex::new(None));
    let waiting = active.clone();
    let interrupt = compiler.engine.clone();
    let invoke_generation = generation.clone();
    thread::spawn(move || {
        let cancel_active = |capability: &protocol::Capability| {
            let active = waiting.lock().unwrap();
            if let Some(request) = active
.as_ref().filter(|request| request.capability == *capability) { request.cancel();
                interrupt.increment_epoch();
            }
        };
        protocol::dispatch_worker_messages(
            || protocol::read_json_parent(&mut input),
            &replies_tx,
            |message| {
                let (ParentMessage::Invoke { ref capability, .. }
                | ParentMessage::Spin { ref capability }) = message else { return false;
                };
                if capability.generation != invoke_generation {
                    return false;
                }
                let request = Arc::new(Request::new(capability.clone()));
                *waiting.lock().unwrap() = Some(request.clone());
                let command = match message {
                    ParentMessage::Invoke {
                        function, input, ..
                    } => Command::Invoke(request, function, input),
                    _ => Command::Spin(request),
                };
                command_tx.try_send(command).is_ok() }, |capability, _| cancel_active(capability));
        if let Some(request) = waiting.lock().unwrap().as_ref() {
            request.cancel();
            interrupt.increment_epoch();
        }
    });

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
    let engine_kind = protocol::EngineKind::Starlingmonkey;
    send(&ChildMessage::Ready {
        abi,
        generation,
        engine: Some(engine_kind),
        direct_replies,
    })?;

    while let Ok(command) = command_rx.recv() {
        let (request, input) = match command {
            Command::Invoke(request, function, input) => (request, Some((function, input))),
            Command::Spin(request) => (request, None),
        };
        let bridge = Bridge::new(
            store_limits(limits.heap_bytes),
            Some(request.clone()),
            replies.clone(),
            limits.operation_limit,
            limits.response_bytes,
        );
        *watchdog.lock().unwrap() = bridge.watchdog_deadline;
        let mut instance = None;
        let result = (|| {
            bridge.check()?;
            let function = input.as_ref().map(|(name, _)| name.as_str());
            let component = prepared.load(&compiler, function)?;
            let guest = instance.insert(Invocation::new(&compiler, bridge, &limits, component)?);
            if let Some((_, input)) = input {
                guest.invoke(input, limits.response_bytes) } else { guest.spin()?;
                bail!("unexpected_spin_result") } })();
        let capability = request.capability.clone();
        let response = ChildMessage::from_invocation(capability, result, None, "worker_execution_failed");
        send(&response)?;
        drop(instance);
    }
    Ok(())
}

fn send(message: &ChildMessage) -> io::Result<()> {
    protocol::write_child(&mut io::stdout(), message)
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
