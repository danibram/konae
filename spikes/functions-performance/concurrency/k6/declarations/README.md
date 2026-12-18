# Cuánto cuesta declarar más Functions

En el control de tres minutos, Konae pasó de 7015 a 7396 lecturas/s con cuatro Functions por app. Next.js alcanzó 18.216.

Con 32 Functions por app, compartir las declaraciones elevó el caudal de 6172 a 6965 lecturas/s en las tandas cortas. En las tandas cortas con cuatro Functions la diferencia cambió de signo al invertir el orden.

## Qué medimos

Cada app expone cuatro Functions que comparten un módulo de Hono. Para la segunda prueba añadimos 28 rutas públicas que usan el mismo módulo. k6 siguió leyendo únicamente de las dos rutas originales de registros. Así medimos el efecto del tamaño del manifiesto con el mismo volumen de datos por respuesta.

El Kernel buscaba la Function antes de esperar el bloqueo de publicación y de nuevo al adquirirlo. Cada copia del despliegue duplicaba todas las declaraciones y cada búsqueda copiaba la Function seleccionada. Ahora las copias del mismo manifiesto comparten el mapa de declaraciones mediante `Arc`. Las búsquedas iniciales toman referencias. Solo copiamos la declaración que pasa a la invocación después de comprobar la publicación vigente.

Las sesiones, los resultados y el estado de JavaScript siguen siendo independientes. Cada petición crea un Store y una instancia de Wasmtime. Una prueba cambia una ruta pública a autenticada entre la primera consulta y el despacho, y comprueba que la petición sin sesión recibe un 401.

## Comparación con el Kernel anterior

Ejecutamos cada serie en el orden anterior, nuevo, nuevo, anterior. Las medias de caudal usan las tasas de k6. La CPU por lectura divide el tiempo acumulado por todas las lecturas correctas de cada versión. Los dos p95 de cada casilla siguen el orden temporal de esa versión.

| Functions por app | Kernel | Segundos por tanda | Lecturas correctas | Lecturas/s | p95 en ms | CPU Kernel en µs | CPU workers en µs |
| ---: | --- | ---: | ---: | ---: | --- | ---: | ---: |
| 4 | Anterior | 25 | 301.435 | 6028 | 8,80 y 5,78 | 337 | 504 |
| 4 | Nuevo | 25 | 317.605 | 6351 | 6,68 y 7,59 | 317 | 486 |
| 32 | Anterior | 15 | 185.228 | 6172 | 6,46 y 6,62 | 383 | 471 |
| 32 | Nuevo | 15 | 209.011 | 6965 | 5,69 y 5,87 | 305 | 441 |

Con cuatro Functions el Kernel anterior pasó de 5041 a 7015 lecturas/s entre las dos tandas. Esa variación supera la diferencia media del 5,4 %. Con 32 Functions, las dos tandas anteriores dieron 6172 lecturas/s y las nuevas dieron 6982 y 6948. El p95 mejoró en ambas parejas. El coste de CPU de los workers también varió aunque mantuvimos el mismo binario. No podemos atribuir todo el 12,8 % de diferencia al cambio del Kernel.

## Llamadas a malloc por lectura

En cuatro tandas adicionales de seis segundos contamos las llamadas a `malloc` del proceso del Kernel entre el calentamiento y el final de la medición. La sonda no cuenta `calloc`, `realloc` ni los procesos hijos. Los bytes solicitados incluyen asignaciones que el Kernel libera durante la petición. No equivalen a memoria residente.

| Functions por app | Anterior | Nuevo | Reducción |
| ---: | ---: | ---: | ---: |
| 4 | 649,5 | 564,5 | 13,1 % |
| 32 | 1338,6 | 684,7 | 48,9 % |

## Tres minutos con seis apps frente a Next.js

Volvimos a usar cuatro Functions por app. Medimos primero Next.js y después Konae. Añadimos un control de tres minutos con el Kernel anterior tras terminar las sondas de memoria. Las tres tandas completas terminaron sin errores HTTP, respuestas incorrectas ni iteraciones omitidas.

