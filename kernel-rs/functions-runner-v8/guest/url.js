import { parseUrl, percentDecode, setUrlPart } from './host.js';

const encodeForm = (text) => encodeURIComponent(text.toWellFormed())
  .replace(/%20|[!'()~]/g, (match) => (match === '%20' ? '+' : '%' + match.charCodeAt(0).toString(16).toUpperCase()));
const decodeForm = (text) => (/[%+]/.test(text) ? percentDecode(text.replaceAll('+', ' ')) : text);

let attach;
export class URLSearchParams {
  #entries = [];
  #changed;

  static { attach = (params, query, changed) => { params.#entries = params.#parse(query); params.#changed = changed; }; }

  constructor(init = '') {
    if (init !== null && (typeof init === 'object' || typeof init === 'function')) {
      const pairs = typeof init[Symbol.iterator] === 'function' ? init : Object.entries(init);
      for (const pair of pairs) {
        const [name, value, ...rest] = pair;
        if (value === undefined || rest.length) throw new TypeError('Each query pair must be an iterable of two values');
        this.#entries.push([String(name).toWellFormed(), String(value).toWellFormed()]);
      }
    } else this.#entries = this.#parse(String(init).toWellFormed());
  }

  #parse(query) {
    if (query.startsWith('?')) query = query.slice(1);
    return query.split('&').filter(Boolean).map((part) => {
      const at = part.indexOf('=');
      return at < 0 ? [decodeForm(part), ''] : [decodeForm(part.slice(0, at)), decodeForm(part.slice(at + 1))];
    });
  }

  get size() { return this.#entries.length; }
  append(name, value) { this.#entries.push([String(name).toWellFormed(), String(value).toWellFormed()]); this.#changed?.(); }
  delete(name, value) {
    this.#entries = this.#entries.filter(([key, entry]) => key !== String(name) || (value !== undefined && entry !== String(value)));
    this.#changed?.();
  }
  get(name) { return this.#entries.find(([key]) => key === String(name))?.[1] ?? null; }
  getAll(name) { return this.#entries.filter(([key]) => key === String(name)).map(([, value]) => value); }
  has(name, value) { return this.#entries.some(([key, entry]) => key === String(name) && (value === undefined || entry === String(value))); }
  set(name, value) {
    name = String(name).toWellFormed();
    const index = this.#entries.findIndex(([key]) => key === name);
    const entry = [name, String(value).toWellFormed()];
    if (index < 0) this.#entries.push(entry);
    else {
      this.#entries = this.#entries.filter(([key], at) => key !== name || at === index);
      this.#entries[index] = entry;
    }
    this.#changed?.();
  }
  sort() { this.#entries.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)); this.#changed?.(); }
  toString() { return this.#entries.map(([name, value]) => `${encodeForm(name)}=${encodeForm(value)}`).join('&'); }
  forEach(callback, that) { for (const [name, value] of this) callback.call(that, value, name, this); }
  *entries() { for (let i = 0; i < this.#entries.length; i++) yield [...this.#entries[i]]; }
  *keys() { for (const [name] of this) yield name; }
  *values() { for (const [, value] of this) yield value; }
  [Symbol.iterator]() { return this.entries(); }
  get [Symbol.toStringTag]() { return 'URLSearchParams'; }
}

// The host writes here where each part of the URL it parsed starts and ends.
const offsets = new Uint32Array(12);
const [SCHEME, USER, USER_END, PASSWORD, PASSWORD_END, HOST, HOST_END, PORT, PORT_END, PATH, PATH_END, QUERY_END] = Array.from({ length: 12 }, (_, i) => i);
const TUPLE_ORIGINS = new Set(['http:', 'https:', 'ws:', 'wss:', 'ftp:']);

const parse = (input, base) => parseUrl(String(input), base === undefined ? undefined : String(base), offsets);

export class URL {
  #href;
  #at;
  #params;

  constructor(input, base) {
    const href = parse(input, base);
    if (href === undefined) {
      const error = new TypeError('Invalid URL');
      error.code = 'ERR_INVALID_URL';
      throw error;
    }
    this.#adopt(href);
  }

  #adopt(href) {
    const o = offsets;
    this.#href = href;
    this.#at = [o[0], o[1], o[2], o[3], o[4], o[5], o[6], o[7], o[8], o[9], o[10], o[11]];
  }
  #slice(from, to) { return this.#href.slice(this.#at[from], this.#at[to]); }
  #set(part, value) {
    this.#adopt(setUrlPart(this.#href, part, String(value), offsets));
    if (this.#params && (part === 'search' || part === 'href')) this.#link();
  }
  #link() { attach(this.#params, this.search, () => this.#adopt(setUrlPart(this.#href, 'search', this.#params.toString(), offsets))); }

  static canParse(input, base) { return parse(input, base) !== undefined; }
  static parse(input, base) { return URL.canParse(input, base) ? new URL(input, base) : null; }

  get href() { return this.#href; }
  set href(value) {
    const href = parse(value);
    if (href === undefined) throw new TypeError('Invalid URL');
    this.#adopt(href);
    if (this.#params) this.#link();
  }
  get origin() {
    if (TUPLE_ORIGINS.has(this.protocol)) return `${this.protocol}//${this.host}`;
    if (this.protocol === 'blob:') { const inner = URL.parse(this.pathname); if (inner) return inner.origin; }
    return 'null';
  }
  get protocol() { return this.#href.slice(0, this.#at[SCHEME] + 1); }
  set protocol(value) { this.#set('protocol', value); }
  get username() { return this.#slice(USER, USER_END); }
  set username(value) { this.#set('username', value); }
  get password() { return this.#slice(PASSWORD, PASSWORD_END); }
  set password(value) { this.#set('password', value); }
  get host() { return this.#slice(HOST, PORT_END); }
  set host(value) { this.#set('host', value); }
  get hostname() { return this.#slice(HOST, HOST_END); }
  set hostname(value) { this.#set('hostname', value); }
  get port() { return this.#slice(PORT, PORT_END); }
  set port(value) { this.#set('port', value); }
  get pathname() { return this.#slice(PATH, PATH_END); }
  set pathname(value) { this.#set('pathname', value); }
  get search() { const query = this.#slice(PATH_END, QUERY_END); return query === '?' ? '' : query; }
  set search(value) { this.#set('search', value); }
  get searchParams() {
    if (!this.#params) { this.#params = new URLSearchParams(); this.#link(); }
    return this.#params;
  }
  get hash() { const hash = this.#href.slice(this.#at[QUERY_END]); return hash === '#' ? '' : hash; }
  set hash(value) { this.#set('hash', value); }
  toString() { return this.#href; }
  toJSON() { return this.#href; }
  get [Symbol.toStringTag]() { return 'URL'; }
}
