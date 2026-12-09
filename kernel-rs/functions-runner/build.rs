use deno_core::{JsRuntimeForSnapshot, OpState, op2, v8};
use deno_error::JsErrorBox;
use konae_functions_executor::protocol::{BodyChunk, Capability};
use std::{env, fs, path::PathBuf};

#[op2]
#[serde]
fn op_worker_call(
    _state: &mut OpState,
    #[serde] _capability: Capability,
    #[string] _operation: String,
    #[serde] _args: serde_json::Value,
) -> Result<serde_json::Value, JsErrorBox> {
    Err(JsErrorBox::generic("snapshot_op_unavailable"))
}

#[op2(fast)]
fn op_worker_failure(_state: &mut OpState, #[string] _code: String) {}

#[op2]
#[serde]
fn op_worker_body_read(
    _state: &mut OpState,
    #[serde] _capability: Capability,
    #[number] _sequence: u64,
    #[number] _maximum: usize,
) -> Result<BodyChunk, JsErrorBox> {
    Err(JsErrorBox::generic("snapshot_op_unavailable"))
}

#[op2]
#[serde]
fn op_worker_resource(
    _state: &mut OpState,
    #[serde] _capability: Capability,
    _handle: u32,
    #[number] _maximum: usize,
) -> Result<serde_json::Value, JsErrorBox> {
    Err(JsErrorBox::generic("snapshot_op_unavailable"))
}

#[op2]
fn op_worker_resource_write(
    _state: &mut OpState,
    #[serde] _capability: Capability,
    _handle: u32,
    #[buffer] _bytes: &[u8],
) -> Result<(), JsErrorBox> {
    Err(JsErrorBox::generic("snapshot_op_unavailable"))
}

#[op2]
#[buffer]
fn op_crypto_digest(#[string] _name: String, #[buffer] _data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    Err(JsErrorBox::generic("snapshot_op_unavailable"))
}
#[op2]
#[buffer]
fn op_crypto_random_bytes(_length: u32) -> Result<Vec<u8>, JsErrorBox> {
    Err(JsErrorBox::generic("snapshot_op_unavailable"))
}
#[op2]
#[string]
fn op_crypto_import_key(#[string] _options: String, #[buffer] _bytes: &[u8]) -> Result<String, JsErrorBox> {
    Err(JsErrorBox::generic("snapshot_op_unavailable"))
}
#[op2]
#[buffer]
fn op_crypto_export_key(_id: u32, #[string] _format: String) -> Result<Vec<u8>, JsErrorBox> {
    Err(JsErrorBox::generic("snapshot_op_unavailable"))
}
#[op2]
#[buffer]
fn op_crypto_sign(
    _id: u32,
    #[string] _algorithm: String,
    #[string] _hash: String,
    _salt: u32,
    #[buffer] _data: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    Err(JsErrorBox::generic("snapshot_op_unavailable"))
}
#[op2(fast)]
fn op_crypto_verify(
    _id: u32,
    #[string] _algorithm: String,
    #[string] _hash: String,
    _salt: u32,
    #[buffer] _data: &[u8],
    #[buffer] _signature: &[u8],
) -> Result<bool, JsErrorBox> {
    Err(JsErrorBox::generic("snapshot_op_unavailable"))
}
#[op2(fast)]
fn op_crypto_clear() {}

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
        op_crypto_clear
    ]
);

fn main() {
    println!("cargo:rerun-if-changed=../functions-runner-wasm/guest/starling-crypto.js");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is set"));
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set");
    let extensions = vec![
        deno_webidl::deno_webidl::init(),
        deno_web::deno_web::init(
            std::sync::Arc::new(deno_web::BlobStore::default()),
            None,
            false,
            Default::default(),
        ),
        deno_net::deno_net::init(None, None),
        deno_fetch::deno_fetch::init(Default::default()),
        functions_bridge::init(),
    ];
    let snapshot = deno_core::snapshot::create_snapshot(
        deno_core::snapshot::CreateSnapshotOptions {
            cargo_manifest_dir: Box::leak(manifest_dir.into_boxed_str()),
            startup_snapshot: None,
            skip_op_registration: false,
            extensions,
            extension_transpiler: None,
            with_runtime_cb: Some(Box::new(|runtime: &mut JsRuntimeForSnapshot| {
                let bootstrap_source = include_str!("src/bootstrap.js")
                    .replace("delete globalThis.Deno;", "")
                    .replace("delete globalThis.__bootstrap;", "");
                let guest_runtime = include_str!("../functions-guest/runtime.cjs");
                let starling_crypto = include_str!("../functions-runner-wasm/guest/starling-crypto.js")
                    .lines()
                    .skip(2)
                    .collect::<Vec<_>>()
                    .join("\n")
                    .replace("export function installCrypto", "function installCrypto");
                let bootstrap_source = format!(
                    "(() => {{ const module = {{ exports: {{}} }}; {{ {guest_runtime} }} const {{ actionContext, attachModuleClients, cryptoHashes, installDate, keyFormat, responseHeaders, uint32 }} = module.exports; const createInstallCrypto = ({{ digest, importKey, exportKey, sign, verify, randomBytes }}) => {{ {starling_crypto}; return installCrypto; }}; return {bootstrap_source}; }})()"
                );
                let bootstrap = runtime
                    .execute_script("worker:bootstrap", bootstrap_source)
                    .expect("execute runner bootstrap");
                deno_core::scope!(scope, runtime);
                let global = scope.get_current_context().global(scope);
                let key = v8::String::new(scope, "__functions_bootstrap")
                    .expect("allocate bootstrap global name");
                global
                    .set(scope, key.into(), v8::Local::new(scope, bootstrap))
                    .expect("save runner bootstrap callbacks");
            })),
        },
        None,
    )
    .expect("create runner startup snapshot");
    for path in snapshot.files_loaded_during_snapshot {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    fs::write(out.join("startup_snapshot.bin"), snapshot.output)
        .expect("write runner startup snapshot");
    println!("cargo:rerun-if-changed=src/bootstrap.js");
    println!("cargo:rerun-if-changed=../functions-guest/runtime.cjs");
}