| Servidor | Lecturas correctas | Lecturas/s | p50 ms | p95 ms | p99 ms | CPU del servidor | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 3.278.951 | 18.216 | 0,74 | 3,97 | 6,79 | 5,63 | 1958 |
| Konae nuevo | 1.331.332 | 7396 | 2,85 | 5,40 | 8,72 | 5,18 | 179 |
| Konae anterior | 1.262.794 | 7015 | 3,02 | 5,69 | 8,90 | 5,20 | 182 |

Los seis intervalos de 30 segundos del nuevo Kernel dieron entre 7305 y 7447 lecturas/s. Cada app atendió entre 1170 y 1263 lecturas/s. El p95 fue de 5,37 ms en la ruta pública y 5,51 ms en la privada. Konae alcanzó el 40,6 % del caudal de Next.js con el 9,2 % de su RSS. La suma de RSS puede contar varias veces páginas compartidas.

El coste del Kernel bajó de 300 a 280 µs de CPU por lectura. Los workers pasaron de 442 a 421 µs con el mismo binario. Con seis CPU al 100 %, alcanzar 10.000 lecturas/s exige bajar de 702 a 600 µs, un 14,5 %. Si el consumo se mantiene en 5,18 CPU, el límite baja a 518 µs, un 26,2 % menos. Estos tiempos de CPU no incluyen las esperas en cola.

El nuevo Kernel sirvió un 5,4 % más de lecturas que el control de tres minutos. Las tandas largas se hicieron una sola vez por versión. La [sesión anterior](../cpu/README.md) dio 5022 lecturas/s en Konae y 11.423 en Next.js. También cambió el rendimiento de Next.js, así que para estimar la mejora usamos los dos binarios de Konae medidos en la misma sesión.

## Entorno y reproducción

Usamos Docker Linux arm64 sin red externa, Next.js 16.4.6 y k6 2.4.0. Reservamos las CPU 0 a 5 para el servidor y las 6 a 8 para k6. Las seis apps compartían un Kernel con un worker por app. Next.js ejecutó un proceso por app. Los datos de ambos servidores estaban en el mismo sistema de archivos temporal en memoria. Cada tanda arrancó procesos nuevos y tuvo cinco segundos de calentamiento.

Los 24 clientes esperaban la respuesta para enviar otra petición. El 80 % de las lecturas eran públicas. El resto rotaba entre 48 cuentas de cada app. k6 comprobó los 20 identificadores y valores de cada respuesta. Antes de medir, comprobamos que cada ruta privada devolvía 401 sin sesión. Las tablas excluyen el calentamiento, la instrumentación de memoria y un arranque de Next.js que interrumpimos porque coincidía con una sonda.

Para repetir la prueba sigue la [preparación de k6](../README.md#repetir-la-prueba). Compila los dos Kernel en Linux con Rust 1.91.1 en modo release. En una carpeta coloca el binario de `2970ed6b` como `kernel`, el de `c460e13b` como `candidate`, y los mismos `konae-functions-prepare` y `konae-functions-runner-wasm` para ambos. La opción `--reads` usa el ejecutable llamado `kernel`. Preparamos una carpeta aparte para medir la versión nueva. El último comando repite también la tanda de Next.js.

```sh
set -eu
bins="$PWD/bins"
out=$(mktemp -d)
driver=spikes/functions-performance/concurrency/k6/docker.sh
BENCH_BINARIES="$bins" bash "$driver" "$out/comparison" --declarations
mkdir "$out/new"
cp "$bins/candidate" "$out/new/kernel"
cp "$bins/konae-functions-prepare" "$bins/konae-functions-runner-wasm" "$out/new/"
BENCH_BINARIES="$out/new" bash "$driver" "$out/reads" --reads
BENCH_BINARIES="$bins" bash "$driver" "$out/control" --reads
```

La sesión usó un script temporal. El modo `--declarations` del repositorio reproduce las dos configuraciones. Lo probamos con tandas de un segundo, reutilizando las bases de datos del ensayo y comprobando que generaba los mismos archivos de Functions y Actions.

Consulta el [caudal y los percentiles](results.tsv), la [CPU por proceso](cpu.tsv), los [resultados por app, sesión e intervalo](details.tsv), las [muestras de Usage](usage.tsv) y las [llamadas a malloc](malloc.tsv).
