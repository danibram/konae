import { build } from 'esbuild';
import { createRequire } from 'node:module';
const polyfill = createRequire(import.meta.url).resolve('web-streams-polyfill');
for (const [name, streams] of [['full', polyfill], ['lean', new URL('./streams-stub.js', import.meta.url).pathname]]) {
  await build({ entryPoints: [new URL('./entry.js', import.meta.url).pathname], outfile: new URL(`./out/${name}.js`, import.meta.url).pathname,
    bundle: true, format: 'iife', platform: 'browser', target: 'esnext', alias: { 'web-streams-polyfill': streams }, logLevel: 'warning' });
}
// The realm runs once. The app bundle becomes a factory that the worker calls for every request.
const polyfillPath = polyfill;
await build({ entryPoints: [new URL('./realm-entry.js', import.meta.url).pathname], outfile: new URL('./out/realm.js', import.meta.url).pathname,
  bundle: true, format: 'iife', platform: 'browser', target: 'esnext', alias: { 'web-streams-polyfill': polyfillPath }, logLevel: 'warning' });
for (const name of ['trie', 'hono-default', 'hoisted', 'plain', 'leaky']) {
  await build({ entryPoints: [new URL(`./app-${name}.js`, import.meta.url).pathname], outfile: new URL(`./out/app-${name}.js`, import.meta.url).pathname,
    bundle: true, format: 'iife', globalName: '__app', platform: 'browser', target: 'esnext', logLevel: 'warning',
    banner: { js: '__install(function () { "use strict";' }, footer: { js: 'return __app; });' } });
}
await build({ entryPoints: [new URL('./shared-entry.js', import.meta.url).pathname], outfile: new URL('./out/shared.js', import.meta.url).pathname,
  bundle: true, format: 'iife', platform: 'browser', target: 'esnext', logLevel: 'warning' });
await build({ entryPoints: [new URL('./realm-frozen-entry.js', import.meta.url).pathname], outfile: new URL('./out/realm-frozen.js', import.meta.url).pathname,
  bundle: true, format: 'iife', platform: 'browser', target: 'esnext', alias: { 'web-streams-polyfill': polyfillPath }, logLevel: 'warning' });
