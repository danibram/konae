# Wasmtime vendor record

This directory contains the published Wasmtime 38.0.4 crate from crates.io, without `.cargo_vcs_info.json`, `.cargo-ok`, `Cargo.lock` and `Cargo.toml.orig`. Every other file is byte-identical to the published archive except `src/runtime/component/component.rs`, which adds `Component::deserialize_open_file`. It is the component version of `Module::deserialize_open_file` and calls the same `Engine::load_code_file`.

The published archive SHA-256 is `f81eafc07c867be94c47e0dc66355d9785e09107a18901f76a20701ba0663ad7`.

The StarlingMonkey runner needs the method because its worker receives each prepared component as an inherited read-only descriptor and runs as a separate user that cannot open the cache path. Loading from the descriptor maps the native code from the file instead of copying it into anonymous memory, and lets Wasmtime build copy-on-write memory images from the same file without a memfd.

Only `kernel-rs/functions-runner-wasm/Cargo.toml` uses this copy, through `[patch.crates-io]`. Remove the copy when an upstream release has an equivalent method: pin that release, delete the patch section, update the runner's `Cargo.lock` with ordinary Cargo commands, and run the runner tests on macOS and Linux.
