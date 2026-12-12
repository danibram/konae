// Build an isolated preview using the current site's two pages and existing demo.
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs'
import { bundle, site, sqlDemo } from '../home-preview.mjs'
import { gzipSync } from 'node:zlib'
import { transformSync } from 'esbuild'
import { logo, red } from './drawings.mjs'

const read = file => readFileSync(new URL(file,import.meta.url),'utf8')
const icon = logo(0,red)
const favicon = `<link rel="icon" href="data:image/svg+xml,${encodeURIComponent(icon)}">`
function page(es) {
  return site(es ? 'pages/es/index.html' : 'index.html')
    .replace(/<link rel="icon"[\s\S]*?<\/head>/, favicon + '</head>')
}

const css = transformSync([site('styles.css').replace(/^@import.*$/m,''),site('home.css'),read('pasaje.css')].join('\n'),{loader:'css',minify:true}).code
const original = site('home.js')
// Start with a usable list. The original build animation remains on Replay.
const body = es => page(es).split('<body>')[1].split('</body>')[0]
const preview = `<!doctype html><html lang="es" data-apps="konae.app"><head>
<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Konae · Pasaje</title>${favicon}<style>${css}</style></head>
<body><div id="preview-page">${body(true)}</div><template id="english">${body(false)}</template>
<script>
if(new URLSearchParams(location.search).get("lang")==="en"){
  document.documentElement.lang="en";
  document.getElementById("preview-page").replaceChildren(document.getElementById("english").content);
}
document.getElementById("english").remove();
const language=document.querySelector(".lang");
language.href="?lang="+language.lang;
for (const el of document.querySelectorAll(".logo")) el.href="#main";
</script>
<script>${bundle(true)}</script></body></html>`
writeFileSync(new URL('Konae-Pasaje.html',import.meta.url),preview)
const js=bundle(false)
const size=(...chunks)=>chunks.reduce((n,x)=>n+gzipSync(x).length,0)
const html=es=>page(es).replace('</head>',`<link rel="stylesheet" href="${es?'../':''}pasaje.css"><script type="module" src="${es?'../':''}home.js"></script></head>`)
console.log('gzip bytes for Spanish HTML, local CSS and initial JS')
console.log('Current',size(site('pages/es/index.html'),site('styles.css'),site('home.css'),original,site('i18n.js'),sqlDemo))
console.log('Pasaje',size(html(true),css,js),'SQL deferred',size(sqlDemo),'Offline both languages incl. SQL',size(preview))
if(process.argv[2]){
  const dir=process.argv[2]
  mkdirSync(dir+'/es',{recursive:true})
  for(const [file,content] of Object.entries({'index.html':html(false),'es/index.html':html(true),'pasaje.css':css,'home.js':js,'sql-demo.generated.mjs':sqlDemo})) {
    writeFileSync(dir+'/'+file,content)
  }
}
