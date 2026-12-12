import {writeFileSync, readFileSync} from 'node:fs'
import {ink,red,blue,lime,plum,pop,sign,logo,group,rect,txt,path,svg,repeat,dot,pass,book,football,scribble,pointer} from './drawings.mjs'
const paper='#f8f6ee',cream='#ffefde',black='#0c1449',white='#ffffff'
const sans='HelveticaNeue',bold='HelveticaNeue-Bold',round='AvenirNext-Bold',body='AvenirNext-Medium',mono='Menlo',serif='Georgia-Bold'
const names=['Pasaje','Diálogo','Ronda']
const central=(x,y,t,size,c,font=bold,k=0)=>txt(x,y,t,size,c,font,k,'middle')
const rule=(x,y,w,c)=>rect(x,y,w,1,c)
const arrow=(x,y,c,a=0)=>group(x,y,path('M0 0H19M11 -8L19 0L11 8','none',c,2.2),1,a)
const wordmark=(i,x,y,s=1,inverse=false)=>{
 const c=inverse?white:[ink,white,plum][i]
 const icon=inverse?white:[red,lime,pop][i]
 return group(x,y,sign(i,icon)+txt(49,31,i===2?'konae':'Konae',i===2?40:36,c,[bold,round,round][i],-2.2),s)
}
function nav(i){
 const c=[ink,white,plum][i]
 return wordmark(i,94,30)+txt(410,56,'Ejemplos',16,c,body)+txt(525,56,'Documentación',16,c,body)+txt(697,56,'GitHub',16,c,body)+arrow(762,53,c,-45)+txt(1127,56,'English',16,c,body)+rect(1223,27,121,44,i===2?plum:'none',[0,8,24][i],c,1.4)+central(1283,55,'Entrar',16,i===2?cream:c,round)
}
function button(x,y,w,t,bg,fg,r){
 return rect(x,y,w,58,bg,r)+txt(x+24,y+36,t,18,fg,round,-.5)+arrow(x+w-46,y+30,fg)
}
const passArt=pass()
const pasaje=rect(0,0,1440,840,paper)+nav(0)+rule(96,99,1248,ink)
 +dot(104,198,7,red)+txt(126,204,'APPS WEB DE CÓDIGO ABIERTO',15,ink,mono,1.4)
 +txt(88,341,'Tu app, lista',111,ink,bold,-6.2)+txt(88,449,'para llevar.',111,ink,bold,-6.2)
 +txt(97,521,'Descríbela o escribe el código. Si cambias de servidor,',23,ink,sans,-.5)
 +txt(97,554,'las cuentas, los datos y los permisos viajan juntos',23,ink,sans,-.5)
 +txt(97,587,'en una carpeta.',23,ink,sans,-.5)
 +button(96,634,247,'Pide una invitación',ink,white,0)+txt(377,670,'Ver cómo se mueve',17,ink,bold,-.3)+arrow(557,655,ink,90)
 +group(752,123,passArt,1.03)
 +rule(96,753,1248,ink)+txt(96,800,'01   Crea la app',19,ink,bold,-.5)+arrow(446,795,ink)+txt(525,800,'02   Comparte el enlace',19,ink,bold,-.5)+arrow(872,795,ink)+txt(952,800,'03   Elige dónde alojarla',19,ink,bold,-.5)
