# Qué cambia al diferir el registro de temporizadores de StarlingMonkey

Descartamos la inicialización diferida porque redujo el caudal un 1,53 % de mediana en 24 parejas de pruebas HTTP. La PR mantiene el adaptador anterior, la prueba de temporizadores y el modo de k6 para fijar la tasa de llegada.

En tres minutos, la candidata atendió 8.311 lecturas/s y Next.js 18.617. En la repetición de 90 segundos dieron 9.754 y 18.311, respectivamente. Konae no alcanzó las 12.000 lecturas/s con seis CPU de servidor.

## Seis apps con cuatro clientes por app

| Servidor | Segundos | Correctas | Lecturas/s | p50 ms | p95 ms | p99 ms | CPU del servidor | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 180 | 3.351.033 | 18.617 | 0,743 | 3,860 | 6,561 | 5,55 | 1.998,6 |
| Konae actual | 90 | 873.756 | 9.708 | 2,086 | 4,558 | 6,363 | 5,61 | 300,7 |
| Candidata descartada | 180 | 1.495.966 | 8.311 | 2,464 | 5,485 | 7,497 | 5,47 | 302,8 |
| Konae actual | 90 | 770.083 | 8.556 | 2,399 | 5,285 | 7,186 | 5,51 | 316,2 |
| Next.js, repetición | 90 | 1.648.037 | 18.311 | 0,747 | 3,936 | 6,743 | 5,58 | 1.983,8 |
| Candidata descartada, repetición | 90 | 877.859 | 9.754 | 2,107 | 4,557 | 6,259 | 5,65 | 294,4 |

Las [seis tandas](results.tsv) sumaron 9.016.734 lecturas correctas. No hubo errores HTTP, filas incorrectas ni iteraciones omitidas. Las dos referencias con el mismo código difirieron en 1151,5 lecturas/s. En la tanda de tres minutos, las [ventanas de 30 segundos](details.tsv) variaron entre 7671,2 y 9728,5 lecturas/s.

La [CPU del worker por lectura](cpu.tsv) pasó de 407,7 y 455,6 µs en las referencias a 461,9 µs en la candidata y 405,4 µs al repetirla. Los 394,4 µs del [informe anterior](../retention/README.md) corresponden a otra sesión. El Kernel conservó el mismo binario y consumió entre 171,1 y 197,7 µs. Las [muestras de Usage](usage.tsv) registraron 0 arranques en frío.

En la repetición, el coste conjunto fue de 580,3 µs, con 5,65 CPU de media. Para alcanzar las 12.000 lecturas/s con esa ocupación habría que ahorrar 109,5 µs por lectura. Incluso con las seis CPU al 100 %, el presupuesto sería de 500 µs.

## Qué ocurre al pedir 12.000 lecturas/s

Programamos 2000 peticiones/s por app durante 30 segundos. Cada servidor recibió cinco segundos de calentamiento con cuatro clientes por app. En la [primera prueba](rate/results.tsv) k6 empezó con 16 clientes por app y pudo subir a 32. Omitió iteraciones en ambos servidores. En la [segunda prueba](fixed/results.tsv) preasignamos 96 clientes por app. La [última prueba](final/results.tsv) repitió esa configuración con el adaptador que conserva la PR.

| Servidor y clientes por app | Correctas | Correctas/s | HTTP 503 | Sin iniciar | p95 de las correctas en ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Next.js, 16 a 32 | 354.761 | 11.825 | 0 | 5.246 | 8,999 |
| Candidata, 16 a 32 | 252.106 | 8.401 | 104.855 | 3.060 | 12,893 |
| Next.js, 96 | 356.847 | 11.891 | 0 | 3.159 | 27,293 |
| Candidata, 96 | 251.479 | 8.380 | 108.118 | 403 | 18,558 |
| Next.js, 96 | 355.542 | 11.850,5 | 0 | 4.467 | 30,204 |
| Konae actual, 96 | 261.299 | 8.707 | 98.553 | 157 | 19,141 |

