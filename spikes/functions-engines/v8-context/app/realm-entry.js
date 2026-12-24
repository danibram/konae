import './natives.js';
import * as web from '../../../../kernel-rs/functions-runner-wasm/guest/web.js';
import { dispatch } from '../../../../kernel-rs/functions-runner-wasm/guest/dispatch.js';
const { action, chunk, fail } = globalThis.__host;
delete globalThis.__host;
const { AbortController, AbortSignal, DOMException, Headers, Request, Response, ReadableStream, Blob, File, FormData } = web;
Object.assign(globalThis, { AbortController, AbortSignal, DOMException, Headers, Request, Response, ReadableStream, Blob, File, FormData });
const runtime = dispatch(action, () => ({ bytes: new Uint8Array(), done: true }), chunk, fail,
  undefined, web.bufferedResponse, web.requestFromHost);
let factory;
globalThis.__install = (value) => { factory = value; };
globalThis.__instantiate = () => { factory(); };
globalThis.__invoke = (input) => runtime.invoke(factory().handle, input, 1 << 20);
