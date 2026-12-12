import { readFileSync, writeFileSync, mkdirSync } from 'node:fs'
import { gzipSync } from 'node:zlib'
import { transformSync } from 'esbuild'
import { bundle, site, sqlDemo } from '../home-preview.mjs'
import { mark, scenes } from './art.mjs'
import { first, symbols, favicon } from './symbols.mjs'
const icon = `<link rel="icon" href="data:image/svg+xml,${encodeURIComponent(favicon())}">`

const read = file => readFileSync(new URL(file,import.meta.url), 'utf8')
const names = Object.keys(scenes)
const size = chunks => chunks.reduce((n,x)=>n+gzipSync(x).length,0)
const es = site('pages/es/index.html')
const en = site('index.html')
const original = site('home.js')
const css = transformSync([
  site('styles.css').replace(/^@import.*$/m,''),
  site('home.css'), read('nature.css')
].join('\n'),{loader:'css',minify:true}).code

function page(spanish, themes) {
  const title = spanish ? '<span>Crea tu app.</span> <em>Llévatela contigo.</em>' : '<span>Build your app.</span> <em>Take it with you.</em>'
  const text = spanish ? 'Descríbela con palabras o edita sus archivos. Puedes moverla a otro servidor con sus cuentas, datos y permisos.' : 'Describe it in words or edit its files. Move it to another server with its accounts, data and access rules.'
  const tag = spanish ? 'Plataforma de código abierto' : 'Open source platform'
  const example = spanish ? 'Probar la demo' : 'Try the demo'
  const src = spanish ? es : en
  const get = re => src.match(re)[0]
  const actions = get(/<div class="actions hero-actions">[\s\S]*?<\/div>/)
  const note = get(/<p class="small hero-note".*<\/p>/)
  const facts = get(/<ul class="facts"[\s\S]*?<\/ul>/)
  const sample = themes.includes('marea') ? `<div class="sample">
    <div class="app-bar"><span class="dot"></span><span class="app-url">${spanish?'futbol':'football'}.konae.example.com</span></div>
    <div class="app-body" data-appview="sample"></div><a href="#demo">${example} ↓</a></div>` : ''
  const hero = `<div class="intro">
    ${themes.map(name=>`<div aria-hidden="true" class="scene art-${name}">${scenes[name]}</div>`).join('')}
    <div class="words">
      <p class="chip">${tag}</p>
      <h1 class="display" id="title">${title}</h1>
      <p class="lede hero-lede">${text}</p>
      ${actions}
    </div>${sample}
  </div>`
  return src.replace(/<link rel="icon"[\s\S]*?<\/head>/,icon+'</head>')
    .replace(/(<a class="logo"[^>]*>)<svg[\s\S]*?<\/svg>/g, (_, link) => link + mark('currentColor'))
    .replace('      '+facts,'')
    .replace(/<div class="travel">[\s\S]*?(?=<figure id="demo")/, () => hero + facts)
    .replace('</figure>',()=>'</figure>'+note)
    .replace(/<html lang=/,`<html class="${themes[0]}" lang=`)
}

// The SQL section retains its static example if the optional module fails to load.
const stats = [es,site('styles.css'),site('home.css'),original,site('i18n.js'),sqlDemo]
console.log('Spanish home, separate gzip streams in bytes, excluding remote fonts and favicon')
console.log('Current', size(stats), 'including SQL', size(stats.slice(-1)))
const js = bundle(false)
for(const name of names) {
  const asset = page(true,[name]).replace('</head>', '<link rel="stylesheet" href="../preview.css"><script type="module" src="../home.js"></script></head>')
  console.log(name,size([asset,css,js]),'including SVG',size([scenes[name]]))
  if(process.argv[2]) {
    const out = process.argv[2]+'/'+name
    mkdirSync(out+'/es',{recursive:true})
    writeFileSync(out+'/es/index.html',asset)
    writeFileSync(out+'/index.html',page(false,[name]).replace('</head>','<link rel="stylesheet" href="preview.css"><script type="module" src="home.js"></script></head>'))
    writeFileSync(out+'/home.js',js)
    writeFileSync(out+'/preview.css',css)
    writeFileSync(out+'/sql-demo.generated.mjs',stats.at(-1))
  }
}

const body = spanish => page(spanish,names).split('<body>')[1].split('</body>')[0]
const controls = `<aside class="picker" aria-label="Diseño">
  <div class="themes">${names.map(name=>`<button type="button" value="${name}">${name[0].toUpperCase()+name.slice(1)}</button>`).join('')}</div>
  <label>Logo <select name="symbol">${Object.keys(symbols).map(name=>`<option value="${name}" data-path="${symbols[name]}" data-icon="${encodeURIComponent(favicon(name))}"${name===first?' selected':''}>${name}</option>`).join('')}</select></label>
</aside>`
const preview = `<!doctype html><html lang="es" class="irati" data-apps="konae.app"><head>
<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Konae · Irati / Herbario / Marea</title>
${icon}<style>${css}${read('picker.css')}</style></head>
<body>${controls}<div id="site">${body(true)}</div><template id="english">${body(false)}</template>
<script>${read('picker.js')}</script><script>${bundle(true)}</script></body></html>`
writeFileSync(new URL('Konae.html',import.meta.url),preview)
