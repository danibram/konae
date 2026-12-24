// The stream library keeps the first `queueMicrotask` that it finds. In a realm that serves several requests,
// that could be a function that one of them installed. The library meets this one while the snapshot is made.
import { ReadableStream } from 'web-streams-polyfill';

const native = globalThis.queueMicrotask;
let queue;
globalThis.queueMicrotask = (callback) => (queue ??= native)(callback);
new ReadableStream({ start(controller) { controller.enqueue(1); } }).tee()[0].getReader().read();
// It also decides how to move a buffer when it meets the first one, which an app could have changed.
new ReadableStream({ type: 'bytes', start(controller) { controller.enqueue(new Uint8Array(1)); } });

globalThis.queueMicrotask = native;
if (!queue) throw new Error('the stream library did not take queueMicrotask');

export function queueStreamsWith(guarded) { queue = guarded; }
