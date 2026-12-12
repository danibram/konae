import { glyph } from './symbols.mjs'
// Draw once when building the previews. All three scenes are static in the browser.
const repeat = (n, fn) => Array.from({length:n}, (_, i) => fn(i)).join("")
const path = (d, fill) => `<path fill="${fill}" d="${d}"/>`
const dot = (x,y,r,c) => `<circle cx="${x}" cy="${y}" r="${r}" fill="${c}"/>`
const use = (id,x,y,s=1,a=0) => `<use xlink:href="#${id}" transform="translate(${x} ${y}) rotate(${a}) scale(${s})"/>`
const gradient = (id, from, to) => `<linearGradient id="${id}" x2="0" y2="1"><stop stop-color="${from}"/><stop offset="1" stop-color="${to}"/></linearGradient>`
const frame = (w,h,content) => `<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 ${w} ${h}" width="${w}" height="${h}" aria-hidden="true">${content}</svg>`

export const mark = color => frame(36,36,glyph(color))

function irati() {
  let seed = 12
  const rand = () => (seed = seed * 16807 % 2147483647) / 2147483647
  // Build an irregular conifer silhouette and reuse it across the ridgelines.
  const half = () => repeat(16,i=>{
    const x = 1.8+i*1.05, y = -92+i*5.2
    const branch = (dx,dy) => Math.round(x*dx)+' '+Math.round(y+dy)+' '
    return 'L'+branch(.45,-4)+branch(.75,-2)+branch(.72,-4)+branch(1,rand()*3)+branch(.76,0)+branch(.89,2)+branch(.39,0)
  })
  let scene = `<defs>${gradient('sky','#f8f8ee','#ffedc5')}${gradient('sun','#ffb667','#ffdda0')}${gradient('mist','#99b59b','#e2e3bf')}
    <g id="fir"><path d="M-1 0L0 -100 1 0ZM0 -100${half()}L0 -7Z"/><path transform="scale(-1 1)" d="M0 -100${half()}L0 -7Z"/></g>
    <g id="copse">${repeat(14,i=>use("fir",i*12,Math.round(rand()*9),(.34+rand()*.45).toFixed(2)))}</g>
    <path id="swift" fill="#314c3b" d="M-19 -5Q-10 -7 0 -1Q6 -8 17 -8Q7 -5 1 3L-2 2Q-8 -3 -19 -5Z"/>
  </defs>
  <rect width="1440" height="630" fill="url(#sky)"/>
  ${dot(1216,244,83,'url(#sun)')}
  <path fill="#fffdf3" opacity=".8" d="M1002 256q34 -10 57 -8q24 -24 63 -6q26 -6 65 14Zm200 19q53 -22 81 -13q17 -27 65 -14q26 -6 56 12l36 14ZM0 210q36 -7 64 -4q51 -42 105 -4q32 -1 55 10H0Z"/>
  ${use('swift',250,186,1.1,14)}${use('swift',298,149,.73,-10)}${use('swift',323,192,.51,-8)}${use('swift',1124,142,.7,9)}${use('swift',1161,123,.51,-11)}`
  const ridge = (c,ys,trees=0) => {
    let line = '', forest = ''
    const step = 1440/(ys.length-1)
    for (let x=0;x<1440;x+=8) {
      const n = Math.floor(x/step)
      const y = Math.round(ys[n]+(ys[n+1]-ys[n])*(x/step-n)+rand()*5)
      line += x+' '+y+' '
      if(trees && x%trees===0) {
        const end = Math.min(1440,x+trees)
        const k = Math.min(ys.length-2,Math.floor(end/step))
        const next = ys[k]+(ys[k+1]-ys[k])*(end/step-k)
        forest+=`<use xlink:href="#copse" transform="translate(${x} ${y+6}) skewY(${Math.round(Math.atan((next-y)/trees)*57)}) scale(${(trees/144).toFixed(2)})"/>`
      }
    }
    return `<g fill="${c}"><path d="M${line}1440 ${ys.at(-1)}V630H0Z"/>${forest}</g>`
  }
  scene += ridge('#e0deba',[251,273,243,302,325,385,421,475,489,488,453,407,409,357,329,292,319,265,233])
  scene += ridge('url(#mist)',[303,310,284,316,348,409,436,459,478,519,464,432,423,394,365,333,325,282,296])
  scene += ridge('#7da389',[315,359,375,351,403,429,472,493,524,553,513,470,462,449,417,408,367,358,308],48)
  scene += ridge('#487d68',[372,394,428,414,460,470,496,514,559,564,540,505,498,465,470,424,419,393,380],72)
  scene += ridge('#275848',[435,466,467,500,531,548,560,584,598,606,606,576,564,545,538,499,487,462,440],96)
  scene += ridge('#123f36',[508,524,553,572,595,602,610,615,620,622,615,614,607,587,562,553,524,507,494],128)
  return frame(1440,630,scene+`<g fill="#0c332c">${[[5,575,3.8],[73,592,3.1],[138,610,2.4],[170,620,2.7],[235,624,1.5],[1217,618,1.85],[1290,590,2.4],[1344,586,3.4],[1380,560,2.8],[1432,555,4.2]].map(a=>use('fir',...a)).join('')}${ridge('#0c332c',[548,604,620,623,625,625,625,622,614,593,555],96)}</g>`)
}

