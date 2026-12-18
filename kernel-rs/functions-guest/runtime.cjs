const freeze = Object.freeze;
const includes = Function.call.bind(Array.prototype.includes);
const chunkBytes = 64 * 1024;
const stringChunkUnits = Math.floor(chunkBytes / 3);

const cryptoHashes = ['SHA-1', 'SHA-256', 'SHA-384', 'SHA-512'];
const keyFormats = ['raw', 'jwk', 'spki', 'pkcs8'];

function keyFormat(value) {
  const format = String(value);
  if (!keyFormats.includes(format)) throw new TypeError('Invalid key format.');
  return format;
}

function uint32(value) {
  const number = Math.trunc(+value);
  if (!Number.isFinite(number) || number < 0 || number > 0xffffffff) {
    throw new TypeError('Expected an unsigned 32-bit integer.');
  }
  return number;
}

function installDate(currentTime) {
  const NativeDate = Date;
  function KonaeDate(...args) {
    if (!new.target) return new NativeDate(currentTime()).toString();
    return args.length ? new NativeDate(...args) : new NativeDate(currentTime());
  }
  KonaeDate.prototype = NativeDate.prototype;
  Object.setPrototypeOf(KonaeDate, NativeDate);
  KonaeDate.now = currentTime;
  globalThis.Date = KonaeDate;
}

function actionContext(userId, actions, freezeObject) {
  return { actor: freezeObject({ userId: userId || null }), actions: freezeObject(actions) };
}

function responseHeaders(response, ResponseClass, byteLength, reject) {
  if (!(response instanceof ResponseClass)) reject('invalid_response');
  const headers = [...response.headers];
  let size = 0;
  for (let i = 0; i < headers.length; i++) {
    const [name, value] = headers[i];
    // Each UTF-16 code unit needs at most three UTF-8 bytes.
    if (headers.length === 1 && typeof name === 'string' && typeof value === 'string'
      && (name.length + value.length) * 3 <= 16384) return headers;
    size += byteLength(name) + byteLength(value);
  }
  if (headers.length > 128 || size > 16384) reject('response_too_large');
  return headers;
}

function attachModuleClients(context, operations = [], Stream, call, read, close, write) {
  function fileWithBody(file) {
    const { handle, id, name, type, size, folder } = file;
    const body = new Stream({
      pull(controller) {
        const { bytes, done } = read(handle);
        if (bytes.length) controller.enqueue(bytes);
        if (done) controller.close();
      },
      cancel() { close(handle); },
    }, { highWaterMark: 0 });
    return { id, name, type, size, ...(folder === undefined ? {} : { folder }), body };
  }

  const canOpen = includes(operations, 'files.open');
  const canSave = includes(operations, 'files.save');
  const files = {};
  if (canOpen) {
    files.open = async function open(id) {
      const file = call('files.open', { id });
      return file === null ? null : fileWithBody(file);
    };
  }
  if (canSave) {
    files.save = async function save(name, content, options) {
      const { idempotencyKey, type, folder, visibility, to, input } = options ?? {};
      if (typeof name !== 'string' || typeof idempotencyKey !== 'string') {
        throw new TypeError('Files save requires a name and an idempotency key.');
      }
      if (typeof content !== 'string' && !(content instanceof Uint8Array) &&
          !(content instanceof Stream)) {
        throw new TypeError('Files save expects a string, Uint8Array or ReadableStream.');
      }
      const { handle } = call('files.save.begin', {
        name, idempotencyKey,
        ...(type === undefined ? {} : { type }),
        ...(folder === undefined ? {} : { folder }),
        ...(visibility === undefined ? {} : { visibility }),
        ...(to === undefined ? {} : { to }),
        ...(input === undefined ? {} : { input }),
      });
      const writeChunks = bytes => {
        for (let offset = 0; offset < bytes.length; offset += chunkBytes) {
          write(handle, bytes.subarray(offset, offset + chunkBytes));
        }
      };
      let reader;
      let eof = false;
      let finished = false;
      try {
        if (typeof content === 'string') {
          const encoder = new TextEncoder();
          for (let start = 0; start < content.length;) {
            let end = Math.min(start + stringChunkUnits, content.length);
            const last = content.charCodeAt(end - 1);
            if (end < content.length && last >= 0xd800 && last <= 0xdbff) end--;
            write(handle, encoder.encode(content.slice(start, end)));
            start = end;
          }
        } else if (content instanceof Uint8Array) {
          writeChunks(content);
        } else {
          reader = content.getReader();
          for (;;) {
            const { done, value } = await reader.read();
            if (done) {
              eof = true;
              break;
            }
            if (!(value instanceof Uint8Array)) {
              throw new TypeError('Files save expects Uint8Array stream chunks.');
            }
            writeChunks(value);
          }
        }
        const file = call('files.save.finish', { handle });
        finished = true;
        return file;
      } finally {
        if (!finished) {
          try { close(handle); } catch {}
        }
        if (reader) {
          if (!eof) void reader.cancel().catch(() => {});
          reader.releaseLock();
        }
      }
    };
  }
  if (canOpen || canSave) context.files = freeze(files);
  if (includes(operations, 'ocr.scan')) {
    context.ocr = freeze({
      async scan(id, options) {
        const language = options?.language;
        return call('ocr.scan', language === undefined ? { id } : { id, language });
      },
    });
  }
  if (includes(operations, 'documents.render')) {
    context.documents = freeze({
      async render(template, snapshot, options) {
        const { name, resources } = options ?? {};
        return fileWithBody(call('documents.render', {
          template, snapshot,
          ...(name === undefined ? {} : { name }),
          ...(resources === undefined ? {} : { resources }),
        }));
      },
    });
  }
}

module.exports = { actionContext, attachModuleClients, cryptoHashes, installDate, keyFormat, responseHeaders, uint32 };
