// One path per symbol, shared by the navigation, footer, folder and tab icon.
export const symbols = {
  'Vértice 01': 'M2 8.5 22 1 34 7 14 14.5ZM2 12.25 12.5 17.5V35L2 29.75ZM15.5 17.5 34 10.56 23.75 23.16 34 28.06 15.5 35ZM34 15.3V23.32L29.3 21.07Z',
  'Vértice 02': 'M2 7 26 1 34 5.5 10 11.5ZM2 10.5 8.5 14.16V35L2 31.34ZM11.5 14.16 34 8.54 21.5 22.08 34 29.38 11.5 35ZM34 13.45V24.47L27.4 20.6Z',
  'Vértice 03': 'M2 4.4 29 1 34 4.3 7 7.7ZM2 7.9 5.5 10.21V35L2 32.69ZM8.5 10.21 34 7 20 21.16 34 31.79 8.5 35ZM34 12.4V26.39L26.1 20.4Z',
  Canto: 'M2 9 18 1 34 9 18 17ZM2 12.5 16.5 19.75V34.75L2 27.5ZM19.5 19.75 24 17.5V23L28.5 15.25 34 12.5 28 22.75 34 27.5 28.5 30.25 24 26.75V32.5L19.5 34.75Z',
  Portal:'M16 1.8Q18 .8 20 1.8L32 8Q34 9 34 11V25Q34 27 32 28L20 34.2Q18 35.2 16 34.2L4 28Q2 27 2 25V11Q2 9 4 8ZM12 10V26L17 29V21L25 25 30 22.5 21 18 30 13.5 25 11 17 15V7Z',
  Vértice:'M2 9 18 1 34 9 18 17ZM2 12.5 16.5 20V35L2 27.5ZM19.5 20 34 12.5 26 24 34 27.5 19.5 35Z M34 17V24L30 22Z',
  Cauce: 'M3 3H11V15C17 15 18 11 22 11H32C30 15 26 18 22 19C29 21 32 26 34 33H24C22 26 18 23 11 23V33H3ZM18.5 4.5a4 4 0 1 0 8 0a4 4 0 1 0 -8 0Z',
  Cumbre: 'M2 25V17A16 16 0 0 1 34 17V21L25 12L17 20L12 15ZM7.8 10.6a3.2 3.2 0 1 0 6.4 0a3.2 3.2 0 1 0 -6.4 0ZM2 30L12 20L15 23L5 33H2ZM10 33L25 18L34 27V33Z',
  Pliegue: 'M2 9L18 1L34 9L18 17ZM2 12.5L16.5 20V35L2 27.5ZM19.5 20L34 12.5V20L26 24L34 27.5L19.5 35Z'
}
export const first = 'Vértice 02'
export const glyph = (color, name = first) => `<path data-symbol="" fill="${color}" fill-rule="evenodd" d="${symbols[name]}"/>`
export const favicon = (name = first) => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 36 36"><rect width="36" height="36" rx="8" fill="#123c32"/><g transform="translate(4 4) scale(.778)">${glyph('#fffef3',name)}</g></svg>`
