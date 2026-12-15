# Tamaño del estado inicial de StarlingMonkey

En Linux arm64 medí los dos adaptadores internos de Konae antes y después de pasar `--minify-whitespace` a esbuild. Su JavaScript pasó de 125.131 a 100.288 bytes. La opción afecta a los dos módulos internos. El preparador conserva el código de la app, los nombres de las funciones y las comprobaciones de inicialización. Las líneas y columnas de los dos módulos internos cambian en las trazas.

El cambio modifica la huella del preparador. Cada instalación necesita volver a preparar las entradas afectadas la primera vez que las utilice. Las pruebas de lectura excluyen esa preparación. El worker conserva el mismo ejecutable y crea un Store y una instancia nuevos en cada petición.

## Cuántos bytes copia Wasmtime

Los segmentos de datos activos indican qué bytes escribe Wasmtime en la memoria lineal al crear una instancia. Incluyen ceros de relleno. Conté los bytes de los segmentos, el tamaño del archivo nativo en disco y el RSS de los procesos por separado.

| Código preparado | Bytes antes | Bytes después | Segmentos antes | Segmentos después |
| --- | ---: | ---: | ---: | ---: |
| Function que responde OK | 3.837.482 | 3.790.582 | 944 | 938 |
| Hono de la [sonda anterior](restauracion.md) | 4.061.799 | 4.028.922 | 969 | 888 |
| Hono del export HTTP | 4.004.316 | 3.970.164 | 1.045 | 1.000 |

La sonda anterior usa un bundle Hono de 47.521 bytes. El export de la prueba HTTP usa uno de 19.352 bytes. El segundo ahorró 34.152 bytes por petición, un 0,85 %. El número de páginas de 4 KiB que contienen algún byte distinto de cero bajó de 1.067 a 1.055. La memoria lineal mínima se mantuvo en 145 páginas Wasm de 64 KiB. El archivo nativo en la caché HTTP pasó de 29.486.624 a 29.451.800 bytes. Las dos variantes usaron cachés independientes.

Este comando de Linux inspecciona dos componentes portátiles con el preparador de la PR.

```sh
cargo run --release --locked --manifest-path kernel-rs/functions-prepare/Cargo.toml \
  --example snapshot-size -- /ruta/antes.wasm /ruta/despues.wasm
```

La herramienta lista cada sección de datos de los módulos del componente. Cuenta las escrituras activas y sus bytes distintos de cero. Excluye los segmentos pasivos y no ejecuta el componente.

## Restauración aislada

La sonda creó una instancia nueva por petición y usó el mismo handler del export con una respuesta fija de 20 filas en el puente Rust. Verificó cada cuerpo. Estos tiempos excluyen HTTP, IPC, SQLite, autenticación y compilación.

| Tiempo mediano, µs | Antes | Después |
| --- | ---: | ---: |
| Crear Store e instancia | 120,9 | 117,4 |
| Ejecutar el handler | 330,6 | 328,4 |
| Destruir la instancia y su Store | 49,4 | 49,1 |
| Crear y destruir | 171,3 | 167,6 |
| Ciclo completo | 501,6 | 496,0 |

En tres series alterné 14 bloques de 100 invocaciones por variante. Cada bloque descartó cinco calentamientos previos. Tomé el valor central superior de cada bloque y después la mediana de los 42 bloques. Las columnas de sumas se calcularon sobre cada petición. La restauración ahorró 3,7 µs y el ciclo completo 5,6 µs. La diferencia de ciclo fue de 4,9, 5,0 y 10,0 µs en las tres series.

## Variantes que descarté

- Los streams nativos de StarlingMonkey redujeron los datos de la sonda Hono a 3.783.984 bytes. La lectura por streaming de `/body?mode=stream` falló en el contrato compartido. En la versión fijada, `ReadableStream.from`, `ReadableStream.prototype.values` y `ReadableStream.prototype[Symbol.asyncIterator]` devuelven `undefined` al consultarlos. El adaptador conserva `web-streams-polyfill`.
- Comprimir también la sintaxis dejó 4.025.694 bytes. Ahorró 3.228 bytes más que quitar espacios y tardó más en la primera serie de la sonda.
- Al comprimir identificadores con `--keep-names`, el código añadido tras el empaquetado perdió la referencia a `restrictAbortSignalTimeout`. La preparación rechazó ambos ejemplos antes de atender una petición.

