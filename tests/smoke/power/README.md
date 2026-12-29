# Test a disk primary through a forced shutdown

Run these drills on disposable fixtures. The tests use synthetic credentials, rows and private files. The VM has no network interface. A host socket on 127.0.0.1 forwards HTTP over virtio vsock. The guest points S3 at a closed loopback port. The host keeps the IDs and payloads from acknowledged requests so a restart cannot change the expected result.

## Simulate loss and concurrent writers

Use the native Konae binary, RustFS and mc. Run from the repository root.

```sh
python3 -B tests/smoke/with-rustfs.py python3 -Bu tests/smoke/disk-loss.py "$binary"
```

The drill keeps an independent authority while it destroys disposable data directories. It checks the same disk, a clone, a changed provider ID and a paused writer. It revokes an invitation and suspends an active session during the outage. After recovery, it checks that foreign, missing, incomplete and damaged records keep the service closed. Only one of two staged restores can take over. Count the rows lost since the last S3 cut separately from the access checks.

## Boot Linux on Apple silicon

The lab needs Virtualization.framework, Swift, codesign, Python 3, Rust and the aarch64-linux-musl cross compiler. The launcher uses a local ad hoc signature. It gives the guest a fresh 512 MiB image per disk. Only use the Python drivers to launch it. The guest formats its virtual disks on the first boot.

```sh
rustup target add aarch64-unknown-linux-musl
export CARGO_TARGET_DIR="$(mktemp -d)"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=aarch64-linux-musl-gcc
export CC_aarch64_unknown_linux_musl=aarch64-linux-musl-gcc
export AR_aarch64_unknown_linux_musl=aarch64-linux-musl-ar
export CXX_aarch64_unknown_linux_musl=aarch64-linux-musl-g++
CARGO_INCREMENTAL=0 OPENSSL_STATIC=1 cargo build --locked --manifest-path kernel-rs/Cargo.toml -p konae --features kernel/testing --target aarch64-unknown-linux-musl
lab="$(mktemp -d)/power"
tests/smoke/power/build.sh "$CARGO_TARGET_DIR/aarch64-unknown-linux-musl/debug/konae" "$lab"
python3 -Bu tests/smoke/disk-power.py "$lab/boot" "$lab/Image" "$lab/guest.cpio" --rounds 6
python3 -Bu tests/smoke/disk-power.py "$lab/boot" "$lab/Image" "$lab/guest.cpio" --mirror
python3 -Bu tests/smoke/disk-power.py "$lab/boot" "$lab/Image" "$lab/guest.cpio" --handoff
python3 -Bu tests/smoke/disk-power.py "$lab/boot" "$lab/Image" "$lab/guest.cpio" --under-load
```

The build script verifies the Alpine packages against [the pinned hashes](alpine.sha256). Set APK_CACHE to an absolute directory containing those packages to run offline. The mirror drill accepts `--clinic-source "$clinic/app"` for a local clinic schema and action declarations. It reads schema.sql and actions.json and calls patients.create and patients.get. The handoff test uses an APFS clone.

## Interpret the results

- The load test needs the Linux test build above. Never deploy this build. It flushes uncommitted pages and pauses before commit, then in another run pauses after commit before replying. Six other requests overlap each interruption. The interrupted action references a freshly uploaded private file. The test verifies its bytes and access policy before and after retrying the row. The host checks acknowledged writes after reboot and retries uncertain requests using a fixture action with a unique key. Applications must implement their own idempotency for retries.
- The default test calls VZVirtualMachine.stop after publication, account creation, suspension, uploads and database mutations. It checks ext4 journal recovery on each reboot, signs in again and compares every acknowledged row and file. It cancels completed transfers after reboot to free their quota. The host remains powered. Hardware caches and provider flush semantics need separate validation.
- The mirror test uses Linux md RAID1 on two fresh, identical, zero-filled images. It confirms both members are active, powers off the VM, removes the first image, assembles the second alone and verifies the data. Both images occupy one Mac. The degraded boot is an isolated recovery test. Restore redundancy before resuming normal service.
- The handoff test models one external controller. It stores the approved image device and inode outside the guest, passes an exclusive lock to the VM launcher and refuses a clone even after the first launcher exits. It suspends the launcher to test a failed health check, refuses concurrent attachment, then starts another VM after the first stops. The host lock cannot coordinate different machines. Test provider fencing on a separate deployment before allowing a live handoff.
