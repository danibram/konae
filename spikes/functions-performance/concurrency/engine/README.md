# Rebuilding the StarlingMonkey heap experiment

These patches target temporary copies inside the Linux benchmark container. The release preparer still requires the engine digest pinned in its build script.

The stock adapter copies a sequence of Wasm instructions from the pinned engine to collect garbage every 32 stream operations. Rebuilding the same sources moved that sequence. The experiment adds an explicit full collection to the engine instead. The preparer looks up the function, removes its export and calls it at the same interval. Both the rebuilt control and the candidate use this change.

Use ComponentizeJS at `5be3a668d3c0612adf93592cbc8b91d4a6190c9d` with its StarlingMonkey submodule at `9dda8ba7fcda2e17c6795d402f0478cf4c1f7f37`. Apply the patches in separate source trees with the following commands. Set `component` to the ComponentizeJS checkout, `konae` to a disposable copy of Konae and `experiment` to this directory.

```sh
patch -d "$component/StarlingMonkey" -p1 < "$experiment/checkpoint.patch"
patch -d "$konae/kernel-rs/functions-prepare" -p1 < "$experiment/streaming.patch"
```

Build the `starlingmonkey_embedding` target with CMake in release mode. In the disposable preparer copy, point the engine path at the rebuilt Wasm file and pin its SHA-256 digest. Keep separate caches for each build. Use the same Kernel, worker and app across trials.