En la última prueba, Konae rechazó el 27,4 % de las solicitudes que recibió. k6 registró errores `queue_full`. En las [5000 muestras finales por app](final/usage.tsv), la mediana de espera en cola estuvo entre 2,51 y 2,68 ms y la de ejecución entre 0,52 y 0,56 ms. No hubo arranques en frío en esa muestra.

Las iteraciones sin iniciar nunca llegaron al servidor. Las respuestas 503 cuentan como errores. Ninguna respuesta con estado 200 contenía filas incorrectas. El banco guarda los TSV antes de indicar el fallo de la prueba.

Para repetir la última prueba con la [biblioteca de mimalloc](../README.md) en el Kernel, usa el modo de tasa fija de [8753f803](https://github.com/danibram/konae/commit/8753f803e2d8e1cfe96ceaf6d2eee01a884fe310). El directorio de resultados debe estar vacío.

```sh
BENCH_MIMALLOC="$out/libmimalloc.so.2" bash spikes/functions-performance/concurrency/k6/docker.sh "$(mktemp -d)" --target-rps 12000
```

## Comparación por parejas

Las [24 parejas](http.tsv) sumaron 2.040.410 lecturas correctas. Los dos Kernels mantuvieron copias separadas de las bases y recibieron tráfico por turnos. Cada serie empezó con cinco segundos de calentamiento por versión. Cada pareja reunió dos bloques de cinco segundos, uno por grupo. Alternamos qué grupo recibía la carga primero y, tras doce parejas, intercambiamos los preparadores entre grupos. La columna `first` indica la versión que arrancó primero en la serie.

| Medida | Mediana anterior | Mediana nueva | Mediana del cambio por pareja | Parejas favorables |
| --- | ---: | ---: | ---: | ---: |
| CPU de workers en µs | 444,94 | 441,22 | 1,03 % | 10 de 24 |
| CPU del Kernel en µs | 188,09 | 188,34 | 0,43 % | 10 de 24 |
| CPU total en µs | 633,23 | 629,56 | 1,23 % | 8 de 24 |
| Lecturas/s | 8.814,20 | 8.805,85 | -1,53 % | 6 de 24 |
| p95 en ms | 5,07 | 5,05 | 1,99 % | 7 de 24 |

La candidata sirvió menos lecturas por segundo en 18 de 24 parejas. La mediana del cambio fue de −1,30 % en la primera serie y −1,60 % al invertir los grupos. En la primera, el worker ahorró un 1,26 % de CPU. En la segunda consumió un 2,31 % más. Las medianas de cada versión pueden proceder de rondas distintas. Para medir el cambio comparamos cada bloque con el de la otra versión en esa misma ronda.

El ahorro de la prueba aislada no se reprodujo al ejecutar las lecturas HTTP. [5a80c648](https://github.com/danibram/konae/commit/5a80c648160b3ec943dd2169a4cf86bab6f4cf6e) restauró el adaptador. El siguiente paso que probaría es medir cuánto cuesta reanudar el handler tras la acción y cuánto tarda el hilo en recuperar la CPU bajo carga. Los contadores actuales suman CPU de los procesos y no separan esa espera.

## Qué intentaba ahorrar la candidata

En [4ebfd50b](https://github.com/danibram/konae/commit/4ebfd50bb820f6e5f6c4afb1c5645848b0702abe), el adaptador de StarlingMonkey solo preparaba los clientes de módulos si la invocación declara operaciones. El primer temporizador creaba el registro que permite cancelarlo. El adaptador conservaba el constructor de Map antes de cargar la app. Las peticiones sin temporizadores evitaban recorrer y vaciar un registro sin entradas.

El preparador generó [343 bytes más de datos activos](sizes.tsv) en la imagen de Hono. La inicialización diferida evita trabajo al terminar la petición, pero no redujo la imagen. Un bloqueo de lectura en Linux confirmó que el Kernel abrió componentes distintos con cada preparador y volvió al original cuando recuperó el anterior.

## Coste del worker sin HTTP ni SQLite

El supervisor de Rust envió un GET público a Hono por el protocolo del worker. La acción devolvió 20 filas fijas. El supervisor comprobó el nombre de la acción, el estado HTTP y el cuerpo completo. El tiempo incluye los mensajes entre procesos. Cada variante mantuvo un proceso con UID 10002 y límite de escritura en archivos de cero bytes. Cada llamada recibió su propio Store, instancia de Wasmtime y estado de JavaScript.

Tras dos rondas de calentamiento alternamos el orden de los bloques. En cada pareja calculamos el cambio relativo de la mediana de tiempo de pared. Las cifras de esta tabla no miden CPU bajo carga. La [serie completa](paired.tsv) incluye también los ensayos exploratorios.

| Variante | Rondas | Llamadas por bloque | Referencia en µs | Variante en µs | Cambio por pareja | Rondas más rápidas |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Candidata descartada | 100 | 201 | 251,56 | 250,46 | −0,54 % | 64 |
| Weval 0.4.1 | 48 | 101 | 253,48 | 260,25 | +2,14 % | 6 |
| Binaryen 132 con `wasm-opt -O3` | 42 | 101 | 251,52 | 252,27 | +0,44 % | 17 |
| Wasmtime con `table_lazy_init(false)` | 48 | 151 | 252,29 | 587,23 | +133,13 % | 0 |
| mimalloc en el worker | 94 | 231 | 254,23 | 260,08 | +2,20 % | 7 |

Weval usó su variante del motor y la caché de ComponentizeJS. Binaryen optimizó el módulo principal después de generar la imagen. La inicialización completa de tablas perdió las 48 rondas. Conservamos la configuración de Wasmtime. Para probar mimalloc en el worker enlazamos el runner contra la biblioteca de Linux y comprobamos el orden de carga. El binario de la PR conserva su asignador. En los ensayos de JavaScript, mover la limpieza de la petición a otra promesa llegó a ahorrar un 4,25 % junto con otros cambios. Lo descartamos porque adelanta la limpieza respecto a las microtareas de la app. La segunda serie exploratoria coincidió en parte con la compilación de otra variante. La confirmación del adaptador se ejecutó por separado.

## Condiciones de las pruebas

Usamos Docker Linux arm64 sin red externa, Wasmtime 48.0.11, k6 2.4.0, Hono 4.13.19 y Next.js 16.4.6. El servidor disponía de las CPU 0 a 5 y k6 de las CPU 6 a 8. Next.js arrancó un proceso por app. Konae usó un Kernel con mimalloc 2.0.9 y dos workers por app. Son ajustes del ensayo. La instalación mantiene sus valores predeterminados.

Las seis apps leyeron copias equivalentes de las bases SQLite en un sistema de archivos en memoria. Antes de medir comprobamos que la ruta privada de cada app devolvía 401 sin sesión. Cuatro lecturas de cada cinco fueron públicas. La quinta rotó entre 48 cuentas de la app. k6 comparó las 20 filas de cada respuesta con las de la app y la cuenta correspondientes.

Cada tanda con 24 clientes empezó con cinco segundos de calentamiento. Cada cliente esperó la respuesta antes de pedir la siguiente lectura. Los contadores de CPU de Konae incluyen tres segundos al final de cada tanda para que Usage procese las últimas muestras. k6 excluye esa espera del caudal. El RSS agregado puede contar páginas compartidas varias veces.

En el primer intento por parejas, los dos Kernels compartieron el UID de los workers. Los 24 procesos necesitaban 72 hilos y el límite de Linux para ese usuario era 64. El segundo grupo solo mantuvo nueve workers. Registramos 2815 errores 502 en sus tres bloques completos, incluido el calentamiento, y detuvimos la prueba. Repetimos con los UID 10002 y 10003, uno por grupo, y comprobamos los límites de procesos y escritura en cada bloque. Cada grupo mantuvo doce workers. Las tandas individuales siempre usaron el UID 10002.

Con la candidata pasaron en Docker 12 pruebas del preparador, seis del runner y 20 de integración con workers. Cubren la restauración de memoria tras un fallo, la separación de cuentas y capacidades, la cancelación, el reloj, los temporizadores y las operaciones de módulos. La prueba nueva sustituye el Map global de la app antes de programar el primer temporizador. Tras restaurar el adaptador pasaron las seis pruebas del runner y otras seis de integración, incluida la nueva.
