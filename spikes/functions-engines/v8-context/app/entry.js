import './natives.js';
import * as web from '../../../../kernel-rs/functions-runner-wasm/guest/web.js';
import { dispatch } from '../../../../kernel-rs/functions-runner-wasm/guest/dispatch.js';
import { handler } from './globals.js';

const { action, chunk, fail } = globalThis.__host;
delete globalThis.__host;
const runtime = dispatch(action, () => ({ bytes: new Uint8Array(), done: true }), chunk, fail,
  undefined, web.bufferedResponse, web.requestFromHost);
globalThis.__invoke = (input) => runtime.invoke(handler, input, 1 << 20);