const grid=`<defs><pattern id="grid" width="32" height="32" patternUnits="userSpaceOnUse"><circle cx="2" cy="2" r="1.25" fill="#606ae1"/></pattern></defs>`+rect(0,0,1440,840,'url(#grid)')
const desktop=rect(128,475,1184,427,'#101862',22,'#7a83ff',1.8)
 +rect(148,495,562,344,'#181f89',12)+rect(730,495,562,344,'#f3f5ff',12)
 +rect(172,518,164,43,lime,8)+central(254,546,'Con palabras',16,black,round)+central(420,546,'En el archivo',16,white,body)
 +rule(172,583,512,'#4850ab')+txt(177,644,'«Quiero una lista para el fútbol',27,white,body,-.9)
 +txt(177,683,'del sábado. Hay 14 plazas y',27,white,body,-.9)+txt(177,722,'cualquiera puede ver quién va».',27,white,body,-.9)
 +dot(765,540,6,'#39ad7a')+txt(783,546,'Vista previa',16,black,round)+txt(1010,545,'futbol.konae.example.com',15,'#505580',mono)
 +rule(758,581,504,'#c7cdef')+txt(760,643,'Fútbol del sábado',34,black,round,-1.7)
 +txt(760,682,'10 de 14 plazas ocupadas',18,black,body)+rect(760,706,496,10,'#d7dcfc',5)+rect(760,706,354,10,blue,5)
 +['A','B','D','+7'].map((x,i)=>dot(784+i*54,774,23,['#ffd275','#ffa6bc','#b8b5fb','#d9defd'][i])+central(784+i*54,780,x,16,black,round)).join('')+rect(1094,748,160,52,blue,9)+central(1174,781,'Apuntarme',18,white,round)
 +group(475,552,pointer(),.83)
const dialogo=rect(0,0,1440,840,blue)+grid+nav(1)
 +central(720,219,'Una app. Dos formas',88,white,round,-5.3)+central(720,308,'de crearla.',88,lime,round,-5.3)
 +central(720,362,'Descríbela o edita sus archivos. Konae aplica las mismas reglas en ambos casos.',21,white,body,-.42)
 +button(472,392,248,'Pide una invitación',lime,black,9)+txt(759,428,'Probar en mi ordenador',17,white,round,-.4)+arrow(976,428,white,-45)
 +desktop
const ronda=rect(0,0,1440,840,cream)+nav(2)
 +central(720,190,'PARA CLUBES, EQUIPOS Y AMIGOS',14,plum,'AvenirNext-DemiBold',2.4)
 +central(720,306,'Tu grupo merece',92,plum,serif,-4.7)+central(720,410,'su propia app.',92,plum,serif,-4.7)
 +group(466,430,scribble(),.92)
 +central(720,504,'Cuéntale a Konae qué necesitas y comparte el enlace.',22,plum,body,-.5)
 +central(720,536,'Tú decides quién entra y qué puede hacer.',22,plum,body,-.5)
 +button(594,578,252,'Pide una invitación',plum,white,32)
 +group(31,319,football(),1.15,-7)+group(1104,266,book(),1.13,7)
 +group(701,694,arrow(15,0,plum,90))
 +rect(75,765,410,160,'#ffb0bd',23)+rect(515,765,410,160,'#a4c4ff',23)+rect(955,765,410,160,'#ffd16a',23)
 +['Fútbol del sábado','Club de lectura','Reserva de salas'].map((t,i)=>txt(107+i*440,821,t,26,plum,round,-1.25)+arrow(425+i*440,815,plum,-45)).join('')
let sheet=''
for (const [i,design] of [pasaje,dialogo,ronda].entries()){
 const filename=['Pasaje','Dialogo','Ronda'][i]
 const color=[ink,blue,plum][i],bg=[paper,blue,cream][i], accent=[red,lime,pop][i],text=i===1?white:color
 const frame=svg(1440,840,design)
 writeFileSync('/tmp/'+filename+'.svg',frame)
 writeFileSync(filename+'.svg',logo(i,color).replace('aria-hidden="true"','role="img" aria-label="Konae"'))
 sheet+=group(i*460,0,rect(0,0,460,436,bg)+txt(42,57,'0'+(i+1),17,text,mono)+txt(85,57,names[i],20,text,round,-.5)+group(148,108,sign(i,accent),4.1)+wordmark(i,119,311,1.42))
}
writeFileSync('/tmp/Identidades.svg',svg(1380,436,sheet))
