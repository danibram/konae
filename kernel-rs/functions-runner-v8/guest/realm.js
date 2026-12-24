import { fireTimer, nextTimer, resetTimers } from './platform.js';
import { queueStreamsWith } from './streams.js';
import { hostRuntime, initializationFailed, resetRuntime, restrictAbortSignalTimeout } from '../../functions-runner-wasm/guest/starling-runtime.js';
import * as web from '../../functions-runner-wasm/guest/web.js';
import { audit, harden, shareBindings } from './harden.js';

restrictAbortSignalTimeout(web.AbortSignal);
const { AbortController, AbortSignal, Blob, DOMException, File, FormData, Headers, ReadableStream, Request, Response } = web;
Object.assign(globalThis, {
  AbortController, AbortSignal, Blob, DOMException, File, FormData, Headers, ReadableStream, Request, Response,
});
delete globalThis.__host;

function start(app, input, limit) {
  return hostRuntime(app, web.bufferedResponse, web.requestFromHost).handle(input, limit);
}

// V8 installs or completes these globals when it restores the snapshot, so they can only go afterwards.
// The worker calls this once in every realm, before any app code runs.
function open() {
  shareBindings(globalThis.__bindings);
  for (const name of ['WebAssembly', 'SharedArrayBuffer', 'Atomics', 'FinalizationRegistry', '__realm', '__bindings']) delete globalThis[name];
  queueStreamsWith(globalThis.queueMicrotask);
}

function shared() {
  const restoreGlobals = harden();
  return () => {
    resetRuntime();
    resetTimers();
    return restoreGlobals();
  };
}

globalThis.__realm = { open, start, nextTimer, fireTimer, initializationFailed, audit, harden: shared };