## Lecturas HTTP en Docker

Usé el Kernel y el runner de `be0cedc6` con los preparadores de ese commit y de `38cccc32`. Verifiqué los hashes de los ejecutables. Next.js 16.4.6 se ejecutó con Node 26.0.0 y `next start`. Next.js conserva su entorno JavaScript entre peticiones.

Los tres servidores usaron Hono 4.13.13, SQLite en WAL, 12.544 filas y 48 cuentas sintéticas del caso `functions-reference/v1`. Ocho clientes realizaron lecturas de 20 filas con conexiones persistentes por HTTP local. Docker disponía de nueve CPU virtuales y la red externa estaba desactivada. El cliente verificó el 401 sin sesión y el contenido de cada respuesta. Las tasas son medianas de las tandas. Para los percentiles reuní todas las latencias de cada caso.

### Ocho rondas con reinicio entre tandas

En cada ronda alterné cinco configuraciones. Hice 48 lecturas de calentamiento y 3.000 medidas por tipo de acceso. Las 240.000 lecturas medidas completaron la validación.

| Configuración | Públicas/s | p95 público, ms | Con sesión/s | p95 con sesión, ms |
| --- | ---: | ---: | ---: | ---: |
| Antes, 2 workers | 1.879 | 6,49 | 1.877 | 7,80 |
| Después, 2 workers | 1.873 | 6,68 | 1.909 | 6,94 |
| Antes, 4 workers | 2.607 | 6,30 | 2.472 | 6,77 |
| Después, 4 workers | 2.460 | 5,74 | 2.446 | 5,19 |
| Next.js | 3.758 | 4,62 | 3.775 | 4,47 |

Con cuatro workers, el cociente de las medianas da un 5,6 % menos de lecturas públicas por segundo. Al comparar cada ronda con su pareja, la mediana de los cambios fue del −0,35 %. Las lecturas con sesión pasaron de −1,05 % a +10,26 % según el cálculo. La variación entre tandas motivó una segunda serie.

### Dieciocho rondas con los procesos en caliente

Arranqué dos Kernels con copias de los mismos datos, cuatro workers cada uno y cachés independientes. Mantuve también Next.js en ejecución. En cada ronda recibió carga un servidor a la vez. Roté el orden y alterné el primer tipo de lectura. El cliente midió 1.800 lecturas por tipo tras 48 de calentamiento. Las 194.400 lecturas medidas pasaron las comprobaciones.

| Configuración | Públicas/s | p95 público, ms | Con sesión/s | p95 con sesión, ms |
| --- | ---: | ---: | ---: | ---: |
| Antes | 1.985 | 7,05 | 2.144 | 7,21 |
| Después | 2.059 | 6,58 | 2.177 | 6,21 |
| Next.js | 3.715 | 6,68 | 3.045 | 6,52 |

En caliente, Konae alcanzó el 55,4 % de la tasa de Next.js en públicas y el 71,5 % con sesión. La mediana de las tasas subió un 3,75 % y un 1,54 % frente al control de Konae. La mediana de los cambios por pareja fue de +3,15 % y +4,57 %. El cambio ganó 10 de 18 rondas en cada tipo de acceso. El [TSV con las tasas por ronda](estado-inicial.tsv) permite ver la dispersión. Los resultados no demuestran una mejora estable del caudal HTTP.

La CPU mediana del servidor y sus workers por lectura pasó de 2,14 a 2,09 ms en públicas y de 2,05 a 2,14 ms con sesión. Next.js consumió 0,36 y 0,42 ms. El RSS agregado de los cuatro workers pasó de 101,5 a 102,6 MiB. El ahorro medido corresponde a los bytes que se copian al crear una instancia. No observé una caída sostenida del RSS.

## Aislamiento

Pasaron las 12 pruebas del preparador y 35 del ejecutor Wasm en Docker sobre Linux arm64. La suite dejó fuera dos mediciones manuales. Las pruebas cubren la restauración de un array de 12 MiB tras una excepción en el mismo PID, cambios de actor, límites de memoria, lecturas de 100 MB por partes y la carga de seis componentes distintos en un proceso.
