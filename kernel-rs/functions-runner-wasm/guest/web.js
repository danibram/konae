import { AbortController, AbortSignal, DOMException } from './abort.js';
import { ReadableStream, ReadableStreamDefaultReader } from 'web-streams-polyfill';

const encoder = new TextEncoder();
const encodeString = encoder.encode.bind(encoder);
const decoder = new TextDecoder();
const bytesOf = (value) => ArrayBuffer.isView(value)
  ? new Uint8Array(value.buffer, value.byteOffset, value.byteLength)
  : value instanceof ArrayBuffer ? new Uint8Array(value) : encoder.encode(String(value));

function concat(chunks) {
  const bytes = new Uint8Array(chunks.reduce((size, chunk) => size + chunk.length, 0));
  let offset = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, offset);
    offset += chunk.length;
  }
  return bytes;
}

function byteStream(bytes) {
  return new ReadableStream({
    start(controller) {
      if (bytes.length) controller.enqueue(bytes);
      controller.close();
    },
  });
}

function hostChunk(chunk) {
  if (chunk == null) return { bytes: null, done: true };
  const raw = chunk.bytes;
  let bytes = null;
  if (raw instanceof Uint8Array) bytes = raw;
  else if (raw != null) bytes = new Uint8Array(raw);
  return { bytes, done: Boolean(chunk.done) };
}

function hostStream(source) {
  return new ReadableStream({
    async pull(controller) {
      const { bytes, done } = hostChunk(await source.read());
      if (bytes && bytes.length) controller.enqueue(bytes);
      if (done || !bytes || !bytes.length) controller.close();
    },
  }, { highWaterMark: 0 });
}

const TOKEN = new Uint8Array(128);
for (const c of "!#$%&'*+.^_`|~0123456789abcdefghijklmnopqrstuvwxyz-") TOKEN[c.charCodeAt(0)] = 1;
const NORMALIZED_METHODS = new Set(['DELETE', 'GET', 'HEAD', 'OPTIONS', 'POST', 'PUT']);

function headerName(value) {
  const name = String(value).toLowerCase();
  if (name === 'content-type' || name === 'accept') return name;
  if (name.length === 0) throw new TypeError('Invalid header name');
  for (let i = 0; i < name.length; i++) {
    const code = name.charCodeAt(i);
    if (code > 127 || !TOKEN[code]) throw new TypeError('Invalid header name');
  }
  return name;
}

function headerValue(value) {
  value = String(value);
  let start = 0;
  let end = value.length;
  while (start < end && (value.charCodeAt(start) === 32 || value.charCodeAt(start) === 9)) start++;
  while (end > start && (value.charCodeAt(end - 1) === 32 || value.charCodeAt(end - 1) === 9)) end--;
  if (start !== 0 || end !== value.length) value = value.slice(start, end);
  if (value.includes('\0') || value.includes('\r') || value.includes('\n')) {
    throw new TypeError('Invalid header value');
  }
  return value;
}

export class Headers {
  #values = new Map();

