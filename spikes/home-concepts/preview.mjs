import {readFileSync,writeFileSync} from 'node:fs'
import {red,lime,pop,logo,svg,pass,football,book,pointer,scribble} from './drawings.mjs'
const names=['Pasaje','Diálogo','Ronda']
const site='https://konae.es', docs=site+'/docs/'
const invite='<a class="invite" href="https://konae.app/p/invitation/?lang=es">Pide una invitación <span aria-hidden="true">→</span></a>'
const header=i=>`<header>
<a class="brand" href="${site}/es/">${logo(i,[red,lime,pop][i])}Konae</a>
<nav><a href="${site}/es/#examples">Ejemplos</a><a href="${docs}">Documentación</a><a href="https://github.com/danibram/konae">GitHub ↗</a></nav>
<a class="en" href="${site}/" lang="en">English</a><a class="login" href="https://app.konae.es/">Entrar</a>
</header>`
const take=`<article id="pasaje">${header(0)}
<div class="travel"><div><p class="eyebrow">Apps web de código abierto</p>
<h1>Tu app, lista<br>para llevar.</h1>
<p>Descríbela o escribe el código. Si cambias de servidor, las cuentas, los datos y los permisos viajan juntos en una carpeta.</p>
<div class="actions">${invite}<button data-open="move">Ver cómo se mueve ↓</button></div></div>
<div class="tickets">${svg(560,570,pass())}</div></div>
<div class="route"><a href="${docs}guides/first-app-from-the-editor">01　Crea la app</a><span>→</span><a href="${site}/es/#how">02　Comparte el enlace</a><span>→</span><a href="${docs}guides/take-the-app-elsewhere">03　Elige dónde alojarla</a></div>
<dialog id="move"><h2>Una carpeta por app</h2><p>Exporta la app con sus datos. La carpeta incluye las páginas, las cuentas, los archivos y los permisos.</p><p>Ábrela con el Kernel en otro servidor. Los usuarios vuelven a entrar con sus contraseñas. Tendrás que configurar de nuevo los secretos y el acceso con Google si los usabas.</p><a href="${docs}guides/take-the-app-elsewhere">Ver la guía de exportación ↗</a><form method="dialog"><button>Cerrar</button></form></dialog></article>`
const edit=`<article id="dialogo" hidden>${header(1)}
<div class="codeIntro"><h1>Una app. Dos formas<br><em>de crearla.</em></h1>
<p>Descríbela o edita sus archivos. Konae aplica las mismas reglas en ambos casos.</p>
<div class="actions">${invite}<a href="${docs}guides/edit-files-with-the-cli">Probar en mi ordenador ↗</a></div></div>
<div class="editor"><section class="files"><div class="topline"><button aria-pressed="true" aria-controls="prompt">Con palabras</button><button aria-pressed="false" aria-controls="code">En el archivo</button>${svg(76,84,pointer())}</div>
<p id="prompt">«Quiero una lista para el fútbol del sábado. Hay 14 plazas y cualquiera puede ver quién va».</p>
<div hidden id="code"><strong>actions.json · Consulta de la lista</strong><pre>"players.list": {
  "kind": "query",
  "access": "anonymous",
  "statement":
    "SELECT name FROM players LIMIT 14"
}</pre></div></section>
<section class="demo"><div class="topline">Vista previa <small>futbol.konae.example.com</small></div>
<h2>Fútbol del sábado</h2><p role="status" id="status">10 de 14 plazas ocupadas</p>
<progress max="14" value="10" aria-label="Plazas ocupadas"></progress>
<div class="people"><b>A</b><b>B</b><b>D</b><b>+7</b><button id="join" aria-pressed="false">Apuntarme</button></div>
</section></div></article>`
const examples=[
 ['Fútbol del sábado','Una lista con 14 plazas. Cualquiera puede ver quién juega. Prueba a apuntarte en la demo.','#dialogo'],
 ['Club de lectura','Solo entran los lectores invitados. Pueden compartir archivos con el club y guardar otros en privado.',docs+'examples'],
 ['Reserva de salas','Los horarios se ven en un tablero. El personal puede reservar una sala si la franja sigue libre.',docs+'examples']
]
const group=`<article id="ronda" hidden>${header(2)}
<div class="club"><div class="ball">${svg(280,300,football())}</div><div class="book">${svg(280,300,book())}</div><div class="middle">
<p class="eyebrow">Para clubes, equipos y amigos</p><h1>Tu grupo merece<br><span>su propia app.${svg(580,38,scribble())}</span></h1>
<p>Cuéntale a Konae qué necesitas y comparte el enlace.<br>Tú decides quién entra y qué puede hacer.</p>
${invite}</div></div>
<a class="down" href="#ideas" aria-label="Ver ejemplos">↓</a>
<div id="ideas">${examples.map(([t,d,url])=>`<a href="${url}"><strong>${t} <span>↗</span></strong>${d}</a>`).join('')}</div></article>`
const styles=readFileSync('preview.css','utf8')
const script=readFileSync('preview.js','utf8')
writeFileSync('Konae-conceptos.html',`<!doctype html><html lang="es"><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Konae · Tres portadas</title><style>${styles}</style><body>
<main>${take}${edit}${group}</main>
<aside aria-label="Comparar portadas">${names.map((n,i)=>`<button aria-pressed="${i===0}" aria-controls="${['pasaje','dialogo','ronda'][i]}">${n}</button>`).join('')}</aside>
<script>${script}</script></body></html>`)
