# A durable database opens on demand

## What the person sees

Opening a private record needs a current deployment, a valid session and the data the action reads. A failure to refresh an unrelated usage counter should leave that record accessible. A failure to verify the session must block the record. A cold start can cost a download. Concurrent callers should share that work.

On save, the UI shows "Saving" until the database confirms the change. If confirmation times out after SQLite commits, the UI should say "We could not confirm the change". A future action receipt, stored under a stable request ID in the same transaction, would let the UI check the result after reconnecting. Never repeat a mutation or send a notification to find out whether it happened.

## Who decides

The installation routes requests. The app supplies its published rules and authorizes the caller. Each database owns its local image, connections, verified read window, writer lease and recovery. A handle identifies the installation, app, database role and generation. An old handle must fail after a change of owner. Keep the existing authenticated app cut for files and rules. A database commit does not imply a transaction across stores.

1. Open once per database. Verify the snapshot and WAL against the authenticated head before lending a connection. Use a local copy only when its history matches.
2. Check the dependencies before replying. A verified image can serve reads within its window. When the window expires, a failed check refuses the read. The next request can check again. A request that consumes a secret, a quota or a Signal must still verify that store. Administrative operations that need the whole app check all four stores.
3. Claim the writer with a conditional head update. Idle stores need no periodic PUT. A subsequent write must prove it can still claim the same history. A maintenance command can acquire an expired lease, so drain the serving Kernel before running it.
4. Hold readers out while SQLite commits and the writer publishes the encrypted WAL. Acknowledge only through the confirmed head. Grouped writes can cover multiple segments. Only the published prefix survives.
5. On uncertain publication, quarantine the local image. Drain open transactions. Accept only the exact old version, an outstanding renewal or the exact proposed head. Seal the selected history with a conditional update before rebuilding. This prevents a delayed PUT from changing the result. A failed check keeps the database closed. A successor or conflicting history fences the old writer.
6. Restore verified pages under exclusive access. Reopen admission after checking the head again. Never infer success from the local WAL. The next request can do this work without a process restart.

## Boundaries

S3 remains the authority. An outage longer than the read window stops affected reads. Writes require confirmation even during a short outage. Continued writes without S3 would require another durable authority and an explicit failover protocol.

Independent cold opens, automatic client receipts and a single transaction across stores are outside this first change. Keep structural changes such as app replacement fenced when their outcome is unknown. Check recovery with disposable data, including a failed upload, a lost response after a successful PUT, a competing owner, a private read during a usage outage and a clean restart.

## Local verification

Use the serving Kernel from the repository root with `minio` and `mc` on PATH. The harness creates a fresh loopback bucket per invocation. Both probes use synthetic accounts and a private app.

```sh
cargo build --locked --manifest-path kernel-rs/Cargo.toml -p konae
binary="${CARGO_TARGET_DIR:-kernel-rs/target}/debug/konae"
python3 tests/smoke/with-minio.py python3 tests/smoke/durable-demand.py "$binary"
python3 tests/smoke/with-minio.py python3 tests/smoke/durable-interruptions.py "$binary"
```

The selective probe checks the installation, a sibling app, identity, usage, secrets and business data. It permits duplicate request IDs in the fixture so a replay would add a visible row. It checks background recovery before the next request, rejection of a late PUT, a successful PUT whose reply and read-back were lost, and a clean restart.

In one local run the interruption probe measured 1.103 s, 0.895 s and 0.973 s after reopening the proxy following outages of 5 s, 30 s and 120 s respectively. The timer includes a new sign-in, a private query, a confirmed write, another query and a private download. The probe expires the read window before blocking S3. These times describe this fixture. A cold download or reconstruction of a larger database can take longer.

## Further work

Keep the writer's recovery state, lease state and transaction guard transitions in one place. A future database API should return the verified generation with each handle and declare required stores once per operation. Independent cold opens must reserve unavailable paths before serving any request. Otherwise a direct SQLite open could create a second unprotected database at the missing path. Test cold starts, eviction, account revocation and exports together before making that change.

### Reduce the cost of a confirmed write

[The latency trials](evidence/confirmed-writes-2026-12-27.md) used a prototype from before the current bucket layout. Keep the [confirmation rule](../adr/0018-s3-holds-the-confirmed-sqlite-history.md#authoritative-wal-history-and-conditional-head) throughout any follow-up. Acknowledge only when the conditional write succeeds or a read proves the exact proposal won.

1. Measure the released Kernel and the candidate on the same host with the same S3 region and layout. Alternate runs with fresh connections. Record individual writes, staggered arrivals, bursts, the first and last replies, p95, failed requests and PUT counts. Try adaptive batching only after measuring queue depth. An idle writer should start immediately.
2. Before writing a new head format, teach every reader to validate its size, digest, commit range and ancestry. Test recovery from a cached image whose last commit falls inside an extended segment. Replay only the missing commits. Reject gaps and conflicts. Keep a way to drain the embedded tail to a normal segment and reopen with the previous Kernel before rollback. After rollback, use that Kernel to verify and restore a point captured while the tail was embedded.
3. For an independent copy, try writing the captured tail as an immutable segment before publishing the copy manifest. Preserve the exact captured sequence even if the live writer advances. Restore classic and v3 copies in both upgrade directions without access to the source bucket. A failed upload must leave the last complete copy available.
4. For layout 2, preserve sequence-prefixed segment names. Teach the sweep which bytes a live or retained head holds itself and which previous object it needs. Keep a point, extend the WAL, rotate the snapshot and run two sweeps. Verify the point with read-only credentials and check for zero writes to the source. Restore to an empty volume and compare rows, accounts, files and revocations. Remove a middle segment and leave an orphan with the same final sequence. Require the sweep to stop without deleting anything, even when the object count looks right.
5. Interrupt the writer before and after the conditional PUT, lose the reply and race a replacement writer. A reader admitted during publication may see the previous confirmed state only while its checks remain valid. Check actor isolation, lease expiry and refusal after a competing writer wins.
