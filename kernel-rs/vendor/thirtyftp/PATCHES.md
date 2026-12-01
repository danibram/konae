# ThirtyFTP vendor record

This directory contains the published ThirtyFTP 0.1.2 crate from crates.io. The manifest changes `rust-version`, from `1.96` to `1.91`; the source compiles with Rust 1.91.

The published archive SHA-256 is `2b178a77469ae5fa8d78b252b80b6352361e158e50d18a59dc28f048ed7ed4e5`.

The source adds two default Backend hooks. `login_requires_tls` resolves a username before USER requests a password. `user_requires_tls` keeps authenticated data connections private. The session combines that policy with `Config.require_tls`, refuses PROT C when required, and checks it on every data command. Rejected USER commands clear any earlier pending login. Konae exercises these changes with real FTP and FTPS clients in `kernel/src/ftps/transport_tests.rs`.

Remove this copy when an upstream ThirtyFTP release declares Rust 1.91 or earlier and supports these per-user transport checks. Change `kernel-rs/kernel/Cargo.toml` back to that exact crates.io release, update `Cargo.lock` with ordinary Cargo commands on Rust 1.91, compare the replacement `src/` tree with the vendored tree, then remove `kernel-rs/vendor/thirtyftp` and this record. Do not keep this manifest edit after upstream supports the shared toolchain.
