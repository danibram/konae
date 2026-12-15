# Cuánto cuesta restaurar JavaScript por petición

El 15 de diciembre de 2026 probé en Docker sobre Linux arm64 el commit `0c32b219`. Mantendría una instancia nueva por petición y el ajuste actual de memoria. De las variantes que aceleraron la restauración, la que probé también por HTTP dio resultados opuestos según el tipo de lectura.

## Una app con ocho clientes

Con cuatro workers, Konae alcanzó el 69 % de las lecturas públicas por segundo de Next.js y el 80 % con sesión. El p95 con sesión fue menor en Konae, aunque Next.js tuvo mejor mediana en ambos casos. Con ocho workers la app ocupó casi el doble de memoria que con cuatro y perdió rendimiento con sesión.

| Motor y workers por app | Públicas/s | p95 público, ms | Con sesión/s | p95 con sesión, ms | RSS de workers, MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Konae 2 | 1.222 | 11,41 | 1.343 | 11,31 | 54,4 |
| Konae 2 con PAGEMAP_SCAN | 1.314 | 11,93 | 1.257 | 12,75 | 52,6 |
| Konae 4 | 1.680 | 8,91 | 1.790 | 8,94 | 106,3 |
| Konae 8 | 1.743 | 8,34 | 1.648 | 8,98 | 207,5 |
| Next.js 16.4.6 | 2.421 | 7,81 | 2.242 | 12,24 | Sin workers Konae |

Con dos workers, activar `pool.pagemap_scan(wasmtime::Enabled::Auto)` mejoró el caudal público un 7,5 % y redujo el de sesión un 6,4 %. Los dos p95 subieron. Las [seis tasas por caso](restauracion.tsv) varían bastante. Por ejemplo, Next.js con sesión osciló entre 1.145 y 3.260 lecturas/s. Estos cocientes describen esta máquina y esta carga. No justifican cambiar el valor por defecto para instalaciones con [varias apps activas](reparto.md).

Medí también la CPU del servidor y sus procesos hijos en Linux con `/proc/<pid>/stat`. La mediana por lectura pública fue 1,86 ms con dos workers, 2,42 ms con cuatro y 0,57 ms en Next.js. Con sesión fueron 1,85, 2,31 y 0,60 ms. El RSS suma los procesos de los workers al terminar cada sesión y puede contar páginas compartidas varias veces. Excluye el Kernel.

### Cómo se midió

- Docker con nueve CPU virtuales, red externa desactivada y HTTP local con conexiones persistentes. Konae usó ocho plazas globales y ocho admisiones por app. El Kernel y el preparador tuvieron los mismos hashes en todas las variantes. Los workers usaron el UID 10002.
- El caso `functions-reference/v1` de `a72833ed` usa Hono 4.13.13, SQLite en WAL, 12.544 filas y 48 cuentas. El cliente comprobó el 401 sin sesión y comparó las 20 filas de cada respuesta con las esperadas. Next.js se ejecutó con `next start` y Node 26.0.0. Conserva su entorno JavaScript entre peticiones. Konae crea un Store y una instancia de Wasm por petición.
- Alterné cinco configuraciones en seis rondas. Cada tanda tuvo 48 lecturas de calentamiento y 2.200 medidas por tipo de acceso. Las 132.000 lecturas medidas pasaron las comprobaciones. La tasa es la mediana de las seis tandas. Los percentiles reúnen las 13.200 latencias por celda. La prueba mide lecturas en caliente en tandas cortas. La [prueba sostenida](soak.md) usa otra carga.

## Qué se ahorra al restaurar la memoria

La sonda de Wasmtime 38.0.4 ejecutó el mismo handler Hono contra un puente Rust que devolvía 20 filas fijas. Cada invocación creó y destruyó su propio Store y verificó el cuerpo. El tiempo total excluye HTTP, IPC y SQLite. No se puede restar de la latencia HTTP para predecir el rendimiento bajo carga.

| Variante | Crear, µs | Invocar, µs | Destruir, µs | Crear y destruir, µs | Total, µs |
| --- | ---: | ---: | ---: | ---: | ---: |
| Actual, 10 MiB residentes | 125,9 | 345,0 | 52,3 | 180,0 | 528,4 |
| PAGEMAP_SCAN, 10 MiB | 122,8 | 339,6 | 47,2 | 171,1 | 510,8 |
| PAGEMAP_SCAN, 16 MiB | 122,3 | 339,1 | 46,7 | 169,9 | 508,2 |
| Unir segmentos separados hasta 512 bytes | 118,7 | 343,1 | 53,2 | 174,3 | 518,0 |
| Copia en escritura, 0 MiB | 5,7 | 676,7 | 60,9 | 67,5 | 742,3 |
| Copia en escritura, 10 MiB | 8,8 | 372,4 | 250,0 | 259,7 | 641,2 |

Medí 14 variantes en orden rotatorio durante 14 bloques de 100 invocaciones por variante, tras cinco de calentamiento por bloque. Cada columna muestra la mediana de los valores centrales superiores de cada bloque. Medí las sumas por petición antes de calcular sus medianas.

La copia en escritura redujo el tiempo de creación, pero el coste apareció al ejecutar JavaScript o al destruir la instancia. Esta prueba usó un archivo local precompilado en una sonda independiente. El worker de producción conserva sus límites y sus descriptores de solo lectura.

Agrupar segmentos de datos redujo las copias iniciales de 969 a 75 a cambio de escribir 121.309 bytes más. Comprobé que los bytes iniciales reconstruidos coincidían en este componente. En otras tres series de 14 bloques con cuatro variantes, el ciclo completo pasó de 586,9 a 555,6 µs al agrupar y a 561,4 µs con PAGEMAP_SCAN. La transformación depende de la forma de este componente y queda fuera del preparador.

## Qué comprueba el aislamiento

La [prueba de regresión](../../../kernel-rs/functions-runner-wasm/tests/worker_isolation.rs) inicia un array de 12 MiB con una marca cada 17 páginas de 4 KiB. Dos llamadas escriben en páginas dispersas. La tercera llena el array y lanza una excepción. La cuarta comprueba los extremos de cada página y las marcas originales. Todas usan actores distintos y el mismo PID. Esta prueba detecta restos de esas escrituras incluso tras el error. No cubre todas las posiciones ni fuerza intercambio a disco.
