import { AbortController, AbortSignal, DOMException } from './abort.js';
import { ReadableStream, ReadableStreamDefaultReader } from 'web-streams-polyfill';

const encoder = new TextEncoder();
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

function hostStream(source) {
  return new ReadableStream({
    pull(controller) {
      const { bytes, done } = source.read();
      if (bytes.length) controller.enqueue(bytes);
      if (done || !bytes.length) controller.close();
    },
  }, { highWaterMark: 0 });
}

const TOKEN = new Uint8Array(128);
for (const c of "!#$%&'*+.^_`|~0123456789abcdefghijklmnopqrstuvwxyz-") TOKEN[c.charCodeAt(0)] = 1;
const NORMALIZED_METHODS = new Set(['DELETE', 'GET', 'HEAD', 'OPTIONS', 'POST', 'PUT']);

const LOWERCASE_NAMES = new Map([
  'accept', 'authorization', 'cache-control', 'content-disposition', 'content-length', 'content-type', 'cookie',
  'etag', 'location', 'set-cookie', 'vary',
].flatMap(name => [
  [name, name], [name.replace(/(^|-)[a-z]/g, start => start.toUpperCase()), name],
]));

function headerName(value) {
  const known = LOWERCASE_NAMES.get(value);
  if (known !== undefined) return known;
  const name = String(value).toLowerCase();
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

let jsonHeaders;
let headerEntries;

export class Headers {
  #names = [];
  #lists = [];

  constructor(init = undefined) {
    if (init === undefined) return;
    const entries = init[Symbol.iterator] ? init : Object.entries(init);
    if (Array.isArray(entries)) {
      for (let i = 0; i < entries.length; i++) {
        const entry = entries[i];
        if (Array.isArray(entry)) this.append(entry[0], entry[1]);
        else {
          const [name, value] = entry;
          this.append(name, value);
        }
      }
    } else for (const [name, value] of entries) this.append(name, value);
  }

  append(name, value) {
    name = headerName(name);
    value = headerValue(value);
    const index = this.#names.indexOf(name);
    if (index >= 0) this.#lists[index].push(value);
    else {
      this.#names.push(name);
      this.#lists.push([value]);
    }
  }

  set(name, value) { this.delete(name); this.append(name, value); }
  delete(name) {
    const index = this.#names.indexOf(headerName(name));
    if (index < 0) return;
    this.#names.splice(index, 1);
    this.#lists.splice(index, 1);
  }
  has(name) { return this.#names.includes(headerName(name)); }
  get(name) { return this.#lists[this.#names.indexOf(headerName(name))]?.join(', ') ?? null; }
  getSetCookie() { return [...(this.#lists[this.#names.indexOf('set-cookie')] ?? [])]; }
  *entries() {
    const entries = this.#sorted();
    for (let i = 0; i < entries.length; i++) yield entries[i];
  }
  *keys() { for (const [name] of this) yield name; }
  *values() { for (const [, value] of this) yield value; }
  [Symbol.iterator]() { return this.entries(); }
  forEach(callback, that) { for (const [key, value] of this) callback.call(that, value, key, this); }

  #sorted() {
    const names = this.#names.length > 1 ? this.#names.slice().sort() : this.#names;
    const entries = [];
    for (let i = 0; i < names.length; i++) {
      const name = names[i];
      const list = this.#lists[this.#names.indexOf(name)];
      if (name !== 'set-cookie') entries.push([name, list.length === 1 ? list[0] : list.join(', ')]);
      else for (let j = 0; j < list.length; j++) entries.push([name, list[j]]);
    }
    return entries;
  }

  static {
    jsonHeaders = () => {
      const headers = new Headers();
      headers.#names.push('content-type');
      headers.#lists.push(['application/json']);
      return headers;
    };
    headerEntries = headers => #names in headers && Object.getPrototypeOf(headers) === Headers.prototype
      && pristineHeaders(headers) ? headers.#sorted() : [...headers];
  }
}

const defaultAppend = Headers.prototype.append;
const defaultEntries = Headers.prototype.entries;
const defaultIterator = Headers.prototype[Symbol.iterator];

function pristineHeaders(headers) {
  return headers.append === defaultAppend && headers.entries === defaultEntries
    && headers[Symbol.iterator] === defaultIterator;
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
const HOST_REQUEST = Symbol();
const JSON_RESPONSE = Symbol();
const NO_INIT = Object.freeze({});

class Body {
  #stream;
  #buffer;
  #text;
  #source;
  #used = false;

  constructor(value, init, adoptHeaders = false) {
    if (init === HOST_REQUEST) {
      if (value === null) this.#stream = null;
      else this.#source = value;
      return;
    }
    if (init === JSON_RESPONSE) {
      this.headers = jsonHeaders();
      if (value === undefined) this.#stream = null;
      else if (pristineStreamMethods()) this.#text = value;
      else this.#stream = byteStream(encoder.encode(value));
      return;
    }
    this.headers = adoptHeaders ? init.headers : new Headers(init.headers);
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
      if (!adoptHeaders && type && !this.headers.has('content-type')) this.headers.set('content-type', type);
      const buffered = new.target === Response && pristineStreamMethods();
      if (buffered && typeof value === 'string') this.#text = value;
      else if (buffered) this.#buffer = bytesOf(value).slice();
      else this.#stream = byteStream(bytesOf(value).slice());
    }
  }

  get body() {
    return this.#materialize();
  }

  #materialize() {
    if (this.#text !== undefined) {
      this.#stream = byteStream(encoder.encode(this.#text));
      this.#text = undefined;
    } else if (this.#buffer !== undefined) {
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
      return response.#text ?? response.#buffer;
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

  #readSource() {
    const source = this.#source;
    this.#used = true;
    this.#source = undefined;
    const first = source.read();
    if (first.done || !first.bytes.length) return first.bytes;
    const chunks = [first.bytes];
    for (;;) {
      const { bytes, done } = source.read();
      if (bytes.length) chunks.push(bytes);
      if (done || !bytes.length) return concat(chunks);
    }
  }

  async bytes() {
    if (this.#source !== undefined) return this.#readSource();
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
  async text() {
    return decoder.decode(this.#source !== undefined ? this.#readSource() : await this.bytes());
  }
  async json() {
    return JSON.parse(this.#source !== undefined ? decoder.decode(this.#readSource()) : await this.text());
  }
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

function normalizedMethod(method) {
  const upper = method.toUpperCase();
  return NORMALIZED_METHODS.has(upper) ? upper : method;
}

const HOST_INPUT = Symbol();

function defineOwnValue(object, name, value) {
  return Reflect.defineProperty(object, name, { value, writable: true, enumerable: true, configurable: true });
}

function lazyProperty(name, resolve) {
  return {
    get() {
      const input = this[HOST_INPUT];
      if (!(name in input)) input[name] = resolve(input);
      defineOwnValue(this, name, input[name]);
      return input[name];
    },
    set(value) {
      if (defineOwnValue(this, name, value)) return;
      if (Object.isFrozen(this)) throw new TypeError(`"${name}" is read-only`);
      this[HOST_INPUT][name] = value;
    },
    enumerable: true,
    configurable: true,
  };
}

const lazyRequestProperties = {
  headers: lazyProperty('headers', input => new Headers(input.hostHeaders)),
  url: lazyProperty('url', input => new URL(input.hostUrl).href),
};

export class Request extends Body {
  #signal;
  constructor(input, init = {}, source) {
    if (init === HOST_REQUEST) {
      super(source, HOST_REQUEST);
      Object.defineProperty(this, HOST_INPUT, { value: { hostUrl: input.url, hostHeaders: input.headers } });
      Object.defineProperties(this, lazyRequestProperties);
      this.method = normalizedMethod(input.method);
      return;
    }
    const other = input instanceof Request ? input : null;
    const method = String(init.method ?? other?.method ?? 'GET');
    const upper = method.toUpperCase();
    const body = 'body' in init ? init.body : other?.fork();
    if ((upper === 'GET' || upper === 'HEAD') && body != null) throw new TypeError('Method forbids a body');
    super(body, { headers: init.headers ?? other?.headers });
    this.url = other?.url ?? new URL(input).href;
    this.method = normalizedMethod(method);
    const given = init.signal ?? (other ? other.signal : null);
    if (given != null) this.#signal = given;
  }
  get signal() {
    if (this.#signal === undefined) this.#signal = new AbortSignal();
    return this.#signal;
  }
  clone() { return new Request(this); }
}

function requestFromHost(input, source) {
  return new Request(input, HOST_REQUEST, source);
}

export class Response extends Body {
  constructor(body = null, init = {}, ownership) {
    if (init === JSON_RESPONSE) {
      super(body ?? undefined, JSON_RESPONSE);
      this.status = 200;
      this.statusText = '';
      return;
    }
    const status = Number(init.status ?? 200);
    if (!Number.isInteger(status) || status < 200 || status > 599) throw new RangeError('Invalid response status');
    if ([204, 205, 304].includes(status) && body != null) throw new TypeError('Status forbids a body');
    super(body, init, ownership === ownedHeaders);
    this.status = status;
    this.statusText = init.statusText ?? '';
  }
  get ok() { return this.status >= 200 && this.status < 300; }
  clone() { return new Response(this.fork(), this); }
  static json(value, init = NO_INIT) {
    if (init === NO_INIT && pristineHeaders(Headers.prototype)) {
      return new Response(JSON.stringify(value), JSON_RESPONSE);
    }
    const headers = new Headers(init.headers);
    if (!headers.has('content-type')) headers.set('content-type', 'application/json');
    const ownership = pristineHeaders(headers) ? ownedHeaders : undefined;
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

const host = { bufferedResponse, headerEntries, requestFromHost };

export { AbortController, AbortSignal, DOMException, ReadableStream, host };
