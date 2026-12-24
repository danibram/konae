import { records } from './records.mjs';
// Module state a handler may change. A fresh context must always report 1.
let calls = 0;
const read = records('public');
export function handler(request, context) {
  calls++;
  globalThis.leak = (globalThis.leak ?? 0) + 1;
  if (request.url.endsWith('/state')) return Response.json({ calls, leak: globalThis.leak });
  if (request.url.endsWith('/hello')) return Response.json({ message: 'Hello' });
  return read(request, context);
}
