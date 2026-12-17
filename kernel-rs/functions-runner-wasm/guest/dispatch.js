import { actionContext, attachModuleClients, responseHeaders } from '../../functions-guest/runtime.cjs';

export function dispatch(call, read, writeResponse, failure, resources, bufferedResponse, requestFromHost) {
  const parse = JSON.parse;
  const stringify = JSON.stringify;
  const freeze = Object.freeze;
  const hasOwn = Object.hasOwn;
  const encoder = new TextEncoder();
  const encode = encoder.encode.bind(encoder);

  const { actor: anonymous, actions } = actionContext(null, {
    async call(name, args = {}) {
      const result = parse(call(stringify({ name, input: args })));
      if ('Err' in result) throw new Error(result.Err);
      return result.Ok;
    },
  }, freeze);

  function reject(code) {
    failure(code, null);
    throw new Error(code);
  }

  function handlerDetail(error) {
    const message = error instanceof Error ? `${error.name}: ${error.message}` : String(error);
    const frames = String(error?.stack ?? '').split('\n')
      .map(line => line.replace(/(?:file:\/\/)?[^\s()]*(?:\/|)([^/\s()]+\.(?:mjs|js):\d+:\d+)/g, '$1'))
      .filter(line => /\.(?:mjs|js):\d+:\d+/.test(line))
      .slice(0, 8);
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

  async function invoke(handler, encodedInput, responseLimit, lower, address, finish) {
    let encoded;
    try {
      const input = parse(encodedInput);
      const request = input.method === 'POST'
        ? requestFromHost(input.url, input.method, input.headers, { read })
        : new Request(input.url, { method: input.method, headers: input.headers });
      const context = input.actor
        ? actionContext(input.actor, actions, freeze)
        : { actor: anonymous, actions };
      if (resources && hasOwn(input, 'operations') && input.operations.length) {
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
      const headers = responseHeaders(response, Response, text => encode(text).length, reject);
      let total = 0;
      const buffered = bufferedResponse?.(response);
      if (buffered !== undefined) {
        if (buffered.length > responseLimit) reject('response_too_large');
        if (buffered.length <= 64 * 1024) {
          if (buffered.length && !writeResponse(buffered)) reject('response_too_large');
        } else {
          for (let offset = 0; offset < buffered.length; offset += 64 * 1024) {
            if (!writeResponse(buffered.subarray(offset, offset + 64 * 1024))) reject('response_too_large');
          }
        }
      } else if (response.body) {
        const reader = response.body.getReader();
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
            for (let offset = 0; offset < value.length; offset += 64 * 1024) {
              if (!writeResponse(value.subarray(offset, Math.min(offset + 64 * 1024, value.length)))) {
                reject('response_too_large');
              }
            }
          }
        } finally {
          if (!complete) await reader.cancel().catch(() => {});
          reader.releaseLock();
        }
      }
      encoded = stringify({ status: response.status, headers, body: '' });
    } finally {
      finish();
    }
    return lower(encoded, address);
  }
  return { invoke };
}
