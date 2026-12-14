export const motifs = {
  Flower: ["huerto jardin plantas planta garden flowers flor flores plant plants", "..rr...rr.. .ryyr.ryyr. .ryyyryyyr. ..ryyyyyrr. ...ryyyrr.. .gg.rrr.gg. ..gg.g.gg.. ...ggggg... ...rrrrr... ...cwwwc... ....ccc...."],
  Radio: ["radio podcast fm podcasts", "........c.. ......cc... ....cc..... ..cc....... .ccccccccc. ryyyyyyyyyr rycccywwwyr rycwcyccyyr rycccywwyyr rrrrrrrrrrr .cc.....cc."],
  Book: ["libro libros book books biblioteca library club lectura notas notes note diario journal blog docs", ".cccc...... cwwwwccccc. cwbybwcccwc cwbybwcbwwc cwwwwwcbbwc cwbbwwcwwwc cwwwwwcbbwc cccccwcwwwc bbbbbcccccc .....bbbbb."],
  Summit: ["rutas ruta hiking monte viajes viaje travel map mapa rutas mountains montana trail trip trips", ".......yy.. ...b..yyyy. ..bwb..yy.. .bwwwb..b.. bbwbwbbbbb. .bbbbbbwwbb bbbbbbbbwbb .ggbggebggg ggggggggggg ggeeggeegge"],
  Music: ["audio musica music sonoro sound canciones albums songs playlist", "....cccccc. ....cbbbbc. ....cccccc. ....c....c. ....c....c. ....c....c. ..rrc..rrc. .ryyc.ryyc. .rrrc.rrrc. ..cc...cc.."],
  Coffee: ["cafe coffee cafeteria recetas cocina restaurant food menu kitchen tea te", "...e.e..... ..e...e.... ...e.e..... .cccccccc.. cwwwwwwwwcc crrrrrrrcrc cryyrrrrccc .crrrrrc... ..ccccc.... bbbbbbbbbbb .ccccccccc."],
  Cabin: ["casa hogar home house refugio alojamiento alquiler reservas booking bookings", ".....r..cc. ....ryr.cc. ...ryyyrcc. ..ryyyyyr.. .ryyyyyyyr. rrrryyyrrrr .wccwwcccw. .wbbwwcycw. .wwwwwcycw. .wwwwwcycw. .ccccccccc."],
  Cat: ["gato cat gatos mascota pets animals animales", ".cc.....cc. .crc...crc. .cryyyyyrc. .cyyyyyyyc. cyyyyyyyyyc cyccyyyccyc cyccwwwccyc crwwrwrwwrc .cwwcccwwc. ..ccccccc.."],
  Game: ["juego game games arcade juegos gaming", ".....cc.... ....c...... .....c..... .ccccccccc. cbbbbbbbbbc cbbcbbbbrbc cbcccbbgbbc cbbcbbbbbbc cbbcccccbbc cbc.....cbc cc.......cc"],
  Camera: ["foto fotos photo photos imagen images camara camera gallery galeria cine film", "....ccc.... ...cwwcc... .ccccccccc. cbbbyyybbbc cccycccyccc cccycwbyccc cccybbbyccc ccccyyycccc ccccccccccc .ccccccccc."],
  Coin: ["dinero presupuesto budget gastos finanzas costes ventas wallet finance money expenses bills pagos", "...ccccc... ..cyyyyyc.. .cywwyrryc. cywyyyyyryc cyyyrrryryc cyyyryryryc cyyyrrryryc cyryyyyryyc .cyrrrryyc. ..cyyyyyc.. ...ccccc..."],
  List: ["tareas agenda lista task tasks todo checklist pendientes list planning planner calendario citas turnos", "...ccccc... .cccyyyccc. .cwcccccwc. .cwwwwwwwc. .cwgwbbbwc. .cwwwwwwwc. .cwgwbbbwc. .cwwwwwwwc. .cwrwbbbwc. .cwwwwwwwc. .ccccccccc."],
} as const;

export type Motif = keyof typeof motifs;
export const motifNames = Object.keys(motifs) as Motif[];
export const colors: Record<string, string> = { r: "#ed6037", y: "#ffbe47", c: "#40354a", g: "#43b787", b: "#79aff6", w: "#fff5d8", e: "#82768f" };

export function suggestedMotif(title: string): Motif {
  const name = title.toLowerCase().normalize("NFD").replace(/[\u0300-\u036f]/g, "");
  const words = new Set(name.split(/[^\p{L}\p{N}]+/u));
  const match = motifNames.find((key) => motifs[key][0].split(" ").some((word) => words.has(word)));
  const seed = Array.from(name).reduce((hash, char) => (Math.imul(hash, 31) + char.codePointAt(0)!) >>> 0, 0);
  return match ?? motifNames[seed % motifNames.length];
}

type IconStore = Pick<Storage, "getItem" | "setItem" | "removeItem">;

export function preference(store: IconStore, id: string): Motif | undefined {
  const saved = store.getItem("project-icon:" + id);
  return motifNames.find((name) => name === saved);
}

export function saveMotif(store: IconStore, id: string, motif?: Motif) {
  const key = "project-icon:" + id;
  try {
    if (motif) store.setItem(key, motif);
    else store.removeItem(key);
    return preference(store, id) === motif;
  } catch { return false; }
}
