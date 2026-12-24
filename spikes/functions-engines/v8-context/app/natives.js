// Web globals that the shared guest shims expect from the engine, backed by host functions.
const { encode, decode, href } = globalThis.__host;
globalThis.TextEncoder = class TextEncoder {
  get encoding() { return 'utf-8'; }
  encode(value = '') { return encode(String(value)); }
};
globalThis.TextDecoder = class TextDecoder {
  get encoding() { return 'utf-8'; }
  decode(value) { return value === undefined ? '' : decode(value); }
};
globalThis.URLSearchParams = class URLSearchParams {};
globalThis.URL = class URL {
  constructor(input) { this.href = href(String(input)); }
  get pathname() {
    const start = this.href.indexOf('/', this.href.indexOf('://') + 3);
    const end = this.href.slice(start).search(/[?#]/);
    return end < 0 ? this.href.slice(start) : this.href.slice(start, start + end);
  }
};
