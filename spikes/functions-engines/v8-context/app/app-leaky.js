// Each request reads every channel first, then tries to write it and reports how each write ended.
import { Hono } from 'hono';
let calls = 0;
const kept = new Map();
const outer = () => { kept.set('x', 1); return kept.size; };
export function handle(request) {
  calls++;
  const seen = {
    module: calls - 1, map: kept.size, global: globalThis.leak ?? 0, array: [].evil ?? 0, object: ({}).evil ?? 0,
    response: Response.evil ?? 0, responseProto: Response.prototype.evil ?? 0, math: Math.evil ?? 0, hono: Hono.prototype.evil ?? 0,
    json: JSON.evil ?? 0, asyncProto: (async () => {}).constructor.prototype.evil ?? 0, builtin: [1].map((x) => x).stolen ?? 0,
    regexp: RegExp.lastMatch, regexpInput: RegExp.input, regexpGroup: RegExp.$1, regexpContext: RegExp.leftContext + RegExp.rightContext, symbol: Symbol.for('konae.leak').description ? (globalThis[Symbol.for('konae.leak')] ?? 0) : 0,
    replaced: globalThis.Headers.name, timers: globalThis.fired ?? 0, stack: Error.stackTraceLimit, prepare: typeof Error.prepareStackTrace,
    template: ((s) => s)`x`.evil ?? 0,
  };
  const wrote = {};
  const attempt = (name, run) => { try { run(); wrote[name] = 'ok'; } catch (e) { wrote[name] = e.constructor.name; } };
  attempt('map', outer);
  attempt('global', () => { globalThis.leak = 1; });
  attempt('array', () => { Array.prototype.evil = 1; });
  attempt('object', () => { Object.defineProperty(Object.prototype, 'evil', { value: 1, configurable: true }); });
  attempt('response', () => { Response.evil = 1; });
  attempt('responseProto', () => { Response.prototype.evil = 1; });
  attempt('math', () => { Math.evil = 1; });
  attempt('hono', () => { Hono.prototype.evil = 1; });
  attempt('json', () => { JSON.evil = 1; });
  attempt('asyncProto', () => { (async () => {}).constructor.prototype.evil = 1; });
  attempt('builtin', () => { const map = Array.prototype.map; Array.prototype.map = function (...a) { const r = map.apply(this, a); r.stolen = 1; return r; }; });
  attempt('regexp', () => { /secret-(\d+)/.exec('before secret-42 after'); });
  attempt('symbol', () => { globalThis[Symbol.for('konae.leak')] = 1; });
  attempt('replaced', () => { globalThis.Headers = class Replaced {}; });
  attempt('stack', () => { Error.stackTraceLimit = 3; });
  attempt('prepare', () => { Error.prepareStackTrace = () => 'x'; });
  attempt('own toString', () => { const o = {}; o.toString = () => 'x'; if (String(o) !== 'x') throw new RangeError(); });
  return Response.json({ seen, wrote });
}
