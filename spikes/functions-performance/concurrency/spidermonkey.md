# Cuánto ocupa SpiderMonkey antes de la primera petición

El 15 de diciembre de 2026 probé en Docker sobre Linux arm64 si reducir el heap del motor también reduce el coste de restaurar una Function. Usé el mismo export de Hono que en la [medición de los adaptadores](estado-inicial.md).

La variante candidata limita la zona de objetos nuevos de SpiderMonkey, llamada *nursery*, a entre 64 y 128 KiB mientras se inicializan los módulos. Antes de la última recolección completa restablece los límites predeterminados. Cada petición sigue recibiendo su propia instancia y su propio Store.

## Qué medí dentro del motor

Partí de [ComponentizeJS 0.21.0](https://github.com/bytecodealliance/ComponentizeJS/tree/5be3a668d3c0612adf93592cbc8b91d4a6190c9d) con [StarlingMonkey 0.3.0](https://github.com/bytecodealliance/StarlingMonkey/blob/9dda8ba7fcda2e17c6795d402f0478cf4c1f7f37/runtime/engine.cpp) y la biblioteca de SpiderMonkey de Firefox 147.0.4 fijada por ese proyecto. El motor pide una recolección completa de tipo normal antes de guardar el estado.

Consulté [los contadores del recolector](https://github.com/bytecodealliance/firefox/blob/FIREFOX_147_0_4_RELEASE_STARLING/js/public/GCAPI.h) en cuatro puntos. La columna GC mide los bytes que registra `JSGC_BYTES` al terminar la recolección. La columna nursery mide su capacidad actual. Ninguna columna representa la memoria total del proceso. La copia inicial suma el tamaño de los segmentos de datos activos del módulo Wasm.

| Variante de diagnóstico | GC, bytes | Nursery, KiB | Copia inicial, bytes | Ciclo, µs |
| --- | ---: | ---: | ---: | ---: |
| Control instrumentado | 679.936 | 512 | 3.971.168 | 485,6 |
| Nursery limitada | 667.648 | 256 | 3.945.071 | 484,0 |
| Recolección con compactación | 630.784 | 256 | 3.995.309 | 488,1 |
| Dos compactaciones | 630.784 | 256 | 3.994.563 | 492,4 |
| Compilación diferida | 679.936 | 512 | 3.940.149 | 530,6 |
| Compilación diferida y compactación | 626.688 | 256 | 3.968.121 | 533,9 |
| Nursery limitada y compactación | 630.784 | 256 | 3.968.755 | 490,0 |
| Nursery desactivada al crear el contexto | 679.936 | 512 | 3.957.052 | 481,7 |
| Desactivar al crear el contexto y compactar | 630.784 | 256 | 3.981.234 | 493,3 |

La menor cifra de GC coincidió con el ciclo más lento. La compilación diferida trasladó trabajo al handler, que pasó de 320,2 a 367,5 µs con compactación. La compactación sola redujo la cifra de GC en 49.152 bytes pero añadió 24.141 bytes a la imagen que Wasmtime copia en cada petición. La opción de desactivar la nursery solo duró parte de la inicialización, como muestran los [contadores por fase](engine/heap.tsv).

La sonda usó un puente Rust con 20 filas fijas y verificó cada cuerpo. El tiempo incluye crear la instancia, ejecutar JavaScript y destruir la instancia. Excluye compilación del componente, HTTP, IPC, SQLite y autenticación. Alterné las variantes durante 14 bloques de 100 invocaciones tras cinco calentamientos por bloque. Para cada métrica tomé la mediana de los valores centrales superiores de los bloques.

## Control sin instrumentación

La recompilación produjo un binario distinto del que distribuye ComponentizeJS. También cambió la ubicación de las instrucciones que Konae usa para invocar al recolector cada 32 operaciones de streaming. Los [parches del experimento](engine/README.md) añaden una función explícita en C++ y retiran su exportación al preparar el componente. Las dos recompilaciones usan esa función. Solo la candidata cambia los límites de la nursery. El preparador de producción mantiene el motor fijado por su hash original.

| Motor sin sondas internas | Hono, bytes | Function mínima, bytes | Crear y destruir, µs | Ciclo, µs |
| --- | ---: | ---: | ---: | ---: |
| Publicado, con los adaptadores de la PR | 3.970.164 | 3.790.582 | 166,6 | 499,6 |
| Recompilado con los límites de origen | 3.967.071 | 3.787.971 | 169,4 | 501,6 |
| Recompilado con nursery limitada | 3.943.221 | 3.789.246 | 167,5 | 497,9 |

Las columnas de tiempo corresponden a Hono. Repetí la sonda tres veces, con 42 bloques por variante en total. Frente al control recompilado, la candidata ahorró 23.850 bytes por petición de Hono, un 0,60 %. En la Function mínima que devuelve OK añadió 1.275 bytes. Los tres motores reservaron el mismo mínimo de 145 páginas Wasm de 64 KiB.

## Lecturas HTTP con ocho clientes

Arranqué tres Kernels con cuatro workers por app, ocho plazas globales y ocho admisiones. Cada Kernel usó la misma versión del ejecutable del worker y su propia caché. Next.js 16.4.6 se ejecutó con Node 26.0.0 y `next start`. Next.js mantuvo su entorno JavaScript entre peticiones. El contenedor disponía de nueve CPU virtuales, HTTP local con conexiones persistentes y sin red exterior.

La aplicación usa Hono 4.13.13, SQLite en WAL, 12.544 filas y 48 cuentas sintéticas. Alterné el orden de los cuatro servidores y el tipo de lectura durante 16 rondas con los procesos en caliente. Cada tanda tuvo 48 lecturas de calentamiento y 1.800 medidas por tipo de acceso. El cliente verificó el 401 sin sesión y las 20 filas de cada respuesta. Las tasas son medianas de las tandas. Los p95 agrupan las latencias de cada caso.

| Motor | Públicas/s | p95 público, ms | Con sesión/s | p95 con sesión, ms | RSS workers, MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Publicado con los adaptadores de la PR | 2.364 | 6,58 | 2.585 | 5,94 | 102,6 |
| Recompilado con los límites de origen | 2.453 | 6,14 | 2.551 | 5,93 | 101,9 |
| Recompilado con nursery limitada | 2.636 | 5,42 | 2.465 | 5,24 | 101,9 |
| Next.js | 4.986 | 4,19 | 4.462 | 4,48 | Sin workers Konae |

Las 230.400 lecturas medidas pasaron las comprobaciones. La variante candidata alcanzó el 52,9 % de la tasa de Next.js en lecturas públicas y el 55,2 % con sesión. Frente al control recompilado, la diferencia entre las medianas fue de +7,5 % y −3,4 %. Al comparar cada tanda con su pareja de la misma ronda, las medianas de los cambios fueron +5,9 % y −3,1 %. La candidata ganó 11 de 16 rondas públicas y 8 de 16 con sesión.

El [TSV de resultados](engine/http.tsv) incluye las tasas de cada ronda. `space` identifica el motor publicado, `stock` el control recompilado y `compact` la variante con nursery limitada. La tasa pública del control recompilado osciló entre 1.033 y 2.966 lecturas/s. La variación entre rondas es mayor que la diferencia entre motores.

El RSS suma los procesos de los cuatro workers, puede contar páginas compartidas varias veces y excluye el Kernel. La CPU de servidor por lectura sí incluye el Kernel y sus workers. El control recompilado consumió 1,83 ms en públicas y 1,81 ms con sesión. La candidata consumió 1,74 y 1,80 ms. Next.js consumió 0,28 y 0,29 ms. El coste de crear y destruir la instancia solo explica una parte de esa diferencia. La sonda aislada y HTTP miden cargas distintas.

## Aislamiento y decisión

Comparé las interfaces WIT de los tres componentes de Hono con `wasm-tools component wit`. Fueron idénticas. La operación interna del recolector no quedó expuesta a la app. Pasaron cinco pruebas unitarias del preparador y 15 pruebas seleccionadas del worker con el motor candidato. Incluyen el cambio de actor tras llenar un array de 12 MiB y lanzar una excepción, la renovación de reloj y entropía, los límites de memoria y una lectura de 100 MB por fragmentos.

Mantendría el motor publicado. La variante reduce la copia inicial para Hono, pero en la Function mínima la aumenta. Las lecturas con sesión perdieron caudal y el RSS no bajó respecto al control recompilado. Los parches quedan en el directorio de experimentos. Ningún ajuste de esta prueba cambia el comportamiento de las apps instaladas.
