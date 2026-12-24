import { AbortController, AbortSignal, DOMException, Headers, Request, Response, ReadableStream, Blob, File, FormData }
  from '../../../../kernel-rs/functions-runner-wasm/guest/web.js';
Object.assign(globalThis, { AbortController, AbortSignal, DOMException, Headers, Request, Response, ReadableStream, Blob, File, FormData });
export { handler } from './handler.js';
