const designButtons=document.querySelectorAll('aside button')
function showPage(){
  const target=location.hash.slice(1)
  const id=target==='ideas'?'ronda':target
  const page=[...designButtons].find(b=>b.getAttribute('aria-controls')===id) || designButtons[0]
  for(const button of designButtons) {
    button.setAttribute('aria-pressed',String(page===button))
    document.getElementById(button.getAttribute('aria-controls')).hidden=page!==button
  }
  if(target==='ideas') document.getElementById('ideas').scrollIntoView()
  else window.scrollTo(0,0)
}
for (const b of designButtons) b.onclick=()=>{location.hash=b.getAttribute('aria-controls');showPage()}
window.addEventListener('hashchange',showPage)
showPage()
document.querySelector('[data-open]').onclick=()=>document.getElementById('move').showModal()
const modes=document.querySelectorAll('.files button')
for(const mode of modes) mode.onclick=()=>{
  for(const b of modes){
    b.setAttribute('aria-pressed',String(b===mode))
    document.getElementById(b.getAttribute('aria-controls')).hidden=b!==mode
  }
}
const join=document.getElementById('join')
join.onclick=()=>{
  const on=join.getAttribute('aria-pressed')!=='true'
  join.setAttribute('aria-pressed',String(on))
  join.textContent=on?'Borrarme':'Apuntarme'
  document.querySelector('progress').value=on?11:10
  document.getElementById('status').textContent=on?'11 de 14 plazas ocupadas · Estás en la lista':'10 de 14 plazas ocupadas'
  document.querySelector('.people b:last-of-type').textContent=on?'+8':'+7'
}
