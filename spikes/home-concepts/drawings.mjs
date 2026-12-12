export const ink = '#171a19', red='#ff5326', blue='#2530bd', lime='#caff6c', plum='#43172b', pop='#fe583d'
export const group=(x,y,inside,z=1,angle=0)=>`<g transform="translate(${x} ${y}) rotate(${angle}) scale(${z})">${inside}</g>`
export const rect=(x,y,w,h,fill,r=0,s='none',sw=1)=>`<rect x="${x}" y="${y}" width="${w}" height="${h}" rx="${r}" fill="${fill}" stroke="${s}" stroke-width="${sw}"/>`
export const dot=(x,y,r,fill)=>`<circle cx="${x}" cy="${y}" r="${r}" fill="${fill}"/>`
export const txt=(x,y,t,size,fill=ink,font='HelveticaNeue-Bold',spacing=0,anchor='start')=>`<text x="${x}" y="${y}" font-family="${font}" font-size="${size}" text-anchor="${anchor}" fill="${fill}" letter-spacing="${spacing}">${t}</text>`
export const path=(d,c='none',s='none',w=1)=>`<path d="${d}" fill="${c}" stroke="${s}" stroke-width="${w}"/>`
export const repeat=(n,fn)=>Array.from({length:n},(_,i)=>fn(i)).join('')
export const svg=(w,h,body)=>`<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}" aria-hidden="true">${body}</svg>`
export function sign(n,c){
  if(n===0) return path('M0 3H25L40 18 25 33H14L29 18 22 11H8ZM0 14H20L24 18 9 33H0L14 18H4Z',c)
  if(n===1) return path('M1 4H24V11H8V20H12V27H8L1 34ZM14 14H20V20H14ZM24 14H30V20H24ZM16 24H32V4L39 11V31H16Z',c)
  return repeat(4,i=>group(20,19,dot(0,-15.5,3.5,c)+path('M-9 -15Q0 -7 9 -15L13 -10Q0 3 -13 -10Z',c),1,90*i))
}
export const logo=(n,c)=>svg(40,38,sign(n,c))

// A portable app represented as a set of travel documents.
export function pass(){
  const tag=(x,y,t)=>txt(x,y,t,13,ink,'Menlo-Bold',.2)
  const sheet=(color,idx,label,d)=>rect(0,0,410,296,color,15,ink,2.4)+tag(24,36,idx)+txt(68,39,label,23,ink,'HelveticaNeue-Bold',-.7)+path('M0 60H410','none',ink,2)+path(d,ink)
  const rear=group(25,123,sheet('#afa2ff','03','Permisos','M356 22h25v21h-25zm5 0v-6a7.5 7.5 0 0 1 15 0v6h-4v-6a3.5 3.5 0 1 0 -7 0v6Z'),1,-14)
  const middle=group(68,177,sheet('#e0fa68','02','Cuentas','M361 31a9 9 0 1 1 13 0q11 4 11 14h-35q0 -10 11 -14Z'),1,-6)
  const globe = `<g stroke="${ink}" stroke-width="2.4" fill="none"><circle r="63"/><ellipse rx="32" ry="63"/><path d="M0 -63V63M-63 0H63M-54 -32H54M-54 32H54"/></g>`
  const bar=repeat(48,i=>rect(23+i*3.4,245,1+(i*i%5)*.49,28,ink))
  const front=path('M15 0H395Q410 0 410 15V209A12 12 0 0 0 410 233V281Q410 296 395 296H15Q0 296 0 281V233A12 12 0 0 0 0 209V15Q0 0 15 0Z',red,ink,2.4)+tag(24,36,'01')+txt(68,39,'Datos',23,ink,'HelveticaNeue-Bold',-.7)+group(345,9,sign(0,ink),1.22)+path('M0 60H410','none',ink,2)+group(318,140,globe,1,-14)+txt(20,133,'Club de',53,ink,'HelveticaNeue-Bold',-3)+txt(20,184,'lectura',53,ink,'HelveticaNeue-Bold',-3)+`<path stroke="${ink}" stroke-width="2" stroke-dasharray="6 6" d="M12 221H398"/>`+bar+tag(247,264,'club-de-lectura/')
  const seal=dot(0,0,53,'#fffdfa')+`<circle r="48" stroke="${ink}" fill="none" stroke-width="2"/>`+repeat(32,i=>group(0,0,path('M0 -38V-44','none',ink,1.4),1,i*360/32))+path('M-25 0 -8 17 24 -17','none',ink,10)
  return rear+middle+group(117,216,front,1,7)+group(477,158,seal,1,13)
}

