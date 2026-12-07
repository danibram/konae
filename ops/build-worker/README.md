# Run the Konae build worker

Run one worker beside the installation on Linux. Use cgroup v2 with the CPU, memory
and PID controllers and `cgroup.kill`. Install non-setuid bubblewrap at
`/usr/bin/bwrap`. The service user needs user namespaces and a private mount
namespace. The systemd unit delegates cgroups and lets the supervisor mount
quota-limited tmpfs volumes. The launcher drops the mount capability before
starting bubblewrap and gives the CLI a fresh environment.

## Install

1. Put the installation's Rust binary at `/usr/local/bin/konae` and the matching
   release CLI for the host at `/usr/local/lib/konae/build-cli`. Use the release
   manifest and verified toolchain cache at `/usr/local/share/konae/build-cache`.
   To populate an empty cache on a staging host, run the matching CLI with
   `KONAE_CACHE_DIR=/usr/local/share/konae/build-cache` and
   `build-profile --json --verify-toolchain`. Confirm `toolchainVerified: true`
   and give the service user read access to that cache. Keep the executable
   and cache under operator ownership.
2. Create `/var/lib/konae/builds` with mode 0700 and the Kernel service UID and
   GID. The unit assumes a service user and group named `konae`. Adjust
   `BindPaths` and `InaccessiblePaths` in a drop-in for a different installation
   path. The unit projects only this directory into its view of the store.
3. Install `konae-build-worker.service` in `/etc/systemd/system/` and start it
   with `systemctl start konae-build-worker`. The service runs
   `/usr/local/bin/konae build-worker`. For an SELinux host, install the executable
   on a filesystem with an executable label and restore the expected labels.
4. Set `KONAE_MANAGED_BUILDS=1` on the Projects server when the installation is
   ready for managed builds. The control affects admission. The worker keeps
   its own admission flag enabled so it can finish work already in the store.
5. Set `KONAE_REVIEW_DOMAIN` on the Projects server to a dedicated wildcard
   suffix outside the owner and published app hosts. Route the wildcard's
   HTTPS traffic to Projects. A loopback installation can use
   `review.localhost` over HTTP. If the suffix overlaps an assigned app
   address, Projects logs that review is unavailable and continues serving
   the app. Choose an unused suffix and restart Projects.

The same job database is visible to both processes as
`$KONAE_DATA_DIR/builds/jobs.sqlite`. The worker writes its profile after
`build-profile --json --verify-toolchain` succeeds inside a quota-limited
sandbox. It repeats preflight after eight seconds and refreshes the heartbeat
on success. Projects considers a profile fresh for 30 seconds. A DNS lookup
error or preflight timeout during a periodic check pauses admission until a
check passes. Active jobs keep their existing limits and can finish. A registry
answer with a non-public IPv4 address or without an IPv4 address, a changed
profile, or a containment failure stops the worker.
Owner MCP exposes readiness as `session_inspect.buildWorkerAvailable`.
Systemd reports the process state.

The service needs DNS and TCP to the public npm registry. A private Unix socket
relays each job's npm connections to a pinned public IPv4 address on port 443.
The CLI checks the registry name and performs TLS inside npm. Its build guest
runs without a network backend. Each job gets a 2 GiB tmpfs with 131,072 inodes,
a 2 GiB host memory limit without swap, a 128-task host limit, one CPU, and a
five-minute deadline. The guest profile requires 1 GiB of RAM and 128 processes.
The relay permits 4,096 connections with up to 32 active, 256 MiB down and
16 MiB up. Budget at least 5 GiB for two jobs and their supervisor.

## Check service state

Check `journalctl -u konae-build-worker` for preflight failure. Build admission
requires writable delegated `cpu.max`, `memory.max`, `memory.swap.max`,
`pids.max` and `cgroup.kill`, a private quota filesystem and the matching
verified cache. The worker removes stale job cgroups and scratch volumes on
startup before recording readiness. It reports a lost worker when the old
lease expires.

Use a disposable installation for the Linux checks. Queue two builds under
different owners, observe both outputs, cancel one with a child active and
confirm that its cgroup empties and its scratch volume disappears. Read both jobs
by cursor and confirm one cancellation and one success. Restart the worker
during a build and wait for the lease to expire. Read the resulting
`worker_lost` terminal and check that the job has no artifact reference.
