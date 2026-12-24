const RUNNER: &str = env!("CARGO_BIN_EXE_konae-functions-runner");
const ENGINE: konae_functions_executor::protocol::EngineKind = konae_functions_executor::protocol::EngineKind::Deno;

mod cases;