// A paired prompt and file shown in the same workspace.
export function pointer() {
  const shape='M0 0V60L14 47 25 71 38 65 26 41H48Z'
  return group(6,4,path(shape,'#111758')+group(-4,-5,path(shape,lime,'#101557',3)),1, -8)
}
const eye=(x,y)=>`<ellipse cx="${x}" cy="${y}" rx="3.8" ry="8.2" fill="${plum}" stroke="none"/>`
const pen=(d,w=4,fill='none')=>path(d,fill,plum,w)
const cream='#fff8e2', pink='#ffb3bb', sky='#9dbeff',gold='#ffbc34'
const smile=eye(-13,-3)+eye(12,-5)+pen('M-14 11Q1 28 16 8',3)
const star=(x,y,s,c)=>group(x,y,path('M0 -22Q3 -3 18 0Q3 3 0 22Q-3 3 -18 0Q-3 -3 0 -22Z',c),s)
const shoe=pen('M-14 -7Q-2 0 12 -9Q15 1 27 3C43 5 49 19 39 23Q12 28 -12 23Q-18 17 -14 -7Z',3.3,cream)+pen('M-14 17Q18 22 43 15M14 -1L8 5M21 2L15 9',2.4)
const glove=pen('M-7 6Q-25 1 -22 -8Q-21 -12 -10 -10C-19 -25 -8 -29 -3 -20C-4 -37 8 -35 9 -20C15 -33 25 -25 19 -13C32 -19 33 -5 19 4Q13 11 7 11Z',3.2,cream)
const legs = pen('M100 178Q99 236 52 231M148 178Q182 190 185 260',13)+group(49,232,shoe,.95,115)+group(185,260,shoe,1,-7)
const arms = pen('M66 142Q24 141 26 91M176 136Q221 155 246 111',10)+group(25,87,glove,.95,-23)+group(246,108,glove,.9,38)
function cartoon(body){return `<g stroke-linecap="round" stroke-linejoin="round">${body}</g>`}
export function football(){
  const surface=dot(0,0,82,cream)+`<circle fill="none" stroke="${plum}" stroke-width="4" r="82"/>`
    +path('M-81 -9L-66 -41L-42 -34L-47 -4L-74 7ZM-14 -80L18 -80L34 -64L8 -48L-20 -58ZM61 -53L80 -24L67 -9L49 -31ZM19 81L-19 80L-28 56L3 45L27 58ZM-71 41L-52 40L-50 64ZM71 42L49 48L52 22L79 12Z',plum)
    +pen('M-60 -34L-16 -65M15 -72L60 -39M67 -20L72 22M60 35L17 68M-7 65L-61 49M-59 46L-66 -1',2.7)+group(1,-2,smile,1.25)
  return cartoon(legs+arms+group(120,126,surface,1,-9)+star(42,19,1,pop)+star(216,55,.7,plum)+pen('M31 178L8 186M37 188L22 198M39 201L33 208',3))
}
export function book(){
  const cover=pen('M49 73L79 49H195L172 78Z',3.5,cream)+pen('M172 77L195 49V194L172 217Z',3.5,pink)+pen('M49 73H172V217H49Q37 217 37 202V88Q37 73 49 73Z',4,sky)
    +pen('M54 74V216M60 73V216M51 67L77 46H197M50 72L76 51M75 62H178',2.5)+pen('M127 60L113 72V106L124 98L137 106V73L149 60Z',3,pop)+group(111,146,smile,1.16)
    +pen('M83 187H143M94 195H133',3)
  return cartoon(group(134,294,'<g transform="scale(-1 1)">'+group(-131,-282,legs)+'</g>')+arms+group(14,-6,cover,1,7)+star(202,29,1.2,gold)+star(242,176,.65,pop)+pen('M51 47L36 24M63 41L59 19M74 36L79 22',3.5))
}
export function scribble() {
  return pen('M4 20Q128 -4 354 8T567 8Q262 3 51 24',3.5,pop).replace(plum,pop)
}
