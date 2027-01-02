import { installDate } from '../../functions-guest/runtime.cjs';
import {
  opWorkerCall, opWorkerBodyRead, opWorkerOperation, opWorkerResourceRead, opWorkerResourceClose,
  opWorkerResourceWrite,
  opWorkerResponseChunk, opWorkerFailure, nowMs, randomSeed,
} from 'konae:worker/host';
import { dispatch } from './dispatch.js';
import { installCrypto } from './starling-crypto.js';

// StarlingMonkey stores the query on the URL. Keep it alive while its params are reachable.
const paramOwners = new WeakMap();
const keepOwner = paramOwners.set.bind(paramOwners);
const readParams = Object.getOwnPropertyDescriptor(URL.prototype, 'searchParams').get;
Object.defineProperty(URL.prototype, 'searchParams', {
  get() {
    const params = readParams.call(this);
    keepOwner(params, this);
    return params;
  },
});

let running = false;
let requestGeneration = 0;
let initializationEffect = false;
const timerRecords = new Map();
const nativeTimers = {
  setTimeout: globalThis.setTimeout,
  clearTimeout: globalThis.clearTimeout,
  setInterval: globalThis.setInterval,
  clearInterval: globalThis.clearInterval,
  queueMicrotask: globalThis.queueMicrotask,
};
const nativePerformance = globalThis.performance;

function refuseInitializationEffect(api) {
  initializationEffect = true;
  throw new TypeError(`KONAE_INIT_EFFECT: ${api}`);
}

function callable(value, api) {
  if (typeof value !== 'function') throw new TypeError(`${api} callback must be a function`);
  return value;
}

function clearTimer(name, handle) {
  const record = timerRecords.get(handle);
  if (record) {
    nativeTimers[record.clear](handle);
    timerRecords.delete(handle);
  } else if (running) {
    nativeTimers[name](handle);
  } else {
    refuseInitializationEffect(name);
  }
}

function scheduleTimer(name, callback, delay, ...args) {
  callback = callable(callback, name);
  if (!running) refuseInitializationEffect(name);
  const generation = requestGeneration;
  const isInterval = name === 'setInterval';
  let handle;
  const wrapped = (...callbackArgs) => {
    if (generation !== requestGeneration || !running) return;
    if (!isInterval) timerRecords.delete(handle);
    callback(...callbackArgs);
  };
  handle = nativeTimers[name](wrapped, delay, ...args);
  timerRecords.set(handle, { clear: isInterval ? 'clearInterval' : 'clearTimeout' });
  return handle;
}

function clearAllTimers() {
  if (!timerRecords.size) return;
  for (const [handle, record] of timerRecords) nativeTimers[record.clear](handle);
  timerRecords.clear();
}

function unsupportedApi(api) {
  if (!running) refuseInitializationEffect(api);
  opWorkerFailure('unsupported_runtime_api', null);
  throw new TypeError('unsupported_runtime_api');
}

export function restrictAbortSignalTimeout(signalClass) {
  Object.defineProperty(signalClass, 'timeout', {
    value: () => unsupportedApi('AbortSignal.timeout'),
    writable: false,
    configurable: false,
  });
}

globalThis.fetch = () => unsupportedApi('fetch');
globalThis.setTimeout = (callback, delay, ...args) => scheduleTimer('setTimeout', callback, delay, ...args);
globalThis.setInterval = (callback, delay, ...args) => scheduleTimer('setInterval', callback, delay, ...args);
globalThis.clearTimeout = handle => clearTimer('clearTimeout', handle);
globalThis.clearInterval = handle => clearTimer('clearInterval', handle);
globalThis.queueMicrotask = callback => {
  callback = callable(callback, 'queueMicrotask');
  if (!running) refuseInitializationEffect('queueMicrotask');
  const generation = requestGeneration;
  nativeTimers.queueMicrotask(() => {
    if (running && generation === requestGeneration) callback();
  });
};

let handlingRequest = false;
installCrypto(api => {
  if (!running) refuseInitializationEffect(api);
  if (!handlingRequest) throw new DOMException('The request has ended.', 'InvalidStateError');
});
delete globalThis.WebAssembly;
const performanceProxy = new Proxy(nativePerformance, {
  get(target, property) {
    if (property === 'now') {
      return () => running ? Reflect.apply(Reflect.get(target, property, target), target, []) : 0;
    }
    const value = Reflect.get(target, property, target);
    return typeof value === 'function' ? value.bind(target) : value;
  },
});
Object.defineProperty(globalThis, 'performance', { value: performanceProxy, configurable: true, writable: true });

const buildTimestamp = __KONAE_BUILD_TIMESTAMP__;
installDate(() => running ? nowMs() : buildTimestamp);

let randomState = 0;
function seedRandom(seed) {
  const value = BigInt(seed);
  randomState = Number((value ^ (value >> 32n)) & 0xffffffffn) >>> 0;
  if (!randomState) randomState = 0x6d2b79f5;
}
Math.random = () => {
  if (!running) refuseInitializationEffect('Math.random');
  if (!randomState) seedRandom(randomSeed());
  randomState ^= randomState << 13;
  randomState ^= randomState >>> 17;
  randomState ^= randomState << 5;
  const high = randomState >>> 5;
  randomState ^= randomState << 13;
  randomState ^= randomState >>> 17;
  randomState ^= randomState << 5;
  const low = randomState >>> 6;
  return (high * 67108864 + low) / 9007199254740992;
};

const webHost = {};
const runtime = dispatch(opWorkerCall, () => {
  const [bytes, done] = opWorkerBodyRead();
  const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  return { bytes: view, done };
}, bytes => opWorkerResponseChunk(bytes), opWorkerFailure, {
  call: opWorkerOperation,
  read(handle) {
    const [bytes, done] = opWorkerResourceRead(handle);
    return { bytes: bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes), done };
  },
  close: opWorkerResourceClose,
  write: opWorkerResourceWrite,
}, webHost, () => {
  handlingRequest = false;
  clearAllTimers();
  running = false;
});

export function hostRuntime(app, host) {
  Object.assign(webHost, host);
  return {
    handle(input, limit, deliver) {
      running = true;
      requestGeneration++;
      randomState = 0;
      if (typeof app.handle !== 'function') {
        opWorkerFailure('function_handle_missing');
        return Promise.reject(new Error('The bundle must export handle'));
      }
      handlingRequest = true;
      return runtime.invoke(app.handle, input, limit, deliver);
    },
    spin() { while (true) {} },
  };
}

export function initializationFailed() { return initializationEffect; }
