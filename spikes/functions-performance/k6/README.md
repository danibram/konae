# Measure warm Functions with k6

Use a disposable Linux VM with Python 3.11 or newer, k6, and rootful Docker or Podman. The launcher owns two temporary app folders and changes their owner to UID 10001. It runs the standalone Kernel images on host loopback and trusts loopback as a proxy to model 8,000 visitors. Use trusted images and keep the VM private.

From the repository root, build a fresh synthetic app with Bun and Node.

```sh
bun install --frozen-lockfile
bash spikes/functions-performance/k6/fixture.sh /tmp/functions-bench
```

Pass a local Kernel image to check the fixture. The smoke run uses four accounts and two virtual users. Each case sends 16 warmup requests and 16 measured requests. These short runs check replies and storage. Use the timed profile for rates.

```sh
sudo python3 spikes/functions-performance/k6/run.py --smoke /tmp/functions-bench kernel:candidate
```

For a paired comparison, pass the baseline first. Use `--engine podman` for Podman. The default ports are 18787 and 18788. Set `--port` to change the first one.

```sh
sudo python3 spikes/functions-performance/k6/run.py /tmp/functions-bench kernel:base kernel:candidate > comparison.json
```

Each image gets its own database and 512 test accounts. The launcher measures eight rounds per case, alternating which image runs first. Each round uses eight virtual users in a closed loop for two seconds of warmup and five seconds of measurement. A POST carries a 200-byte value. The plain handlers return a fixed answer or the length of that value. Data reads return ten public rows or two rows belonging to the caller. The response sizes differ. All reads run before the first measured writes.

The launcher rejects redirects, wrong bodies, dropped iterations, incomplete requests and writes that stored the wrong rows. A failed run exits without a report. The JSON includes image IDs, per-round counts and latency, median requests per second and the median of paired rate ratios. The launcher keeps session cookies in its temporary directory.

This measures HTTP throughput on local disk. It shares CPUs with k6, does not detect generator saturation and does not measure CPU time or memory. Compare runs on an otherwise idle machine. A handler that does more work, a different worker limit or a remote store changes the result.
