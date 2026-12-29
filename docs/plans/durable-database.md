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

Use the serving Kernel from the repository root with `rustfs` and `mc` on PATH. The harness creates a fresh loopback bucket per invocation. Both probes use synthetic accounts and a private app.

```sh
cargo build --locked --manifest-path kernel-rs/Cargo.toml -p konae
binary="${CARGO_TARGET_DIR:-kernel-rs/target}/debug/konae"
python3 tests/smoke/with-rustfs.py python3 tests/smoke/durable-demand.py "$binary"
python3 tests/smoke/with-rustfs.py python3 tests/smoke/durable-interruptions.py "$binary"
```

The selective probe checks the installation, a sibling app, identity, usage, secrets and business data. It permits duplicate request IDs in the fixture so a replay would add a visible row. It checks background recovery before the next request, rejection of a late PUT, a successful PUT whose reply and read-back were lost, and a clean restart.

In one local run the interruption probe measured 1.103 s, 0.895 s and 0.973 s after reopening the proxy following outages of 5 s, 30 s and 120 s respectively. The timer includes a new sign-in, a private query, a confirmed write, another query and a private download. The probe expires the read window before blocking S3. These times describe this fixture. A cold download or reconstruction of a larger database can take longer.

## Further work

Keep the writer's recovery state, lease state and transaction guard transitions in one place. A future database API should return the verified generation with each handle and declare required stores once per operation. Independent cold opens must reserve unavailable paths before serving any request. Otherwise a direct SQLite open could create a second unprotected database at the missing path. Test cold starts, eviction, account revocation and exports together before making that change.

### Reduce the cost of a confirmed write

Since 0.32.0 an app's business database keeps its WAL tail in the head. [ADR 0018](../adr/0018-s3-holds-the-confirmed-sqlite-history.md#keep-the-active-wal-tail-in-the-head) describes the write path, and [the prototype measurements](evidence/confirmed-writes-2026-12-27.md) explain the choice. These tests cover what the prototype left open.

| What must hold | Test |
| --- | --- |
| With an active lease, a small commit sends one conditional PUT. Its row survives a killed Kernel. | `tests/smoke/inline-history.py` |
| A commit larger than the tail recovers whole. The next small commit also recovers if S3 loses the reply to a segment or head PUT. | `a_small_commit_after_a_split_one_keeps_its_lease_during_slow_transfers` |
| If the process stalls past its lease after uploading a segment, the database keeps the previous commit. | `a_writer_that_stalls_during_an_upload_never_names_that_segment` |
| Either the delayed head PUT wins or the recovery does. The app never shows a row that S3 refused. | `tests/smoke/durable-demand.py` and `a_delayed_claiming_put_and_its_recovery_agree_on_one_history` |
| Buckets created by 0.29.1 and 0.31.0 open without conversion. Classic and v3 copies verify without a request to the live bucket. Verifying a point sends only GET and HEAD requests. | `tests/smoke/inline-history.py` with `--reader` and `--layout1` |
| A point restores its rows and private files on an empty volume after later writes and two sweeps. | `tests/smoke/inline-history.py` and `inline_point_survives_sweeps_snapshot_and_restart` |
| A sweep deletes nothing if a WAL segment is missing, even when an older copy covers part of its range. | `old_inline_tail_cannot_hide_a_missing_middle_segment` |

Two checks are still open.

- Take a restore point in the bucket, suspend an account and restore the point on an empty volume. The account must stay suspended. `tests/copy-restore.integration.test.ts` and `a_restore_applies_the_revocation_record_or_holds_without_it` check this for copies. No test checks it for a point.
- Run release builds of 0.31.0 and a later version against the same S3 provider, host, region and bucket layout. Record PUT counts and p50 and p95 latency for single writes and bursts.
