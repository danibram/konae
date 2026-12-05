mod runtime;
mod worker;

fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--functions-ipc-abi") {
        println!("{}", konae_functions_executor::protocol::ABI);
        return Ok(());
    }
    if !std::env::args().any(|arg| arg == "--function-worker") {
        anyhow::bail!("runner must be started by the Kernel");
    }
    worker::worker_main()
}
