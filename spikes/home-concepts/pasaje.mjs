// Build an isolated preview using the current site's two pages and existing demo.
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { gzipSync } from 'node:zlib'
import { buildSync, transformSync } from 'esbuild'
import { logo, red, svg, pass } from './drawings.mjs'

const read = file => readFileSync(new URL(file,import.meta.url),'utf8')
const site = file => read('../../examples/site/'+file)
const icon = logo(0,red)
const favicon = `<link rel="icon" href="data:image/svg+xml,${encodeURIComponent(icon)}">`
const arrow = '<svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M2 12H22M14 4L22 12L14 20"/></svg>'
const down = arrow.replace('<path ','<path transform="rotate(90 12 12)" ')
export function ticket(es) {
  const labels = es ? ['Permisos','Cuentas','Datos','Fútbol del','sábado','futbol/'] : ['Permissions','Accounts','Data','Saturday','football','football/']
  const order = ['Permisos','Cuentas','Datos','Club de','lectura','club-de-lectura/']
  return pass().replace(/>([^<]+)<\/text>/g, (_,text)=>`>${labels[order.indexOf(text)]??text}</text>`)
    .replaceAll('font-size="53"','font-size="47"').replace('x="247" y="264"','x="309" y="264"')
}
function page(es) {
  const doc = site(es?'pages/es/index.html':'index.html')
  const title = es ? 'Tu app, lista<br>para llevar.' : 'Your app,<br>ready to go.'
  const tag = es ? 'Apps web de código abierto' : 'Open source web apps'
  const lede = es ? 'Descríbela o escribe el código. Si cambias de servidor, las cuentas, los datos y los permisos viajan juntos en una carpeta.' : 'Describe it or write the code. When you switch servers, accounts, data and access rules travel together in one folder.'
  const invitation = doc.match(/<a class="ui-button ui-button-primary btn-lg"[^>]+>[^<]+<\/a>/)[0]
  const steps = es ? ['Prueba la app','Comparte el enlace','Cambia de servidor'] : ['Try the app','Share the link','Switch servers']
  const links = ['demo','how','keep'].map((id,i)=>`<a href="#${id}"><b>0${i+1}</b>${steps[i]}</a>`)
  const travel = `<div class="travel">
    <div><p class="chip">${tag}</p>
    <h1 id="title" class="display">${title}</h1>
    <p class="lede hero-lede">${lede}</p>
    <div class="actions hero-actions">${invitation.replace('</a>',arrow+'</a>')}
      <a class="secondary" href="#keep">${es?'Ver cómo se mueve':'See how it moves'}${down}</a>
    </div></div>
    ${svg(560,570,ticket(es)).replace('<svg ','<svg class="tickets" ')}
  </div>
  <nav class="route" aria-label="${es?'Recorrido de la app':'App walkthrough'}">${links.join(arrow)}</nav> `
  const next = es ? 'Mueve la app y comprueba la lista' : 'Move the app and check the list'
  return doc.replace(/<link rel="icon"[\s\S]*?<\/head>/,favicon+'</head>')
    .replace(/<p class="chip"[\s\S]*?(?=<p class="small hero-note")/,()=>travel)
    .replaceAll('>Konae</a>', '>'+icon+'Konae</a>')
    .replace('<figure class="studio"', '<figure id="demo" class="studio"')
    .replace('</figure>',`</figure><a class="next" href="#keep">${next}${down}</a>`)
}

const css = transformSync([site('styles.css').replace(/^@import.*$/m,''),site('home.css'),read('pasaje.css')].join('\n'),{loader:'css',minify:true}).code
const original = site('home.js')
const client = original.replace(/^import .*sql-demo.*$/m,'')
  .replace('if (check) {',`if (check) {
  async function enable() {
    const {limitIndex,sqlTokens,unboundedQueryReason}=await import("./sql-demo.generated.mjs");`)
  .replace('redraw.push(judge);',`judge();
  }
  const load=()=>enable().catch(console.warn);
  if ("IntersectionObserver" in window) {
    const observer=new IntersectionObserver(entries=>{
      if(entries.some(entry=>entry.isIntersecting)){observer.disconnect();load()}
    },{rootMargin:"600px"});
    observer.observe(check);
  } else load();`)
  // Start with a usable list. The original build animation remains on Replay.
  .replace(/if \(reduced \|\| !\("IntersectionObserver" in window\)\) finish\(\);[\s\S]+?seen.observe\(studio\);\s*}/,'finish();')
const bundle = inline => buildSync({
  stdin:{contents:inline ? client.replace('const { protocol, hostname, port, pathname } = location;', 'const protocol="https:",hostname="konae.es",port="",pathname="/preview";') : client,
    resolveDir:fileURLToPath(new URL('../../examples/site/',import.meta.url))},
  external:inline ? [] : ['./sql-demo.generated.mjs'],
  bundle:true, write:false, minify:true, format:inline?'iife':'esm', target:'es2022'
}).outputFiles[0].text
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
const html=es=>page(es).replace('</head>',`<link rel="stylesheet" href="${es?'../':''}pasaje.css"><script type="module" src="${es?'../':''}pasaje.js"></script></head>`)
console.log('gzip bytes for Spanish HTML, local CSS and initial JS')
console.log('Current',size(site('pages/es/index.html'),site('styles.css'),site('home.css'),original,site('i18n.js'),site('sql-demo.generated.mjs')))
console.log('Pasaje',size(html(true),css,js),'SQL deferred',size(site('sql-demo.generated.mjs')),'Offline both languages incl. SQL',size(preview))
if(process.argv[2]){
  const dir=process.argv[2]
  mkdirSync(dir+'/es',{recursive:true})
  for(const [file,content] of Object.entries({'index.html':html(false),'es/index.html':html(true),'pasaje.css':css,'pasaje.js':js,'sql-demo.generated.mjs':site('sql-demo.generated.mjs')})) {
    writeFileSync(dir+'/'+file,content)
  }
}
