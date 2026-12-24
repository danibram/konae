#[macro_use]
mod names;
mod bundle;
mod engine;
mod host;
mod ipc;

use anyhow::{Result, anyhow, bail};
use engine::{Engine, Reuse};
use ipc::Ipc;
use konae_functions_executor::{
    WorkerError,
    protocol::{self, ChildMessage, ParentMessage},
    sandbox,
};

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--functions-ipc-abi") => {
            println!("{}", protocol::ABI);
            Ok(())
        }
        Some("--function-worker") => worker(),
        _ => bail!("runner must be started by the Kernel"),
    }
}

fn worker() -> Result<()> {
    let ipc = Ipc::open();
    let refuse = |code: &str| {
        let _ = ipc.send(&ChildMessage::Failure { capability: None, code: code.into(), detail: None });
        Err(WorkerError::new(code).into())
    };
    if std::env::var("KONAE_INTERNAL_FUNCTIONS_SANDBOX").as_deref() == Ok("linux-v1") {
        let mut bootstrap = [0; protocol::STRICT_WORKER_BOOTSTRAP.len()];
        if ipc.read_exact(&mut bootstrap).is_err() || bootstrap != protocol::STRICT_WORKER_BOOTSTRAP {
            return refuse("sandbox_unavailable");
        }
        if let Err(error) = sandbox::drop_worker_identity().and_then(|()| sandbox::enter_worker_sandbox()) {
            eprintln!("strict worker sandbox failed: {error:#}");
            return refuse(error.downcast_ref::<WorkerError>().map_or("sandbox_unavailable", WorkerError::code));
        }
    }
    let ParentMessage::Init { abi, bundles, generation, limits } = ipc.read()? else { bail!("init_required") };
    if let Err(code) = protocol::validate_worker_init(&abi, &limits, || protocol::validate_bundles(&bundles).is_ok()) {
        return refuse(code);
    }

    v8::V8::initialize_platform(v8::new_default_platform(1, false).make_shared());
    v8::V8::initialize();
    let reuse = if std::env::var("KONAE_FUNCTIONS_V8_REALM").as_deref() == Ok("frozen") { Reuse::Frozen } else { Reuse::None };
    let mut engine = Engine::new(ipc, limits, reuse, bundles);
    ipc.send(&ChildMessage::Ready { abi, generation: generation.clone(), engine: Some(protocol::EngineKind::V8) })?;

    loop {
        let (capability, result) = match ipc.read()? {
            ParentMessage::Invoke { capability, .. } | ParentMessage::Spin { capability } if capability.generation != generation => {
                bail!("generation_mismatch")
            }
            ParentMessage::Invoke { capability, function, input } => {
                let result = if engine.has(&function) {
                    engine.invoke(capability.clone(), &function, &input)
                } else {
                    Err(anyhow!(WorkerError::new("invalid_function_name")))
                };
                (capability, result)
            }
            ParentMessage::Spin { capability } => (capability.clone(), engine.spin(capability)),
            _ => bail!("invalid_command"),
        };
        ipc.send(&ChildMessage::from_invocation(capability, result, None, "worker_execution_failed"))?;
        engine.rest();
    }
}