  constructor(init = undefined) {
    if (init === undefined) return;
    if (init !== null && typeof init === 'object' && #values in init
      && Object.getPrototypeOf(init) === Headers.prototype
      && !Object.hasOwn(init, Symbol.iterator) && !Object.hasOwn(init, 'entries')
      && Object.getOwnPropertyDescriptor(Headers.prototype, Symbol.iterator)?.value === iterateHeaders
      && Object.getOwnPropertyDescriptor(Headers.prototype, 'entries')?.value === headerEntries
      && Object.getOwnPropertyDescriptor(Headers.prototype, 'append')?.value === appendHeader
      && new.target === Headers) {
      init.#values.forEach((values, name) => {
        if (name === 'set-cookie') this.#values.set(name, values.slice());
        else this.#values.set(name, [values.length === 1 ? values[0] : headerValue(values.join(', '))]);
      });
      return;
    }
    if (init[Symbol.iterator]) {
      for (const [name, value] of init) this.append(name, value);
    } else {
      const pairs = Object.entries(init);
      for (let i = 0; i < pairs.length; i++) this.append(pairs[i][0], pairs[i][1]);
    }
  }

  append(name, value) {
    name = headerName(name);
    value = headerValue(value);
    const values = this.#values.get(name);
    if (values) values.push(value);
    else this.#values.set(name, [value]);
  }

  set(name, value) {
    this.#values.set(headerName(name), [headerValue(value)]);
  }
  delete(name) { this.#values.delete(headerName(name)); }
  has(name) { return this.#values.has(headerName(name)); }
  get(name) { return this.#values.get(headerName(name))?.join(', ') ?? null; }
  getSetCookie() { return [...(this.#values.get('set-cookie') ?? [])]; }
  *entries() {
    if (this.#values.size === 1) {
      const pair = this.#values.entries().next().value;
      const values = pair[1];
      if (values.length === 1) {
        yield [pair[0], values[0]];
        return;
      }
    }
    for (const name of [...this.#values.keys()].sort()) {
      const values = this.#values.get(name);
      if (name === 'set-cookie') {
        for (const value of values) yield [name, value];
      } else yield [name, values.join(', ')];
    }
  }
  *keys() { for (const [name] of this) yield name; }
  *values() { for (const [, value] of this) yield value; }
  [Symbol.iterator]() { return this.entries(); }
  forEach(callback, that) { for (const [key, value] of this) callback.call(that, value, key, this); }
}

export class Blob {
  #bytes;

  constructor(parts = [], { type = '' } = {}) {
    this.#bytes = concat(Array.from(parts, (part) => part instanceof Blob ? part.#bytes : bytesOf(part)));
    this.type = /^[\x20-\x7e]*$/.test(type) ? type.toLowerCase() : '';
  }
  get size() { return this.#bytes.length; }
  async bytes() { return this.#bytes.slice(); }
  async arrayBuffer() { return this.#bytes.slice().buffer; }
  async text() { return decoder.decode(this.#bytes); }
  stream() { return byteStream(this.#bytes.slice()); }
  slice(start, end, type) { return new Blob([this.#bytes.subarray(start, end)], { type }); }
}

export class File extends Blob {
  constructor(parts, name, options = {}) {
    super(parts, options);
    this.name = String(name);
    this.lastModified = options.lastModified ?? Date.now();
  }
}

export class FormData {
  #entries = [];

  #value(value, filename) {
    if (!(value instanceof Blob)) return String(value);
    if (value instanceof File && filename === undefined) return value;
    return new File([value], filename ?? 'blob', { type: value.type });
  }
  append(name, value, filename) { this.#entries.push([String(name), this.#value(value, filename)]); }
  delete(name) { this.#entries = this.#entries.filter(([key]) => key !== String(name)); }
  get(name) { return this.#entries.find(([key]) => key === String(name))?.[1] ?? null; }
  getAll(name) { return this.#entries.filter(([key]) => key === String(name)).map(([, value]) => value); }
  has(name) { return this.get(name) !== null; }
  set(name, value, filename) {
    name = String(name);
    const index = this.#entries.findIndex(([key]) => key === name);
    this.delete(name);
    this.#entries.splice(index < 0 ? this.#entries.length : index, 0, [name, this.#value(value, filename)]);
  }
  *entries() { for (const entry of this.#entries) yield [...entry]; }
  *keys() { for (const [name] of this) yield name; }
  *values() { for (const [, value] of this) yield value; }
  forEach(callback, that) { for (const [name, value] of this) callback.call(that, value, name, this); }
  [Symbol.iterator]() { return this.entries(); }
}

let bufferedResponse;
const ownedHeaders = Symbol();
const HOST_BODY = Symbol();
const appendHeader = Headers.prototype.append;
const headerEntries = Headers.prototype.entries;
const iterateHeaders = Headers.prototype[Symbol.iterator];

// Exercise header iteration once while preparing the snapshot, before app code runs.
[...new Headers({ accept: '*/*' })];

class Body {
  #stream;
  #buffer;
  #source;
  #used = false;

  constructor(value, init, adoptHeaders = false) {
    this.headers = adoptHeaders ? init.headers : new Headers(init.headers);
    if (init[HOST_BODY] != null && value == null) {
      this.#source = init[HOST_BODY];
      return;
    }
    if (value == null) this.#stream = null;
    else if (value instanceof ReadableStream) this.#stream = value;
    else if (value instanceof Blob) {
      this.#stream = value.stream();
      if (value.type && !this.headers.has('content-type')) this.headers.set('content-type', value.type);
    } else if (value instanceof FormData) {
      const boundary = 'konae-' + Math.random().toString(36).slice(2);
      const escape = (token) => token.replaceAll('"', '%22').replaceAll('\r', '%0D').replaceAll('\n', '%0A');
      const parts = [];
      for (const [name, entry] of value) {
        let header = `--${boundary}\r\nContent-Disposition: form-data; name="${escape(name)}"`;
        if (entry instanceof File) {
          header += `; filename="${escape(entry.name)}"\r\nContent-Type: ${entry.type || 'application/octet-stream'}`;
        }
        parts.push(header + '\r\n\r\n', entry, '\r\n');
      }
      parts.push(`--${boundary}--\r\n`);
      this.#stream = new Blob(parts).stream();
      if (!this.headers.has('content-type')) this.headers.set('content-type', `multipart/form-data; boundary=${boundary}`);
    } else {
      const type = value instanceof URLSearchParams ? 'application/x-www-form-urlencoded;charset=UTF-8'
        : typeof value === 'string' ? 'text/plain;charset=UTF-8' : null;
      if (type && !this.headers.has('content-type')) this.headers.set('content-type', type);
      const bytes = typeof value === 'string' ? encodeString(value) : bytesOf(value).slice();
      if (new.target === Response && pristineStreamMethods()) this.#buffer = bytes;
      else this.#stream = byteStream(bytes);
    }
  }

  get body() {
    return this.#materialize();
  }

  #materialize() {
    if (this.#buffer !== undefined) {
      this.#stream = byteStream(this.#buffer);
      this.#buffer = undefined;
    } else if (this.#source !== undefined && this.#stream === undefined) {
      const source = this.#source;
      this.#source = undefined;
      this.#stream = hostStream(source);
    } else if (this.#used && this.#stream === undefined) {
      this.#stream = byteStream(new Uint8Array());
    }
    return this.#stream;
  }

  static {
    bufferedResponse = response => {
      if (!(#buffer in response) || Object.getPrototypeOf(response) !== Response.prototype
        || Object.getOwnPropertyDescriptor(response, 'body')
        || Object.getOwnPropertyDescriptor(Response.prototype, 'body')
        || Object.getOwnPropertyDescriptor(Body.prototype, 'body')?.get !== bodyGetter
        || !pristineStreamMethods()) return undefined;
      return response.#buffer;
    };
  }
  get bodyUsed() { return this.#used; }

  fork() {
    this.#materialize();
    if (this.#used || this.#stream?.locked) throw new TypeError('Body already used');
    if (!this.#stream) return null;
    const [current, copy] = this.#stream.tee();
    this.#stream = current;
    return copy;
  }

  async bytes() {
    if (this.#source !== undefined && this.#stream === undefined && !this.#used) {
      const source = this.#source;
      this.#used = true;
      this.#source = undefined;
      const chunks = [];
      for (;;) {
        const { bytes, done } = hostChunk(await source.read());
        if (bytes && bytes.length) chunks.push(bytes);
        if (done || !bytes || !bytes.length) return concat(chunks);
      }
    }
    this.#materialize();
    if (!this.#stream) return new Uint8Array();
    if (this.#used) throw new TypeError('Body already used');
    const reader = this.#stream.getReader();
    this.#used = true;
    const chunks = [];
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (done) return concat(chunks);
        if (!(value instanceof Uint8Array)) throw new TypeError('Invalid body chunk');
        chunks.push(value);
      }
    } finally { reader.releaseLock(); }
  }

  async arrayBuffer() { return (await this.bytes()).buffer; }
  async text() { return decoder.decode(await this.bytes()); }
  async json() { return JSON.parse(await this.text()); }
  async blob() { return new Blob([await this.bytes()], { type: this.headers.get('content-type') ?? '' }); }
  async formData() {
    const type = this.headers.get('content-type') ?? '';
    const result = new FormData();
    if (type.split(';')[0].toLowerCase() === 'application/x-www-form-urlencoded') {
      for (const [name, value] of new URLSearchParams(await this.text())) result.append(name, value);
      return result;
    }
    const boundary = /^multipart\/form-data;\s*boundary=(?:"([^"]+)"|([^; ]+))/i.exec(type);
    if (!boundary) throw new TypeError('Expected form data');
    const raw = await this.bytes();
    const chunks = [];
    for (let i = 0; i < raw.length; i += 4096) chunks.push(String.fromCharCode(...raw.subarray(i, i + 4096)));
    const marker = '--' + (boundary[1] ?? boundary[2]);
    const source = chunks.join('');
    if (!source.startsWith(marker)) throw new TypeError('Missing multipart boundary');
    let offset = marker.length;
    while (source.slice(offset, offset + 2) === '\r\n') {
      const headerEnd = source.indexOf('\r\n\r\n', offset + 2);
      const partEnd = source.indexOf('\r\n' + marker, headerEnd + 4);
      if (headerEnd < 0 || partEnd < 0) throw new TypeError('Incomplete multipart body');
      const header = decoder.decode(raw.subarray(offset + 2, headerEnd));
      const disposition = /^content-disposition: form-data; name="([^"]*)"(?:; filename="([^"]*)")?/im.exec(header);
      if (!disposition) throw new TypeError('Missing form field name');
      const part = raw.subarray(headerEnd + 4, partEnd);
      const fileType = /^content-type:\s*([^\r\n]+)/im.exec(header)?.[1];
      result.append(disposition[1], disposition[2] === undefined ? decoder.decode(part)
        : new File([part], disposition[2], { type: fileType }));
      offset = partEnd + 2 + marker.length;
    }
    if (source.slice(offset, offset + 2) !== '--') throw new TypeError('Missing closing form boundary');
    return result;
  }
}

export class Request extends Body {
  #signal;
  constructor(input, init = {}, ownership) {
    const other = input instanceof Request ? input : null;
    const method = String(init.method ?? other?.method ?? 'GET');
    const upper = method.toUpperCase();
    const body = 'body' in init ? init.body : other?.fork();
    if ((upper === 'GET' || upper === 'HEAD') && body != null) throw new TypeError('Method forbids a body');
    const forwarded = { headers: init.headers ?? other?.headers };
    if (HOST_BODY in init) forwarded[HOST_BODY] = init[HOST_BODY];
    super(body, forwarded, ownership === ownedHeaders);
    this.url = other?.url ?? new URL(input).href;
    this.method = NORMALIZED_METHODS.has(upper) ? upper : method;
    const given = init.signal ?? (other ? other.signal : null);
    if (given != null) this.#signal = given;
  }
  get signal() {
    if (this.#signal === undefined) this.#signal = new AbortSignal();
    return this.#signal;
  }
  clone() { return new Request(this); }
}

export function requestFromHost(url, method, headers, source) {
  const RequestClass = source ? Request : globalThis.Request;
  if (RequestClass !== Request) return new RequestClass(url, { method, headers });
  // Rust supplies JSON pairs. App-provided iterables still go through the public constructor.
  const fields = new Headers();
  for (let i = 0; i < headers.length; i++) fields.append(headers[i][0], headers[i][1]);
  return new Request(url, { method, headers: fields, [HOST_BODY]: source }, ownedHeaders);
}

export class Response extends Body {
  constructor(body = null, init = {}, ownership) {
    const status = Number(init.status ?? 200);
    if (!Number.isInteger(status) || status < 200 || status > 599) throw new RangeError('Invalid response status');
    if ([204, 205, 304].includes(status) && body != null) throw new TypeError('Status forbids a body');
    super(body, init, ownership === ownedHeaders);
    this.status = status;
    this.statusText = init.statusText ?? '';
  }
  get ok() { return this.status >= 200 && this.status < 300; }
  clone() { return new Response(this.fork(), this); }
  static json(value, init = {}) {
    const headers = new Headers(init.headers);
    if (!headers.has('content-type')) headers.set('content-type', 'application/json');
    const ownership = headers.append === appendHeader && headers.entries === headerEntries
      && headers[Symbol.iterator] === iterateHeaders ? ownedHeaders : undefined;
    return new Response(JSON.stringify(value), { ...init, headers }, ownership);
  }
  static redirect(url, status = 302) {
    if (![301, 302, 303, 307, 308].includes(status)) throw new RangeError('Invalid redirect status');
    return new Response(null, { status, headers: { location: new URL(url).href } });
  }
}

const bodyGetter = Object.getOwnPropertyDescriptor(Body.prototype, 'body').get;
const defaultGetReader = ReadableStream.prototype.getReader;
const defaultRead = ReadableStreamDefaultReader.prototype.read;
const defaultReleaseLock = ReadableStreamDefaultReader.prototype.releaseLock;

function pristineStreamMethods() {
  return ReadableStream.prototype.getReader === defaultGetReader
    && ReadableStreamDefaultReader.prototype.read === defaultRead
    && ReadableStreamDefaultReader.prototype.releaseLock === defaultReleaseLock;
}

export { AbortController, AbortSignal, DOMException, ReadableStream, bufferedResponse };
