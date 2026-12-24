import './realm-entry.js';
import './harden.js';
const invoke = globalThis.__invoke;
let restore;
const harden = globalThis.__harden;
globalThis.__invoke = (input) => { restore(); return invoke(input); };
globalThis.__harden = () => { harden(); restore = globalThis.__restore; };
