// Run last in the realm. Every object that an app can reach from a new instance becomes immutable,
// except the global object itself, which `__restore` returns to its baseline after each request.
globalThis.__harden = () => {
delete globalThis.__harden;
const { ownKeys, getOwnPropertyDescriptor, defineProperty, getPrototypeOf } = Reflect;
const { freeze, is } = Object;
const global = globalThis;
const seen = new Set([global]);
const pending = [];
const add = (value) => {
  if ((typeof value === 'object' && value !== null) || typeof value === 'function') {
    if (!seen.has(value)) { seen.add(value); pending.push(value); }
  }
};
// Syntax reaches these even when no global names them.
for (const value of [function* () {}, async function () {}, async function* () {}, [][Symbol.iterator](),
  new Map().entries(), new Set().entries(), ''[Symbol.iterator](), 'a'.matchAll(/a/g), Object.getPrototypeOf(Uint8Array),
  (function* () {})(), (async function* () {})(), [].values().map((x) => x), Iterator.from({ next() {} })]) add(value);
for (const key of ownKeys(global)) {
  const slot = getOwnPropertyDescriptor(global, key);
  add(slot.value); add(slot.get); add(slot.set);
}
// A frozen prototype would refuse `instance.toString = f`. These names stay assignable on descendants.
const overridable = new Set(['constructor', 'toString', 'toLocaleString', 'valueOf', 'toJSON', 'name', 'message', 'length',
  'hasOwnProperty', 'next', 'return', 'throw', 'then', 'catch', 'finally', 'get', 'set', 'has', 'delete', 'clear', 'keys',
  'values', 'entries', 'push', 'pop', 'shift', 'slice', 'map', 'filter', 'concat', 'join', 'at', 'apply', 'call', 'bind', 'cause', 'stack']);
while (pending.length) {
  const object = pending.pop();
  add(getPrototypeOf(object));
  for (const key of ownKeys(object)) {
    const slot = getOwnPropertyDescriptor(object, key);
    add(slot.value); add(slot.get); add(slot.set);
    if (!slot.configurable || !('value' in slot) || !overridable.has(key) || typeof object === 'function' && key !== 'toString') continue;
    if (globalThis.__plain) continue;
    const { value } = slot;
    const get = { get() { return value; } }.get;
    const set = { set(next) {
      if (this === object) throw new TypeError(`Cannot assign to read only property '${String(key)}' of a builtin`);
      defineProperty(this, key, { value: next, writable: true, enumerable: true, configurable: true });
    } }.set;
    freeze(get); freeze(set);
    defineProperty(object, key, { get, set, enumerable: slot.enumerable, configurable: false });
  }
  if (ArrayBuffer.isView(object)) continue;
  freeze(object);
}
const baseline = ownKeys(global).concat('__restore').map((key) => [key, getOwnPropertyDescriptor(global, key)?.value]);
const names = new Set(baseline.map(([key]) => key));
global.__frozenCount = seen.size;
names.add('__frozenCount'); 
const blank = /(?:)/, exec = Function.prototype.call.bind(RegExp.prototype.exec);
global.__restore = () => {
  // `RegExp.lastMatch`, `RegExp.input` and `RegExp.$1` keep the text of the last match in the realm.
  exec(blank, '');
  let dirty = 0;
  const keys = ownKeys(global);
  if (keys.length !== names.size) for (const key of keys) if (!names.has(key)) { dirty++; if (!delete global[key]) return -1; }
  for (let i = 0; i < baseline.length; i++) {
    const [key, value] = baseline[i];
    if (value !== undefined && !is(global[key], value)) { dirty++; global[key] = value; }
  }
  return dirty;
};
baseline.find(([key]) => key === '__restore')[1] = global.__restore;
};
