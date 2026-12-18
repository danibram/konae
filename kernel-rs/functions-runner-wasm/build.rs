fn main() {
    println!("cargo::rustc-check-cfg=cfg(wasmtime_open_file)");
    println!("cargo::rerun-if-env-changed=KONAE_WASMTIME_OPEN_FILE");
    if std::env::var("KONAE_WASMTIME_OPEN_FILE").as_deref() == Ok("1") {
        println!("cargo::rustc-cfg=wasmtime_open_file");
    }
}
