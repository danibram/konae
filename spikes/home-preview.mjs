import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { buildSync } from 'esbuild'

const root = new URL('../examples/site/', import.meta.url)
export const site = file => readFileSync(new URL(file, root), 'utf8')
export const sqlDemo = site('public/sql-demo.generated.mjs')

export function bundle(inline) {
  let client = site('home.js')
  if (inline) {
    client = client
      .replace('const { protocol, hostname, port, pathname } = location;',
        'const protocol="https:",hostname="konae.es",port="",pathname="/preview";')
      .replace(/^  const source = new URL\("sql-demo\.generated\.mjs".*$/m, '')
      .replace('import(source.href)', 'import("./public/sql-demo.generated.mjs")')
    if (!client.includes('import("./public/sql-demo.generated.mjs")') || client.includes('script[src*="home.js"]')) {
      throw new Error('Update the offline preview to match the SQL loader in home.js')
    }
  }
  return buildSync({
    stdin: { contents: client, resolveDir: fileURLToPath(root) },
    bundle: true, write: false, minify: true,
    format: inline ? 'iife' : 'esm', target: 'es2022'
  }).outputFiles[0].text
}
