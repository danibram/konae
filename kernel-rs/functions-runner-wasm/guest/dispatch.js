import { actionContext, attachModuleClients, responseHeaders } from '../../functions-guest/runtime.cjs';

export function dispatch(call, read, writeResponse, failure, resources, web, finish) {
  const parse = JSON.parse;
  const stringify = JSON.stringify;
  const freeze = Object.freeze;
  const encoder = new TextEncoder();
  const encode = encoder.encode.bind(encoder);
  const inlineBodyUnits = 64 * 1024;

  function reject(code) {
    failure(code, null);
    throw new Error(code);
  }

  function handlerDetail(error) {
    const position = /\.(?:mjs|js):\d+:\d+/;
    const message = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
    const frames = String(error?.stack ?? '').split('\n')
      .filter(line => position.test(line))
      .slice(0, 8)
      .map(line => line.replace(/[^\s()]+/g, word => position.test(word) ? word.slice(word.lastIndexOf('/') + 1) : word));
    const prefix = (text, limit) => {
      let bounded = '';
      let size = 0;
      for (const character of text) {
        const bytes = encode(character).length;
        if (size + bytes > limit) break;
        bounded += character;
        size += bytes;
      }
      return bounded;
    };
    const messageLimit = frames.length ? 3584 : 4096;
    const boundedMessage = prefix(message, messageLimit);
    if (!frames.length) return boundedMessage;
    const remaining = 4096 - encode(boundedMessage).length - 1;
    return `${boundedMessage}\n${prefix(frames.join('\n'), remaining)}`;
  }

  Object.defineProperty(AbortSignal, 'timeout', {
    value() { reject('unsupported_runtime_api'); }, writable: false, configurable: false,
  });

  function writeBytes(bytes) {
    for (let offset = 0; offset < bytes.length; offset += 64 * 1024) {
      if (!writeResponse(bytes.subarray(offset, Math.min(offset + 64 * 1024, bytes.length)))) {
        reject('response_too_large');
      }
    }
  }

  async function writeStream(stream, responseLimit) {
    const reader = stream.getReader();
    let total = 0;
    let complete = false;
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) {
          complete = true;
          break;
        }
        if (!(value instanceof Uint8Array)) reject('invalid_response');
        total += value.length;
        if (total > responseLimit) reject('response_too_large');
        writeBytes(value);
      }
    } finally {
      if (!complete) await reader.cancel().catch(() => {});
      reader.releaseLock();
    }
  }

  async function invoke(handler, encodedInput, responseLimit, deliver) {
    try {
      const input = parse(encodedInput);
      const request = web.requestFromHost(input, input.method === 'POST' ? { read } : null);
      const context = actionContext(input.actor, {
        async call(name, args = {}) {
          const result = parse(call(stringify({ name, input: args })));
          if ('Err' in result) throw new Error(result.Err);
          return result.Ok;
        },
      }, freeze);
      if (input.operations !== undefined) {
        attachModuleClients(context, input.operations, ReadableStream,
          (operation, args) => {
            const result = parse(resources.call(operation, stringify(args)));
            if ('Err' in result) throw new Error(result.Err);
            return result.Ok;
          },
          resources.read, resources.close, resources.write);
      }
      let response;
      try {
        response = await handler(request, context);
      } catch (error) {
        failure('handler_error', handlerDetail(error));
        throw error;
      }
      const headers = responseHeaders(response, Response, text => encode(text).length, reject, web.headerEntries);
      const buffered = web.bufferedResponse(response);
      if (typeof buffered === 'string' && buffered.length <= inlineBodyUnits && buffered.length * 3 <= responseLimit
        && buffered.isWellFormed()) {
        deliver(stringify({ status: response.status, headers, body: buffered }));
        return;
      }
      if (buffered !== undefined) {
        const bytes = typeof buffered === 'string' ? encode(buffered) : buffered;
        if (bytes.length > responseLimit) reject('response_too_large');
        writeBytes(bytes);
      } else {
        const stream = response.body;
        if (stream) await writeStream(stream, responseLimit);
      }
      deliver(stringify({ status: response.status, headers, body: '' }));
    } finally {
      finish();
    }
  }
  return { invoke };
}
