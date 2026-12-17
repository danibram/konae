# Cuánto cuesta restaurar la memoria de una Function

En las dos tandas con 24 clientes, destruir la instancia y su Store costó 70 y 73 µs de CPU por lectura. Wasmtime dedicó entre 45 y 47 µs a recorrer y restaurar las regiones de memoria y entre 16 y 17 µs a localizarlas. El escaneo y la limpieza de tablas sumaron unos 2 µs. Con seis clientes, el total bajó a 52 y 53 µs.

La [sonda anterior](../phases/README.md) midió 61 µs con el prototipo que evita el viaje de vuelta de las filas. Estas [mediciones](phases.tsv) usan la ruta de la PR en `646e0503` y añaden relojes dentro de Wasmtime. Las dos sondas adelantan la destrucción al envío de la respuesta para devolver los tiempos en una cabecera. Los resultados incluyen ese cambio y el coste de medir.

## Por qué importa la petición anterior

Linux conserva las páginas privadas incluso después de que Wasmtime restaure en ellas los bytes de la imagen inicial. El siguiente escaneo vuelve a encontrarlas. El contenido vuelve al estado inicial, pero el trabajo necesario para restaurarlo depende de lo que hizo la app antes.

Ejecutamos una Function con Hono en un solo worker. El banco respondió a la acción `public.read` con 20 filas de 2.841 bytes en total. Intercaló una respuesta de una fila grande y volvió a pedir las mismas 20 filas. Comprobó cada cuerpo y el PID. La tabla muestra las medianas de cuatro ejecuciones. Cada valor posterior cubre las lecturas 417 a 816 tras la fila grande.

| Relleno de la fila | kB copiados antes | kB copiados después | Limpieza antes | Limpieza después |
| --- | ---: | ---: | ---: | ---: |
| 32 KiB | 836 | 1.053 | 33,5 µs | 38,1 µs |
| 128 KiB | 836 | 1.577 | 32,2 µs | 49,7 µs |
| 256 KiB | 836 | 2.232 | 33,7 µs | 65,3 µs |
| 640 KiB | 836 | 2.232 | 32,4 µs | 66,2 µs |

Los [resultados por variante](spikes.tsv) incluyen el control `cmpProbeReal`. En `cmpProbeLimit` redujimos de 10 a 1 MiB el presupuesto de páginas residentes. Tras la fila de 256 KiB, el worker gastó 304 µs de CPU por lectura frente a 257 µs con el control. Limitar los bytes copiados también obliga a descartar páginas que la siguiente lectura necesita.

En `cmpProbeTrim`, [descartamos las páginas privadas](shrink.patch) tras ocho ejecuciones con al menos 2 MiB menos de memoria accesible que el máximo del slot. El coste volvió a 34,6 µs tras la fila de 256 KiB. Al repetir el ensayo por HTTP con subidas, la copia siguió por encima de 2 MB. El tamaño de la región accesible no detectó ese caso.

## Cómo se midió en Linux

Usamos Docker Linux arm64, kernel 7.0.14, Wasmtime 48.0.11 y k6 2.4.0. Seis apps compartían las CPU 0 a 5 con dos workers por app. k6 usaba las CPU 6 a 8. Cada app tenía 48 cuentas. Una de cada cinco lecturas usaba sesión. El banco comprobó el rechazo de las lecturas privadas sin sesión y k6 comparó cada respuesta correcta con las filas esperadas para la app y la cuenta.

Para medir el control, aplica [profile.patch](profile.patch) al código de Wasmtime tras el parche de Linux de Konae y [header.patch](header.patch) desde `kernel-rs`. Compila con la copia local de Wasmtime y usa `WORKER_PHASES=drop` en [el cliente](../load.js). La cabecera de diagnóstico solo se usa en el banco. Los tiempos de [phases.tsv](phases.tsv) son medias del reloj de CPU del hilo. `linear_us` incluye el escaneo y la restauración. Los kB son decimales. Los contadores viajan multiplicados por mil porque el cliente divide toda la cabecera entre mil.

## Qué cambia después de subir archivos

El [prototipo de descarte periódico](budget.patch) cuenta cuántas veces seguidas el escaneo de un slot restaura más de 1 MiB. Tras 64, pide a Wasmtime que descarte las páginas privadas en la siguiente limpieza. Usa el mecanismo habitual de Wasmtime para recuperar el contenido de la imagen o ceros. Cada petición sigue recibiendo una instancia y un Store nuevos. El parche solo se aplica en el banco.

Enviamos ocho POST de 256 KiB a `/api/ingress/public` por app, en cuatro tandas de dos por app. Verificamos el tamaño y el SHA-256 de las 48 respuestas. Después medimos solo los GET. En la tanda con sonda, la media de bytes copiados por GET bajó de 2.090 a 858 kB y la limpieza de 139,7 a 72,6 µs.

Para medir el caudal quitamos las sondas. Cada variante tuvo sus propios procesos, una copia de las mismas bases y cinco segundos de calentamiento. Alternamos el orden de los servidores en ocho rondas de cuatro segundos por variante. Todos los bloques usaron 24 clientes. Las subidas se hicieron una sola vez por servidor antes de la primera ronda.

| Carga | Runner | Lecturas/s | p95 | CPU del worker por lectura | Cambio por ronda |
| --- | --- | ---: | ---: | ---: | ---: |
| [Lecturas](reads.tsv) | Control | 8.186 | 5,63 ms | 467 µs | |
| Lecturas | Búfer de 128 regiones | 8.249 | 5,48 ms | 471 µs | +8,33 %, ganó 5 de 8 |
| Lecturas | Descarte periódico | 7.714 | 5,79 ms | 501 µs | +0,17 %, ganó 4 de 8 |
| [Tras las subidas](uploads.tsv) | Control | 6.605 | 6,69 ms | 600 µs | |
| Tras las subidas | Descarte periódico | 8.320 | 5,37 ms | 471 µs | +27,22 %, ganó 8 de 8 |

Cada columna muestra la mediana de ocho valores. La última calcula el cambio de caudal frente al control de la misma ronda antes de tomar la mediana. En las lecturas normales el control osciló entre 4.987 y 8.981 lecturas/s. La variación impide atribuir una mejora estable al cambio de búfer. Esa variante solo cambia `MAX_REGIONS` de 64 a 128 en `src/runtime/vm/sys/unix/pagemap.rs` para que quepan las 98 regiones habituales en una llamada.

Las 1.220.661 lecturas de estos bloques devolvieron las filas esperadas. Los datos miden el coste que persiste después de las subidas. Excluyen el tiempo de subir los archivos.