function herbario(){
  const ink='#203e30', orange='#ed5829'
  const blade = (name,c,d) => `<g id="${name}">${path('M0 0C-37 -29 -32 -90 2 -128C2 -97 59 -39 0 0',c)}
    ${path('M0 0C11 -53 -10 -72 2 -128C2 -97 59 -39 0 0',d)}
    <path fill="none" stroke="#fff1ba" stroke-width="1.1" d="M0 7Q5 -27 1 -52T2 -120${repeat(8,i=>`M${i<3?2:-1} ${-15-i*11}l${-17+Math.abs(i-3)*2} -19m${17-Math.abs(i-3)*2} 19l${18-Math.abs(i-3)*3} -20`)}"/></g>`
  const bud = `<g id="poppy">${repeat(5,i=>`<g transform="rotate(${i*72})">${path('M-3 5Q-50 -40 -31 -57Q-22 -71 -11 -65Q0 -79 12 -69Q49 -76 33 -34L6 3Z',i%2?'#ff8141':orange)}<path d="M0 0L-14 -47M-2 0L5 -42M0 0L19 -46" stroke="#b53a19" opacity=".6" fill="none"/></g>`)}
  ${dot(0,0,20,ink)}${repeat(15,i=>`<g transform="rotate(${24*i})">${dot(0,17,1.9,'#ffb631')}</g>`)}${dot(0,0,9,'#fcad33')}</g>`
  const butterfly = `<g id="fly" fill="${ink}">${[-1,1].map(s=>`<g transform="scale(${s} 1)"><path d="M0 0Q35 -62 49 -46Q53 -7 27 1C53 14 29 44 14 32Q6 26 0 0"/>${path('M4 0Q34 -42 40 -40Q41 -3 4 0M5 5Q34 -1 32 17Q21 39 5 5','#ffae20')}<path fill="none" stroke="${ink}" stroke-width="2" d="M0 0L34 -19M1 0L22 18M0 0Q-1 -24 11 -28"/></g>`).join('')}<ellipse rx="3.5" ry="16"/></g>`
  return frame(600,600,`<defs>${blade('sage','#80a572','#a8be76')}${blade('bay','#254b3b','#406d52')}${bud}${butterfly}</defs>
  ${dot(309,313,240,'#f1e9ce')}
  <g transform="rotate(-8 300 350)">
  <path fill="#e1a237" stroke="${ink}" stroke-width="3" d="M109 493V251Q109 241 119 241H225L253 273H476V493Z"/>
  <g fill="none" stroke="${ink}" stroke-width="4" stroke-linecap="round">
    <path d="M226 385Q224 237 86 165M242 334Q235 172 344 56M310 377Q384 205 509 193M323 358Q436 337 535 284M287 369Q348 174 243 116"/>
  </g>
  ${[['bay',168,232,.98,-42],['sage',206,290,1.03,-73],['sage',186,253,.78,7],['bay',246,250,.89,-12],['sage',274,170,1.07,42],['bay',311,258,1.2,38],['sage',399,253,.99,69],['bay',453,213,.83,33],['bay',445,324,1.14,64],['sage',367,326,.78,20],['poppy',241,105,.83,21],['poppy',493,190,.65,-20],['poppy',76,161,.42,22],['fly',430,81,.73,31]].map(a=>use(...a)).join('')}
  <g transform="rotate(14 305 360)">
    <rect x="181" y="221" width="270" height="234" rx="13" fill="#fffef5" stroke="${ink}" stroke-width="3"/>
    <path d="M181 255H451" stroke="${ink}" stroke-width="2.5"/>${[202,217,232].map(x=>dot(x,238,4,ink)).join('')}
    <rect x="200" y="276" width="78" height="68" rx="5" fill="#aac8a4"/>
    ${path('M202 342L231 302L248 326L259 310L277 342Z',ink)}${dot(259,291,8,'#fffada')}
    <path stroke="${ink}" stroke-width="8" stroke-linecap="round" d="M300 286H403M300 304H362M300 322H388"/>
  </g>
  <path fill="#ffc650" stroke="${ink}" stroke-width="3" d="M108 491L135 325Q137 312 153 312H265L288 337H501Q513 337 510 350L485 505Q483 517 471 517H122Q104 517 108 491Z"/>
  <path d="M139 326H260L282 350H504" stroke="#fff2bb" stroke-width="4" fill="none"/>
  <g transform="translate(307 425) rotate(6)">${dot(0,0,49,'#fff9e6')}<g transform="translate(-28 -27) scale(1.55)">${glyph(ink)}</g></g>
  </g>
  <path stroke="${ink}" stroke-width="2" fill="none" stroke-dasharray="4 7" d="M389 71C547 -36 573 125 518 95C477 74 549 32 592 75M6 331Q27 358 61 345T59 317Q19 345 112 375"/>
  ${use('fly',71,466,.53,-39)}
  ${[[107,77],[563,347],[485,512],[176,561]].map(([x,y])=>`<path fill="${orange}" transform="translate(${x} ${y})" d="M0 -16Q1 -1 13 0Q1 2 0 16Q-2 2 -13 0Q-2 -2 0 -16Z"/>`).join('')}
  `)
}

