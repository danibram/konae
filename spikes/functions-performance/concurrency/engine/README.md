# Rebuilding the StarlingMonkey heap experiment

These patches target temporary copies inside the Linux benchmark container. The release preparer still requires the engine digest pinned in its build script.

The stock adapter copies a sequence of Wasm instructions from the pinned engine to collect garbage every 32 stream operations. Rebuilding the same sources moved that sequence. The experiment adds an explicit full collection to the engine instead. The preparer looks up the function, removes its export and calls it at the same interval. Both the rebuilt control and the candidate use this change.

Use ComponentizeJS at `5be3a668d3c0612adf93592cbc8b91d4a6190c9d` with its StarlingMonkey submodule at `9dda8ba7fcda2e17c6795d402f0478cf4c1f7f37`. Apply the patches in separate source trees with the following commands. Set `component` to the ComponentizeJS checkout, `konae` to a disposable copy of Konae and `experiment` to this directory.

```sh
patch -d "$component/StarlingMonkey" -p1 < "$experiment/checkpoint.patch"
patch -d "$konae/kernel-rs/functions-prepare" -p1 < "$experiment/streaming.patch"
```

Build the `starlingmonkey_embedding` target with CMake in release mode. In the disposable preparer copy, point the engine path at the rebuilt Wasm file and pin its SHA-256 digest. Keep separate caches for each build. Use the same Kernel, worker and app across trials.

## Candidate and diagnostics

Start both builds from the control with the explicit GC checkpoint. Apply only one of these patches to each copy.

- `nursery.patch` sets the nursery minimum to 64 KiB and maximum to 128 KiB during pre-initialization. It resets both parameters to their defaults before the final full collection. This is the HTTP candidate.
- `profile.patch` records GC counters at context creation, after installing standard classes, before the final collection and after it. Use this build only to measure synthetic bundles. It writes the counters to Wizer's stderr. It restores saved parameter values before collection.

The [raw counters](heap.tsv) use the pinned engine's `JSGC_BYTES` and `JSGC_NURSERY_BYTES` parameters. The latter is the current nursery capacity. These numbers do not measure worker RSS or the bytes written by active Wasm data segments.

The profiler reads `KONAE_HEAP_TRIAL` inside Wizer. The preparer clears the environment before launching Wizer, so the diagnostic build must explicitly forward that variable and capture stderr on success. The release preparer never reads this variable.

| Trial | Change during preparation |
| --- | --- |
| normal | Full collection with the upstream defaults |
| small | Use the smaller nursery bounds |
| shrink | Request a shrinking collection |
| twice | Request one more shrinking collection |
| lazy | Allow lazy parsing |
| tenure | Disable the nursery when creating the context. The script loader re-enables it before the final collection. |

Concatenate the trial names to combine settings. For example, `smallshrink` uses the smaller nursery followed by a shrinking collection. The test with `shrinktwice` requests two shrinking collections.
