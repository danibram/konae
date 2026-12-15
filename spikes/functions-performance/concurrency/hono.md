# Preparar las rutas de Hono al cargar una Function

La [guía de Functions](../../../docs/functions.md#with-hono) conserva TrieRouter como primer ejemplo. Para las apps que usan el router predeterminado de Hono, propone llamar a `app.router.match("GET", "/")` después de registrar todas las rutas y el middleware. El agente ofrece la misma opción. Las apps existentes conservan su código.

El [router predeterminado de Hono](https://hono.dev/docs/concepts/routers#smartrouter) selecciona una implementación durante la primera búsqueda. En Hono 4.13.19, [SmartRouter](https://github.com/honojs/hono/blob/v4.13.19/src/router/smart-router/router.ts) intenta usar RegExpRouter y puede recurrir a TrieRouter. Para rutas fijas, [RegExpRouter](https://github.com/honojs/hono/blob/v4.13.19/src/router/reg-exp-router/matcher.ts) consulta una tabla. La primera búsqueda cierra el registro de rutas. No ejecuta el handler ni necesita una petición de prueba.

StarlingMonkey guarda el resultado de esa búsqueda en el estado inicial de la app. Cada petición sigue recibiendo un Store y una instancia nuevos. El Kernel y los adaptadores desconocen qué router usa la app.

## Cuánto cuesta el enrutamiento

Comparé distintas ramas de una sola Function con el mismo estado inicial en Docker Linux arm64. La sonda usa Hono 4.13.13, como la [medición anterior del puente](ipc.md). Una acción devuelve 20 filas fijas desde Rust, sin tuberías, SQLite ni HTTP. Comprobé el estado 200 y los 2.841 bytes del cuerpo en cada invocación.

Medí 32 bloques por rama. Cada bloque descarta cinco calentamientos y mide 100 invocaciones. Alterné y roté el orden. Para cada columna tomé la mediana de los valores centrales superiores de cada bloque. La ejecución incluye el adaptador y el handler. El ciclo incluye también crear y destruir la instancia.

| Rama | Ejecución, µs | Ciclo, µs |
| --- | ---: | ---: |
| Acción directa y `new Response` con JSON | 238,7 | 404,7 |
| Igual, creando otra Request con URL y cabeceras | 260,9 | 429,2 |
| Acción directa y `Response.json` | 241,4 | 407,0 |
| Extraer `pathname` con URL y buscar en un Map antes de la acción | 234,2 | 399,6 |
| Extraer la ruta con `getPath` de Hono antes de la acción | 253,4 | 418,2 |
| Extraer la ruta y buscarla en TrieRouter antes de la acción | 291,8 | 462,2 |
| Pasar por Hono con TrieRouter | 328,3 | 495,1 |
| Buscar en el Map y pasar por Hono con TrieRouter | 329,4 | 499,0 |

La búsqueda en el Map y el análisis de la URL externa apenas movieron la mediana. Con el mismo estado inicial, la ruta completa tardó 90,7 µs más en ejecutarse que la acción directa. La diferencia incluye el contexto de Hono y su forma de construir la respuesta.

## Qué alternativas probé

Exporté la misma app con seis configuraciones. Cada una tiene su propio componente. Usé 24 bloques de 100 invocaciones por configuración, con los mismos calentamientos y controles. La columna de ciclo permite comparar estas seis opciones entre sí.

| Configuración de Hono 4.13.13 | Ciclo, µs |
| --- | ---: |
| `trie`, TrieRouter explícito | 505,2 |
| `lazy`, router predeterminado sin preparar | 1.124,8 |
| `ready`, router predeterminado con búsqueda al cargar | 472,7 |
| `native`, TrieRouter y extracción de ruta con URL | 478,6 |
| `fast`, búsqueda al cargar y extracción de ruta con URL | 458,2 |
| `linear`, LinearRouter | 481,0 |

Las variantes que usan URL delegan en el `getPath` de Hono si el camino contiene un signo de porcentaje. La guía mantiene el procesamiento de URL de Hono.

## Compatibilidad con la guía

Con Hono 4.13.19, ejecuté 224 peticiones entre StarlingMonkey y deno_core en Docker. Probé el ejemplo de la guía y una app con middleware, GET, POST, parámetros, consultas, comodines, porcentajes, Unicode, una ruta ausente y una excepción. Alterné dos actores y comprobé que el contador del middleware empieza de nuevo en el mismo proceso. El router preparado devolvió los mismos estados y cuerpos que TrieRouter en esos casos. LinearRouter aceptó `/api/hello/` con 200 donde TrieRouter respondió 404. Conviene verificar las rutas de cada app antes de cambiar su router.

## Lecturas HTTP con ocho clientes

Usé el Kernel de la PR, cuatro workers con UID 10002 por servidor, el mismo preparador y runner de StarlingMonkey y una app por servidor. Next.js 16.4.6 se ejecutó en producción con Node 26.0.0. Ambos usaron Hono 4.13.19 y copias de las mismas bases SQLite en WAL con 12.544 filas. El cliente alternó 48 cuentas sintéticas, verificó la denegación sin sesión y comprobó las 20 filas de cada respuesta.

Roté el orden de los servidores y alterné el primer tipo de acceso. Solo un servidor recibió carga a la vez. Tras 48 calentamientos por caso medí 1.800 lecturas por acceso y ronda en la primera serie, 2.200 en la segunda y 1.500 en la tercera. El [TSV](hono.tsv) incluye el caudal de cada ronda. La tabla muestra medianas de caudal y el p95 de todas las peticiones de cada caso.

| Serie | Servidor | Públicas/s | p95, ms | Con sesión/s | p95, ms |
| --- | --- | ---: | ---: | ---: | ---: |
| 16 rondas | Konae trie | 2.693 | 5,16 | 2.611 | 5,14 |
| 16 rondas | Konae ready | 2.963 | 4,30 | 2.833 | 4,71 |
| 16 rondas | Konae fast | 2.898 | 4,28 | 2.908 | 4,35 |
| 16 rondas | Next.js trie | 4.331 | 4,30 | 3.647 | 4,74 |
| 18 rondas | Konae trie | 3.503 | 3,70 | 3.325 | 4,34 |
| 18 rondas | Konae ready | 3.359 | 3,85 | 3.291 | 4,33 |
| 18 rondas | Next.js ready | 6.167 | 3,08 | 5.241 | 3,13 |
| 16 rondas con lazy | Konae trie | 2.859 | 4,53 | 2.843 | 4,84 |
| 16 rondas con lazy | Konae lazy | 1.981 | 6,77 | 1.936 | 6,04 |
| 16 rondas con lazy | Konae ready | 3.026 | 4,01 | 2.918 | 4,09 |
| 16 rondas con lazy | Next.js ready | 4.128 | 4,44 | 3.765 | 4,61 |

Las 660.000 lecturas medidas pasaron las comprobaciones. En la segunda y la tercera serie, Next.js y Konae ready usaron el mismo archivo de rutas, verificado por SHA-256. El caudal de Next.js cambió entre series. Konae ready alcanzó el 54,5 % y el 73,3 % de sus lecturas públicas y el 62,8 % y el 77,5 % con sesión. La comparación incluye el coste de aislamiento y las llamadas a acciones de Konae. Next.js accedió a SQLite dentro del proceso.

En la tercera serie, preparar el router predeterminado ganó las 16 rondas públicas y las 16 con sesión frente a dejar la primera búsqueda para cada petición. El cociente de las medianas de caudal mejoró un 52,8 % en público y un 50,7 % con sesión. Al calcular primero el cambio en cada pareja de rondas, las medianas fueron +49,6 % y +44,8 %. La CPU de los workers por lectura pasó de 1.653 a 963 µs en público y de 1.697 a 983 µs con sesión.

Frente a TrieRouter, el cambio de caudal público de ready fue +10,0 %, −4,1 % y +5,9 % en las tres series. Con sesión fue +8,5 %, −1,0 % y +2,6 %. La ventaja cambió de signo. La extracción personalizada de la ruta tampoco mejoró ambos accesos frente a ready. Conservé TrieRouter en la referencia y el procesamiento de URL de Hono en los ejemplos.

## Cómo repetir la comparación en el banco de concurrencia

[run.py](run.py) acepta `--hono-router trie`, `--hono-router lazy` y `--hono-router ready`. Solo modifica la copia temporal de la app de referencia. El banco original fija Hono 4.13.13. Para verificar la selección en 4.13.19 usé el mismo fixture de la prueba HTTP con esa dependencia actualizada. Las tres opciones produjeron los mismos hashes de los bundles que la prueba HTTP. El banco de concurrencia mide Konae con varios límites de workers. Las tablas de este informe usan el cliente de ocho conexiones y Next.js descritos arriba.