function marea(){
  const stripes = (id,d,c,count,dy) => `<g stroke="${c}" stroke-width="1.2" fill="none"><path id="${id}" d="${d}"/>${repeat(count,i=>use(id,0,dy*(i+1)))}</g>`
  return frame(1440,660,`<defs>${gradient('moon','#ffcf98','#f58c74')}${gradient('tide','#0a212c','#114655')}<linearGradient id="depth" x2="0" y2="1"><stop stop-color="#0a212c" stop-opacity="0"/><stop offset="1" stop-color="#0a212c"/></linearGradient></defs>
    <rect width="1440" height="660" fill="url(#tide)"/>
    ${repeat(76,i=>dot((i*643)%1440,18+(i*i*47)%350,i%5===0?1.5:.8,(i*643)%1440<773?'#37616a':'#88bdbe'))}
    ${dot(1200,211,144,'url(#moon)')}
    <g stroke="#ffdaa3" fill="none" opacity=".42"><circle cx="1200" cy="211" r="155"/><circle cx="1200" cy="211" r="174"/></g>
    ${path('M0 480 Q490 635 786 402T1440 240V660H0Z','#123945')}
    ${stripes('swell','M0 480 Q490 635 786 402T1440 240','#2b6874',42,8)}
    ${path('M0 454C420 682 890 415 1061 434S1284 482 1440 317V660H0Z','#0a2b36')}
    ${stripes('ripple','M0 454C420 682 890 415 1061 434S1284 482 1440 317','#3f978e',32,8)}
    ${path('M0 588 C488 482 622 693 1015 510 Q1210 416 1440 506 V660H0Z','#0a212c')}
    ${stripes('crest','M0 588 C488 482 622 693 1015 510 Q1210 416 1440 506','#78dac3',18,10)}<rect y="550" width="1440" height="110" fill="url(#depth)"/>`)
}

export const scenes = {irati:irati(),herbario:herbario(),marea:marea()}
