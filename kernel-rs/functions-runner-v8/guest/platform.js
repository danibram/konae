// The Web globals that V8 lacks and that the guest modules shared with StarlingMonkey expect.
import { TextDecoder as StreamingDecoder } from '../../functions-runner-wasm/guest/text.js';
import { DOMException } from '../../functions-runner-wasm/guest/abort.js';
import { cloneValue, decode, encode, encodeInto, monotonicMs } from './host.js';
import { URL, URLSearchParams } from './url.js';

class TextEncoder {
  get encoding() { return 'utf-8'; }
  encode(value = '') { return encode(String(value)); }
  encodeInto(value, destination) {
    const [read, written] = encodeInto(String(value), destination);
    return { read, written };
  }
}

class TextDecoder {
  #options;
  #streaming;
  constructor(label = 'utf-8', options = {}) {
    if (label !== 'utf-8') new StreamingDecoder(label);
    this.fatal = Boolean(options.fatal);
    this.ignoreBOM = Boolean(options.ignoreBOM);
    this.#options = { fatal: this.fatal, ignoreBOM: this.ignoreBOM };
  }
  get encoding() { return 'utf-8'; }
  decode(input = new Uint8Array(), { stream = false } = {}) {
    if (!stream && !this.#streaming) {
      return decode(ArrayBuffer.isView(input) ? input : new Uint8Array(input), this.fatal, this.ignoreBOM);
    }
    this.#streaming ??= new StreamingDecoder('utf-8', this.#options);
    const text = this.#streaming.decode(input, { stream });
    if (!stream) this.#streaming = undefined;
    return text;
  }
}

function structuredClone(value, { transfer = [] } = {}) {
  const [cloned, refusal] = cloneValue(value, [...transfer]);
  if (refusal !== undefined) throw new DOMException(refusal, 'DataCloneError');
  return cloned;
}

const timers = new Map();
let lastTimer = 0;
function schedule(callback, delay, repeat, args) {
  const wait = Math.max(0, Number(delay) | 0);
  timers.set(++lastTimer, { at: monotonicMs() + wait, wait, repeat, callback, args });
  return lastTimer;
}
const clear = (id) => { timers.delete(id); };
const settled = Promise.resolve();
const then = Promise.prototype.then;

export function resetTimers() {
  timers.clear();
  lastTimer = 0;
}

// The time until the next timer, or -1 when nothing can wake the request again.
export function nextTimer() {
  let at = Infinity;
  for (const timer of timers.values()) at = Math.min(at, timer.at);
  return at === Infinity ? -1 : Math.max(0, at - monotonicMs());
}
export function fireTimer() {
  let next;
  for (const [id, timer] of timers) if (!next || timer.at < next[1].at) next = [id, timer];
  const [id, timer] = next;
  if (timer.repeat) timer.at = monotonicMs() + Math.max(1, timer.wait);
  else timers.delete(id);
  timer.callback(...timer.args);
}

Object.assign(globalThis, {
  TextEncoder, TextDecoder, URL, URLSearchParams, DOMException, structuredClone,
  setTimeout: (callback, delay, ...args) => schedule(callback, delay, false, args),
  setInterval: (callback, delay, ...args) => schedule(callback, delay, true, args),
  clearTimeout: clear,
  clearInterval: clear,
  queueMicrotask: (callback) => { Reflect.apply(then, settled, [callback]); },
  // The proxy over this object answers for `now`, which a frozen property of its target would forbid.
  performance: Object.create({ now: monotonicMs, timeOrigin: 0 }),
  // `dispatch.js` restricts the engine's own class. `realm.js` then installs the one that apps use.
  AbortSignal: class {},
});
