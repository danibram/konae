# Measure Konae Functions and Next.js

This fixture compares the same Hono handlers in Konae Functions and a production Next.js Route Handler. Use release builds of the Kernel, Wasm runner, and preparer from the same commit. The runner uses the macOS loopback development policy. See [Functions performance](../../docs/architecture/functions-performance.md) for the native Linux worker checks.

Create an empty directory for the Next.js build. Copy `next/` into it and copy `records.mjs` into its root. Run `npm ci` and `npm run build` there with Node.js 26.0.0. From the Konae checkout, run the fixture with the paths to that build and the three Konae executables.

```sh
python3 spikes/functions-next/run.py \
  --kernel /path/to/kernel \
  --runner /path/to/konae-functions-runner-wasm \
  --preparer /path/to/konae-functions-prepare \
  --next-build /path/to/built-next-fixture \
  --out /tmp/functions-next-default.json
```

Run it again with `--profile tuned --out /tmp/functions-next-tuned.json` to measure 24 concurrent record requests with four Konae worker slots and 32 admissions per Deployment. Run `python3 spikes/functions-next/summarize.py /tmp/functions-next-default.json /tmp/functions-next-tuned.json` to reduce the samples.

The fixture creates and removes an isolated installation. It signs up 48 synthetic accounts through the Kernel and copies that identity database to the Next.js fixture. The driver checks each read against the expected rows for that actor. It reads back committed writes and checks the size and SHA-256 of each stored file after timing. The two builds bind to loopback. The Kernel trusts that loopback proxy so the driver can model separate anonymous clients while retaining per-client limits. The reports contain timings and counts.
