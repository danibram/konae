# Installation copy format v3

Format v3 is an experimental installation copy made of encrypted blocks that later copies reuse. This page covers its settings, restore and format.

A new installation with synchronous S3 storage records [restore points](../operate.md#restore-points-in-the-bucket) by default. These point to live history in the same bucket. A v3 repository stores its own blocks. Test it on an isolated installation alongside the [existing copy targets](../operate.md#copies-to-other-destinations).

The installation worker writes a v3 block repository from the same staged cut as a directory v1 or S3 v2 copy. The Kernel still compacts its private SQLite images with `VACUUM INTO` before publication, including identity and secrets. An internal backup payload or a file in an app's sources keeps its original bytes.

## Run the candidate

1. **Generate a repository ID.** Generate a separate random 128-bit ID for each new repository, for example with `openssl rand -hex 16`. Keep each ID with the repository when you move it.
2. **Set one or both destinations.** In an isolated installation, set either destination or both.

   | Setting | Value |
   | --- | --- |
   | `KONAE_COPY_V3_DIR` | An absolute directory ending in `copies-v3/<id>`, outside both the live data tree and the legacy copy tree |
   | `KONAE_COPY_V3_S3` | A second ID. The writer uses `copies-v3/<id>/` in the configured copy bucket |
   | `KONAE_COPY_SECRET` | The existing installation copy secret, at least 32 bytes. Keep it stable for the revocation record |
   | `KONAE_COPY_V3_SECRET` | The active data secret, at least 32 bytes. It defaults to the installation copy secret |
   | `KONAE_COPY_V3_PREVIOUS_SECRETS` | A JSON array of earlier data secrets. Supply these from custody to read points made before a rotation |

3. **Check each target.** Each target reports its own result under `/_konae/health`. The v3 names are `directory-v3` and `s3-v3`.

`KONAE_COPY_DIR` selects directory copies. `KONAE_COPY_S3` selects points on layout 2 and bucket copies on layout 1 or local storage. Directory, bucket and v3 copies share one capture. The worker records layout 2 points separately, without staging the files.

After publication the worker prunes expired points and collects unreachable blocks. See [Pruning and recovery permissions](../recovery-drill.md#pruning-v3-copies).

These copy destinations predate `KONAE_STORAGE_*`. They do not enable recovery of the latest confirmed installation state. See [installation storage and its current limits](../operate.md#installation-storage-in-s3) before changing an existing destination.

## Restore a point

1. **Prepare a clean volume.** Set `KONAE_DATA_DIR` and supply the keys.
2. **Name the source.** For S3, supply `KONAE_COPY_S3_BUCKET`, `KONAE_COPY_S3_ENDPOINT` and its keys, or the legacy shared `KONAE_S3_*` settings. The `s3://` URL names the bucket and prefix to read. These commands restore into a local volume. With `KONAE_STORAGE_*` set, restore updates the existing S3 repositories. [Restore an earlier S3 copy](../operate.md#restore-an-earlier-s3-copy)
3. **Restore the point.** Select the repository root and the point. Both operator binaries use the same reader.

```sh
konae restore --from "$KONAE_COPY_V3_DIR" --copy "$point" --require-revocation "$witness"
konae restore --from "s3://${KONAE_COPY_S3_BUCKET:-$KONAE_S3_BUCKET}/copies-v3/$KONAE_COPY_V3_S3/" --copy "$point" --require-revocation "$witness"
```

The witness is optional. It is the SHA-256 of one signed revocation entry in that repository, held independently after the cut. Restore verifies that the entry is present and that it changes the restored account or API key.

Without a witness, restore checks the entries the repository returns. A valid MAC on one entry cannot detect that a different entry is missing.

## Objects and points

| Repository location | Encoding |
| --- | --- |
| `points/<UTC copy ID>` | Four ASCII bytes `KCP3`, a random 12-byte nonce, then AES-256-GCM ciphertext and its 16-byte tag. The whole envelope must fit in 4 MiB |
| `objects/<address>` | AES-256-GCM ciphertext and its 16-byte tag. The address contains 64 lowercase hexadecimal digits |
| `users/<UUID>` and `collectors/<UUID>` | S3 reservation keys. Their presence protects active operations until release |
| `revocations/started.json` and `revocations/<entry name>` | JSON with a hexadecimal HMAC. The MAC covers the repository ID, file name and record |

The manifest plaintext is UTF-8 JSON. It carries `version: 3`, `repository`, `copyId`, `createdAt` in Unix milliseconds, `pagesPerObject` and `files`.

Each file supplies its relative `path`, byte `size`, hexadecimal plaintext `sha256`, nullable `pageSize` and an ordered `objects` array. The writer sorts files by path. A reference names the entire object in the same repository. Its array index determines its byte offset. Restoring a point requires its own manifest and those objects.

For SQLite, the writer reads bytes 16 and 17 of the header as a big-endian page size. The value 1 means 65,536. SQLite accepts powers of two from 512 through 65,536.

The installation packs 16 consecutive pages per object. The format accepts 1 through 64 pages per object. Other files use 1 MiB objects and `pageSize: null`. The last object carries the remaining bytes. SQLite images must end on a page boundary. Empty ordinary files have zero references. Reordering references changes the reconstructed file hash.

A changed page replaces its containing object. Larger groups reduce HEADs and GETs and upload more data for scattered writes. The writer reads every staged byte on every run.

S3 reuse checks the length and stored SHA-256 of the deterministic ciphertext with HEAD. When a provider omits the checksum, the writer compares the bounded GET body. New PUTs request SHA-256 validation and use `If-None-Match: *`.

Directory publication syncs a temporary file and hard-links it under its final name. The writer compares stored block bytes and publishes the manifest last. A retry of the same point verifies an existing manifest. A conflicting manifest or block fails the attempt.

Remote readers and writers register under `users/` before checking `collectors/`. Collectors register before checking both groups. The object store must make a completed reservation write visible to the next LIST.

## Keys and rotation

The installation derives the format secret from the UTF-8 string `v3/<ledger key fingerprint>/<data secret>`. The fingerprint is the existing lowercase hex v1 key check. The standalone crate takes its format secret directly.

HKDF-SHA256 extracts it with salt `konae-copy-v3`. Each expansion yields 32 bytes. Its info is the ASCII repository ID followed immediately by the literal label `address`, `block` or `point`.

- The address is HMAC-SHA256 of the plaintext under the address key. Equal plaintext can share an object within one repository and key epoch.
- The AES block key is HMAC-SHA256 under the block key material over the ASCII address. The nonce is twelve zero bytes. Each distinct plaintext gets its own AES key through its keyed address. Repeated plaintext encrypts to the same bytes. This construction relies on collision resistance of the full 256-bit address. The address is the associated data.
- The manifest AES key is HMAC-SHA256 under the point key material over the ASCII copy ID. Each seal draws a fresh nonce from the OS. The copy ID is the associated data. The reader also checks the encrypted repository ID and timestamp.
- The Kernel signs the v3 revocation marker and entries with the installation's existing revocation MAC key. The message is compact JSON for the array `["v3 record",repository,name,record]` with sorted object keys and the MAC field omitted. An entry copied between repositories fails verification.

Rotate the data secret in place. Keep the previous value in custody until every point that needs it has expired.

If the first epoch used the default, its historical data secret is the original value of `KONAE_COPY_SECRET`. Supply old values through `KONAE_COPY_V3_PREVIOUS_SECRETS` while the current value stays active.

New objects use the new epoch. Reading an old manifest selects its authenticating key for every referenced object. The stable revocation key verifies suspensions recorded after rotation on both destinations.

The collector authenticates every listed root before deleting expired manifests. Keep a historical key available until the last manifest from its epoch has been removed. An unreadable root stops pruning for that destination. Rotating the installation revocation secret requires a separate ledger transition. The v3 data rotation described here keeps that secret in service.

## For people who change Konae

[Executable format vectors](../../kernel-rs/backup/src/blocks/tests.rs) · [Format measurements](../../kernel-rs/backup/block-measure.py) · [Installation and rotation trial](../../tests/smoke/block-copies.py)

### Repeat the lab

Run these commands from the checkout root on macOS. Put [RustFS and `mc`](../../README.md#tests) on PATH. Set `LAB` to the directory containing the `slow-s3` proxy. Set `BASELINE` to the directory holding the released af1a897 binaries.

The format trial uses macOS `time -lp` for peak RSS, Darwin's per-process disk counters, Python 3.11 or later with SQLite, and two local executables built with Rust 1.91.0. Cargo needs its locked dependencies available offline. The installation and compatibility trials also need the two operator binaries and the `catalog` example.

```sh
export RUSTUP_TOOLCHAIN=1.91.0 CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 TOKIO_WORKER_THREADS=2
export CARGO_TARGET_DIR="$PWD/kernel-rs/target"
cargo build --manifest-path kernel-rs/Cargo.toml --offline --locked --bins --examples
cargo test --manifest-path kernel-rs/Cargo.toml --offline --locked -p konae-backup --features s3
python3 tests/smoke/with-rustfs.py cargo test --manifest-path kernel-rs/Cargo.toml --offline --locked -p kernel --lib copies::
python3 tests/smoke/with-rustfs.py cargo test --manifest-path kernel-rs/Cargo.toml --offline --locked -p kernel --lib recovery::
python3 tests/smoke/with-rustfs.py python3 kernel-rs/backup/compatibility.py --bin-dir "$CARGO_TARGET_DIR/debug" --baseline-bin-dir "$BASELINE" --mc "$(command -v mc)" --require-s3
marker_dir=$(mktemp -d)
python3 tests/smoke/with-rustfs.py "$LAB/slow-s3" --kib-per-second 128 --marker "$marker_dir/transfer" python3 tests/smoke/block-copies.py --binary "$CARGO_TARGET_DIR/debug/konae" --mc "$(command -v mc)" --marker "$marker_dir/transfer" --require-s3
unlink "$marker_dir/transfer" && rmdir "$marker_dir"
python3 tests/smoke/with-rustfs.py python3 kernel-rs/backup/block-measure.py --driver "$CARGO_TARGET_DIR/debug/examples/block-format" --meter tests/smoke/s3-measure.py --require-s3
```

The RustFS wrapper starts a loopback server, creates fresh credentials and an empty `konae-test` bucket, and configures the `lab` alias for `mc`. It passes `KONAE_TEST_S3_ENDPOINT`, `KONAE_TEST_S3_BUCKET`, `KONAE_TEST_S3_ACCESS_KEY` and `KONAE_TEST_S3_SECRET_KEY` to its child.

The slow proxy forwards traffic to that server and creates its marker after 64 KiB on a connection. The test kills the writer at that marker. It checks the destination for zero published points, then starts the installation again.

Running either trial without S3 prints `SKIP S3 destination`. The `--require-s3` flag makes an omission fail the run.

The meter routes one command through a loopback proxy. It preserves the command's output and appends one JSON line with `processExit`, elapsed `seconds` and `s3ProxyCounters`. The counters include requests by HTTP method, request body bytes in `receivedBytes` and response body bytes in `sentBytes`. They exclude headers and traffic from other processes.

The measurement script fixes the random seed and runs seven SQLite states at 4, 16 and 64 pages per object. It deletes the source before restoring each point into a fresh directory. It compares the whole-file hash with a digest taken before publication, runs SQLite integrity checking and counts the rows.

Each phase has a separate process. Logical byte counts cover inventory, staged input, repository objects, manifests and reconstructed output. The Darwin counters report disk I/O charged to the measuring process and can remain zero for cached reads. Capture barriers, compaction, service startup and account reconciliation run in the separate installation trial.

## Read next

- [Operate an installation](../operate.md#data-directory-and-copies)
- [Rehearse loss of the installation volume](../recovery-drill.md)
- [Installation store inventory](./store-inventory.md)
