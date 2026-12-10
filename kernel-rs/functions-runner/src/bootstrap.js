(() => {
  const { core, primordials } = __bootstrap;
  let timerApi;
  let cloneApi;
  for (const [path, names] of [
    ['ext:deno_web/01_dom_exception.js', ['DOMException']],
    ['ext:deno_web/02_event.js', ['Event', 'EventTarget', 'CustomEvent']],
    ['ext:deno_web/00_url.js', ['URL', 'URLSearchParams']],
    ['ext:deno_web/08_text_encoding.js', ['TextEncoder', 'TextDecoder']],
    ['ext:deno_web/06_streams.js', ['ReadableStream', 'WritableStream', 'TransformStream']],
    ['ext:deno_web/03_abort_signal.js', ['AbortController', 'AbortSignal']],
    ['ext:deno_web/15_performance.js', ['performance']],
    ['ext:deno_web/09_file.js', ['Blob', 'File']],
    ['ext:deno_fetch/20_headers.js', ['Headers']],
    ['ext:deno_fetch/21_formdata.js', ['FormData']],
    ['ext:deno_fetch/23_request.js', ['Request']],
    ['ext:deno_fetch/23_response.js', ['Response']],
  ]) {
    const exports = core.loadExtScript(path);
    for (const name of names) globalThis[name] = exports[name];
  }
  timerApi = core.loadExtScript('ext:deno_web/02_timers.js');
  cloneApi = core.loadExtScript('ext:deno_web/13_message_port.js');
  const domException = DOMException;
  for (const name of [
    'DataError', 'InvalidAccessError', 'NotSupportedError', 'OperationError', 'QuotaExceededError',
    'SyntaxError', 'TypeMismatchError',
  ]) {
    core.registerErrorBuilder('DOMException' + name, message => new domException(message, name));
  }
  const requestClass = Request;
  const responseClass = Response;
  const encode = new TextEncoder().encode.bind(new TextEncoder());
  const decoder = new TextDecoder('utf-8', { fatal: true });
  const decode = decoder.decode.bind(decoder);
  const call = core.ops.op_worker_call;
  const bodyRead = core.ops.op_worker_body_read;
  const resource = core.ops.op_worker_resource;
  const writeResource = core.ops.op_worker_resource_write;
  const failure = core.ops.op_worker_failure;
  const cryptoClear = core.ops.op_crypto_clear;
  const installCrypto = createInstallCrypto({
    digest: core.ops.op_crypto_digest,
    importKey: core.ops.op_crypto_import_key,
    exportKey: core.ops.op_crypto_export_key,
    sign: core.ops.op_crypto_sign,
    verify: core.ops.op_crypto_verify,
    randomBytes: core.ops.op_crypto_random_bytes,
  });
  const nativeQueueMicrotask = primordials.queueMicrotask
    ?? ((callback) => Promise.resolve().then(callback));
  const transferArrayBuffer = ArrayBuffer.prototype.transfer;
  const timerIds = new Set();
  const stringify = JSON.stringify;
  const streamClass = ReadableStream;
  let requestActive = false;
  const nativeNow = Date.now;
  installDate(() => requestActive ? nativeNow() : 0);
  globalThis.fetch = () => reject('unsupported_runtime_api');
  const nativeRandom = Math.random;
  Math.random = () => {
    if (!requestActive) reject('unsupported_runtime_api');
    return nativeRandom();
  };
  function reject(code) { failure(code); throw new Error(code); }
  function requireRequestEffect() {
    if (!requestActive) reject('unsupported_runtime_api');
  }
  function clearRequestTimers() {
    for (const id of timerIds) {
      Reflect.apply(timerApi.clearTimeout, globalThis, [id]);
      Reflect.apply(timerApi.clearInterval, globalThis, [id]);
    }
    timerIds.clear();
  }
  function timer(setter, callback, delay, args) {
    if (typeof callback !== 'function') throw new TypeError('Timer callback must be a function');
    requireRequestEffect();
    let id;
    const wrapped = (...values) => {
      if (!requestActive) return;
      if (setter === timerApi.setTimeout) timerIds.delete(id);
      return callback(...values);
    };
    id = setter(wrapped, delay, ...args);
    timerIds.add(id);
    return id;
  }
  function clearTimer(clearer, id) {
    requireRequestEffect();
    timerIds.delete(id);
    return clearer(id);
  }
  function requestQueueMicrotask(callback) {
    if (typeof callback !== 'function') throw new TypeError('Callback must be a function');
    requireRequestEffect();
    nativeQueueMicrotask(callback);
  }
  function cloneWithTransfers(value, options) {
    const cloned = cloneApi.structuredClone(value, options);
    for (const transferable of options?.transfer ?? []) {
      if (transferArrayBuffer && transferable instanceof ArrayBuffer) {
        Reflect.apply(transferArrayBuffer, transferable, [0]);
      }
    }
    return cloned;
  }
  installCrypto(() => requireRequestEffect());
  const requestCrypto = globalThis.crypto;
  Object.defineProperties(globalThis, {
    setTimeout: { value: (fn, ms, ...args) => timer(timerApi.setTimeout, fn, ms, args), configurable: false },
    setInterval: { value: (fn, ms, ...args) => timer(timerApi.setInterval, fn, ms, args), configurable: false },
    clearTimeout: { value: (id) => clearTimer(timerApi.clearTimeout, id), configurable: false },
    clearInterval: { value: (id) => clearTimer(timerApi.clearInterval, id), configurable: false },
    queueMicrotask: { value: requestQueueMicrotask, configurable: true },
    structuredClone: { value: cloneWithTransfers, configurable: false },
    crypto: { get() { return requestCrypto; }, configurable: false },
    CryptoKey: { value: globalThis.CryptoKey, configurable: false },
  });
  Object.defineProperty(AbortSignal, 'timeout', {
    value() { reject('unsupported_runtime_api'); }, writable: false, configurable: false,
  });
  delete globalThis.Deno;
  delete globalThis.__bootstrap;
  return {
    async invoke(handler, input, capability, responseLimit) {
      requestActive = true;
      let bodySequence = 0;
      const body = input.method === 'POST' ? new ReadableStream({
        pull(stream) {
          const chunk = bodyRead(capability, ++bodySequence, 64 * 1024);
          const bytes = new Uint8Array(chunk.bytes);
          if (bytes.byteLength > 0) stream.enqueue(bytes);
          if (chunk.done) stream.close();
        },
        cancel() {},
      }) : undefined;
      const request = new requestClass(input.url, {
        method: input.method,
        headers: input.headers,
        body,
      });
      const context = actionContext(input.actor, {
        call: async (name, args = {}) => call(capability, 'action', { name, input: args }),
      }, value => Object.freeze(value));
      attachModuleClients(context, input.operations, streamClass,
        (operation, args) => call(capability, operation, args),
        handle => resource(capability, handle, 64 * 1024),
        handle => resource(capability, handle, 0),
        (handle, bytes) => writeResource(capability, handle, bytes));
      try {
        const response = await handler(request, context);
        const headers = responseHeaders(response, responseClass, text => encode(text).byteLength, reject);
        const chunks = [];
        let total = 0;
        if (response.body) {
          const reader = response.body.getReader();
          try {
            for (;;) {
              const { done, value } = await reader.read();
              if (done) break;
              total += value.byteLength;
              if (total > responseLimit) { void reader.cancel().catch(() => {}); reject('response_too_large'); }
              chunks.push(value);
            }
          } finally { reader.releaseLock(); }
        }
        const bytes = new Uint8Array(total);
        let offset = 0;
        for (const chunk of chunks) { bytes.set(chunk, offset); offset += chunk.byteLength; }
        let body;
        try { body = decode(bytes); } catch { reject('invalid_response'); }
        return stringify({ status: response.status, headers, body });
      } finally {
        requestActive = false;
        clearRequestTimers();
        cryptoClear();
      }
    },
    cancel() {
      requestActive = false;
      clearRequestTimers();
    },
  };
})()
