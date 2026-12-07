const unenv = (name) => `export * from "unenv/node/${name}"; export { default } from "unenv/node/${name}";`;
const stub = (name) => `throw Object.assign(new Error("Konae does not support ${name}."), { code: "ERR_KONAE_UNSUPPORTED_NODE_API" });`;

export const providers = {
  buffer: `import { Buffer, SlowBuffer } from "unenv/node/internal/buffer/buffer";
    export { Buffer, SlowBuffer };
    export default { Buffer, SlowBuffer };
  `,
  events: `import events from "events/";
    export const { EventEmitter, once } = events;
    export default events;
  `,
  util: unenv("util"),
  "util/types": unenv("util/types"),
  path: `import path from "unenv/node/path";
    export { join, normalize, dirname, basename, extname, relative, isAbsolute, parse, format, sep, delimiter, posix } from "unenv/node/path";
    export default { ...path, win32: undefined };
  `,
  "path/posix": 'export * from "node:path"; export { default } from "node:path";',
  url: unenv("url"),
  querystring: unenv("querystring"),
  assert: unenv("assert"),
  "assert/strict": unenv("assert/strict"),
  string_decoder: `export class StringDecoder {
      constructor(encoding = "utf8") {
        if (!["utf8", "utf-8"].includes(encoding.toLowerCase())) { ${stub("StringDecoder encoding")} }
        this.encoding = "utf8";
        this.decoder = new TextDecoder("utf-8", { ignoreBOM: true });
      }
      write(bytes) { return this.decoder.decode(bytes, { stream: true }); }
      end(bytes) { return (bytes === undefined ? "" : this.write(bytes)) + this.decoder.decode(); }
    }
    export default { StringDecoder };
  `,
  stream: `import stream from "readable-stream";
    export default stream;
    export { Readable, Writable, Duplex, Transform, PassThrough, pipeline, finished, Stream } from "readable-stream";
  `,
  "stream/promises": `import promises from "readable-stream/lib/stream/promises.js";
    export const { pipeline, finished } = promises;
    export default promises;
  `,
  "stream/web": `export const { ReadableStream, WritableStream, TransformStream } = globalThis;
    export default { ReadableStream, WritableStream, TransformStream };
  `,
  crypto: 'export * from "./node-compat-crypto.mjs"; export { default } from "./node-compat-crypto.mjs";',
  process: `export const env = Object.freeze(Object.create(null));
    export const nextTick = (callback, ...args) => queueMicrotask(() => callback(...args));
    export default { env, nextTick };
  `,
  timers: `export const setTimeout = (...args) => globalThis.setTimeout(...args);
    export const clearTimeout = (...args) => globalThis.clearTimeout(...args);
    export const setInterval = (...args) => globalThis.setInterval(...args);
    export const clearInterval = (...args) => globalThis.clearInterval(...args);
    export default { setTimeout, clearTimeout, setInterval, clearInterval };
  `,
  "timers/promises": `export const setTimeout = (ms, value) => new Promise(resolve => globalThis.setTimeout(resolve, ms, value));
    export default { setTimeout };
  `,
  async_hooks: `export class AsyncLocalStorage { constructor() { ${stub("AsyncLocalStorage")} } }
    export class AsyncResource { constructor() { ${stub("AsyncResource")} } }
    export default { AsyncLocalStorage, AsyncResource };
  `,
};
