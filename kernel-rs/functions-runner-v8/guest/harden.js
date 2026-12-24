// A realm that serves several requests must not let one request change what the next one finds.

const { ownKeys, getOwnPropertyDescriptor, defineProperty, getPrototypeOf, isExtensible, set } = Reflect;
const { freeze, is, preventExtensions } = Object;
const isView = ArrayBuffer.isView;
const objectLike = (value) => (typeof value === 'object' && value !== null) || typeof value === 'function';

// The build adds a function that returns every variable at the top of the guest bundle.
let bindings;
export function shareBindings(found) { bindings = found; }

// Syntax and built-in methods hand out objects whose prototypes no global names.
function* unnamed() {
  const generator = function* () {}, asyncGenerator = async function* () {};
  yield* [generator, asyncGenerator, async () => {}, generator(), asyncGenerator(), [].values(), new Map().values(), new Set().values(),
    ''[Symbol.iterator](), 'a'.matchAll(/a/g), [].values().map((item) => item), Iterator.from({ next() {} }), new Error(), crypto.subtle];
  const segments = new Intl.Segmenter().segment('a');
  yield* [segments, segments[Symbol.iterator]()];
  const { prepareStackTrace } = Error;
  Error.prepareStackTrace = (error, sites) => sites;
  const sites = new Error().stack;
  Error.prepareStackTrace = prepareStackTrace;
  yield* sites;
  yield* bindings();
}

function* reachable() {
  const seen = new Set([globalThis]);
  const pending = [];
  const add = (value) => {
    if (objectLike(value) && !seen.has(value)) { seen.add(value); pending.push(value); }
  };
  const addSlots = (object) => {
    for (const key of ownKeys(object)) {
      const { value, get, set } = getOwnPropertyDescriptor(object, key);
      add(value); add(get); add(set);
    }
  };
  for (const value of unnamed()) add(value);
  add(getPrototypeOf(globalThis));
  addSlots(globalThis);
  while (pending.length) {
    const object = pending.pop();
    yield object;
    add(getPrototypeOf(object));
    addSlots(object);
  }
}

// Returns a function that tells whether anything the realm started with has changed since.
export function audit() {
  const slots = [];
  for (const object of [globalThis, ...reachable()]) {
    if (isView(object)) continue;
    const keys = ownKeys(object);
    slots.push([object, getPrototypeOf(object), keys.length, keys.map((key) => [key, getOwnPropertyDescriptor(object, key)])]);
  }
  return () => slots.some(([object, prototype, count, before]) => getPrototypeOf(object) !== prototype
    || (object !== globalThis && ownKeys(object).length !== count)
    || before.some(([key, slot]) => {
      const now = getOwnPropertyDescriptor(object, key);
      return !now || !is(now.value, slot.value) || now.get !== slot.get || now.set !== slot.set;
    }));
}

// A frozen prototype refuses `instance.toString = f` as well. These names stay assignable on descendants.
// `constructor` and `then` of arrays and promises are left out, because V8 turns off its fast paths for them.
const errors = [Error, AggregateError, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError];
const overridable = new Map([
  [Object.prototype, ownKeys(Object.prototype).filter((key) => key !== '__proto__')],
  [Function.prototype, ['constructor', 'toString', 'bind', 'call', 'apply']],
  [Array.prototype, ['toString', 'push', 'concat']],
  [Iterator.prototype, ['toString', 'constructor', Symbol.toStringTag]],
  ...errors.map((error) => [error.prototype, ['constructor', 'message', 'name', 'toString']]),
]);

function keepOverridable(prototype, key) {
  const slot = getOwnPropertyDescriptor(prototype, key);
  if (!slot || !('value' in slot)) return;
  const { value } = slot;
  const accessors = {
    get() { return value; },
    set(next) {
      if (this === prototype) throw new TypeError(`Cannot assign to read only property '${String(key)}' of a built-in object`);
      if (!defineProperty(this, key, { value: next, writable: true, enumerable: true, configurable: true })) {
        throw new TypeError(`Cannot assign to read only property '${String(key)}' of object`);
      }
    },
  };
  // `get-intrinsic`, which many npm packages use, reads the built-in object from here instead of taking the getter for it.
  accessors.get.originalValue = value;
  freeze(accessors.get);
  freeze(accessors.set);
  defineProperty(prototype, key, { ...accessors, enumerable: slot.enumerable, configurable: false });
}

const blank = /(?:)/;
const exec = Function.prototype.call.bind(RegExp.prototype.exec);

// Freezes the realm. Returns a function that undoes what a request did to the global object and to the two
// `Error` settings that V8 reads, and tells whether it could.
export function harden() {
  Error.prepareStackTrace = undefined;
  const { stackTraceLimit } = Error;
  // The accessors below hide the functions that they return, so the walk comes first.
  const objects = [...reachable()];
  for (const [prototype, keys] of overridable) for (const key of keys) keepOverridable(prototype, key);
  for (const object of objects) {
    if (isView(object)) continue;
    if (object !== Error) { freeze(object); continue; }
    for (const key of ownKeys(Error)) {
      const slot = getOwnPropertyDescriptor(Error, key);
      const setting = key === 'stackTraceLimit' || key === 'prepareStackTrace';
      if ('value' in slot) defineProperty(Error, key, { configurable: false, writable: setting });
    }
    preventExtensions(Error);
  }
  const prototype = getPrototypeOf(globalThis);
  const names = new Set();
  const values = [];
  for (const key of ownKeys(globalThis)) {
    const slot = getOwnPropertyDescriptor(globalThis, key);
    names.add(key);
    // Without this an app could turn a global into an accessor that `is` below would not notice.
    if (slot.configurable) defineProperty(globalThis, key, { configurable: false });
    if (slot.writable) values.push([key, slot.value]);
  }
  return () => {
    try {
      if (getPrototypeOf(globalThis) !== prototype) return false;
      for (const key of ownKeys(globalThis)) if (!names.has(key) && !delete globalThis[key]) return false;
      // `set` also tells when a request made the global read-only.
      for (let i = 0; i < values.length; i++) if (!set(globalThis, values[i][0], values[i][1])) return false;
      Error.stackTraceLimit = stackTraceLimit;
      Error.prepareStackTrace = undefined;
      // `RegExp.lastMatch`, `RegExp.input` and `RegExp.$1` keep the text of the last match in the realm.
      exec(blank, '');
      return isExtensible(globalThis);
    } catch {
      return false;
    }
  };
}
