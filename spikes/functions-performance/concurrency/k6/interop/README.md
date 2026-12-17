# Cuánto cuesta el paso entre JavaScript y Rust en una lectura

La [cota UTF-8](https://github.com/danibram/konae/commit/15193291) evita dos codificaciones cuando una sola cabecera cabe incluso en el peor caso. En una lectura pública de Hono eliminó 254 de 6.480 pasos de SpiderMonkey. En las 16 parejas de k6, la mediana del cambio de caudal fue +0,72 %. En las tandas separadas de 90 segundos dio 8.205 lecturas/s frente a 8.476 de la referencia y 14.264 de Next.js. Los datos no demuestran una ganancia estable de caudal.

La PR conserva esa reducción de conversiones y la nueva prueba de aislamiento. Retiramos los cambios de entrada y mantuvimos las variantes del intérprete fuera del producto. Ninguna versión de Konae sostuvo 12.000 lecturas/s.

El mejor resultado de Konae fue experimental. El primer adaptador con ocho saltos completó 8.804 lecturas/s con 24 clientes y 7.134 al programar 12.000/s. El worker usó 444,69 µs de CPU en la primera tanda. Frente a los 465,78 µs de la referencia en esta sesión, ahorró 21,09 µs por lectura.

## Seis apps contra Next.js

Cada servidor recibió cinco segundos de calentamiento. En las tandas de 90 segundos, cuatro clientes por app esperaron cada respuesta antes de pedir la siguiente. Los percentiles de ambas tablas solo incluyen lecturas correctas. Las tandas largas se ejecutaron por separado y están sujetas a variaciones de carga del equipo.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | CPU del Kernel en µs | CPU del worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Next.js](sustained/results.tsv) | 14.263,6 | 1.283.814 | 0 | 0 | 5,00 | 8,45 | N/A | N/A |
| [Konae original](sustained/results.tsv) | 8.476,1 | 762.888 | 0 | 0 | 5,25 | 7,15 | 201,1 | 465,8 |
| [Konae con el adaptador revisado](sustained/results.tsv) | 7.946,4 | 715.195 | 0 | 0 | 5,80 | 8,23 | 212,9 | 494,0 |
| [Konae con la cota UTF-8](response/results.tsv) | 8.205,3 | 738.504 | 0 | 0 | 5,48 | 7,62 | 203,9 | 480,1 |
| [Konae con el primer adaptador y ocho saltos](combined/results.tsv) | 8.804,3 | 792.418 | 0 | 0 | 5,08 | 6,95 | 194,7 | 444,7 |

### 12.000 lecturas/s programadas

k6 programó 2.000 llegadas/s por app durante 30 segundos, con 96 clientes reservados por app. Medimos el adaptador revisado, la referencia y Next.js en orden inverso al de las tandas de 90 segundos. Después de las comparaciones por parejas ejecutamos las dos cargas con la cota UTF-8 y finalmente con el primer adaptador y los ocho saltos. La prueba falla si hay peticiones rechazadas, datos incorrectos o iteraciones sin iniciar. Las columnas de CPU de Konae incluyen el coste de los rechazos.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | CPU del Kernel en µs | CPU del worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Konae con el adaptador revisado](fixed/results.tsv) | 6.801,5 | 204.159 | 150.527 | 5.328 | 32,32 | 52,98 | 286,0 | 527,3 |
| [Konae original](fixed/results.tsv) | 6.683,3 | 200.619 | 154.457 | 4.930 | 31,19 | 51,85 | 291,4 | 543,8 |
| [Next.js](fixed/results.tsv) | 11.438,6 | 343.195 | 0 | 16.811 | 52,64 | 95,67 | N/A | N/A |
| [Konae con la cota UTF-8](response/results.tsv) | 6.786,3 | 203.637 | 153.758 | 2.609 | 27,97 | 44,05 | 283,6 | 536,3 |
| [Konae con el primer adaptador y ocho saltos](combined/results.tsv) | 7.133,6 | 214.058 | 141.196 | 4.754 | 31,55 | 53,47 | 276,2 | 513,0 |

### Presupuesto de CPU

Con seis CPU, 12.000 lecturas/s permiten gastar como máximo 500 µs de CPU por lectura entre el Kernel y los workers. En la tanda de 90 segundos con [la cota UTF-8](response/cpu.tsv), el Kernel usó 203,86 µs y los workers 480,08 µs. Los 683,94 µs totales tendrían que bajar un 26,9 % incluso con ocupación completa. La [referencia](sustained/cpu.tsv) usó 666,86 µs en total.

En la [prueba a ritmo fijo](response/results.tsv), el servidor rechazó 153.758 peticiones y k6 no pudo iniciar otras 2.609. [Next.js](fixed/results.tsv) atendió todas las que recibió, pero k6 no inició 16.811. Ninguno superó los umbrales de esa carga.

La [combinación experimental](combined/cpu.tsv) usó 194,70 µs en el Kernel y 444,69 µs en el worker, 639,39 µs en total con 24 clientes. Incluso en esa variante falta reducir un 21,8 % el consumo de CPU por lectura para caber en 500 µs.

## Comparación por parejas con k6

Los tres Kernels recibieron por turnos los mismos 24 clientes. Tras cinco segundos de calentamiento por Kernel, rotamos e invertimos el orden de los bloques de cuatro segundos a lo largo de ocho rondas. En la segunda serie intercambiamos los grupos de la referencia y la variante de ocho saltos, y sustituimos el primer adaptador por el revisado. La referencia y la versión de ocho saltos fueron las mismas en ambas series.

Después de las tandas largas repetimos la comparación entre la referencia y el adaptador revisado con tráfico simultáneo. Cada Kernel recibió dos clientes por app y compartió las seis CPU con el otro. Invertimos el orden de arranque y el UID de los workers en la segunda serie. Cada pareja duró cinco segundos. Las tasas de estas filas corresponden a un solo Kernel.

La columna de lecturas correctas por segundo muestra la mediana de la variante en cada serie. Para los [cambios relativos](changes.tsv) calculamos primero el porcentaje de cambio frente a la referencia de la misma ronda y después la mediana de los ocho porcentajes. Cada Kernel usó una copia de las bases y sus propios workers. Verificamos los archivos de la caché en uso mediante los bloqueos de Linux.

| Arranque | Variante | Correctas/s | Cambio de caudal | Parejas con más caudal | Cambio del p95 | Cambio de CPU del worker |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| [Original primero](paired-base-adapter-mix/paired.tsv) | Primer adaptador | 8.213,8 | +5,85 % | 5 de 8 | −4,75 % | −7,83 % |
| [Original primero](paired-base-adapter-mix/paired.tsv) | Primer adaptador y ocho saltos | 8.372,1 | +6,05 % | 7 de 8 | −4,05 % | −7,36 % |
| [Original último](paired-mix-final-base/paired.tsv) | Primer adaptador y ocho saltos | 8.071,1 | +2,25 % | 6 de 8 | +0,78 % | −3,47 % |
| [Original último](paired-mix-final-base/paired.tsv) | Adaptador revisado | 7.822,6 | −4,62 % | 3 de 8 | +5,15 % | +3,09 % |
| [Simultánea, original último](shared-final-base/paired.tsv) | Adaptador revisado | 3.110,4 | +2,11 % | 6 de 8 | −0,93 % | −1,43 % |
| [Simultánea, original primero](shared-base-final/paired.tsv) | Adaptador revisado | 3.314,6 | 0,00 % | 4 de 8 | −0,01 % | −3,03 % |
| [Original último](paired-headers-base/paired.tsv) | Solo cota UTF-8 | 8.273,9 | −2,17 % | 3 de 8 | +3,84 % | +2,65 % |
| [Original primero](paired-base-headers/paired.tsv) | Solo cota UTF-8 | 8.437,6 | +1,29 % | 6 de 8 | −1,69 % | −3,41 % |

Al [agrupar las 16 parejas](pooled.tsv) de cada comparación, la cota UTF-8 sola ganó nueve veces en caudal. El cambio mediano fue +0,72 % en caudal y −0,41 % en CPU del worker. La ventaja cambió de signo al invertir el arranque. Estos resultados no demuestran una mejora HTTP estable.

El primer adaptador con ocho saltos ganó 13 de 16 parejas en caudal y 14 en CPU del worker. Los cambios medianos fueron +3,72 % y −4,56 % respectivamente. Estas parejas comparan la combinación completa con la referencia. Los ocho bloques que comparan directamente el primer adaptador con y sin los saltos dieron un +2,79 % de caudal y un −2,81 % de CPU del worker al añadirlos.

El adaptador revisado perdió cinco de las ocho parejas alternas en caudal. Con los dos Kernels simultáneos ganó 10 de 16 parejas en caudal y 15 en CPU del worker. En esa prueba la mediana del cambio fue +1,08 % en caudal y −2,49 % en CPU del worker.

## Qué ejecuta SpiderMonkey

Para una lectura pública de Hono con 20 filas, la [traza del intérprete](steps.tsv) registró 6.480 instrucciones en la referencia, 6.226 con la cota UTF-8 y 5.893 con el adaptador revisado. Contamos cada paso al entrar en la tabla de saltos de SpiderMonkey en Wasm. Las sondas registraron el código de operación y su destino. Los tiempos se midieron sin sondas. Un paso del intérprete puede llamar a funciones nativas, así que el recuento no mide tiempo de CPU.

El [adaptador experimental](https://github.com/danibram/konae/commit/4807e139) construye las cabeceras a partir de las parejas del JSON de Rust. Cada pareja pasa por `Headers.append`, que normaliza y valida los campos. La petición recibe ese objeto nuevo. Si la app proporciona un iterable al constructor público de Headers, se mantiene su iterador. El adaptador omite la creación de clientes de módulos cuando la lista de operaciones está vacía y pasa los bloques de respuesta a la función del host sin otra llamada de JavaScript.

Para una [respuesta con una sola cabecera](https://github.com/danibram/konae/commit/15193291), cada unidad de UTF-16 ocupa como máximo tres bytes en UTF-8. Si incluso ese máximo cabe en 16.384 bytes, evitamos codificar el nombre y el valor para contar los bytes. Cuando la cota supera el límite, las entradas no son cadenas o hay varias cabeceras, los dos runners siguen contando los bytes exactos. La respuesta mantiene los límites de 128 campos y 16.384 bytes.

La acción sigue recibiendo datos nuevos. JavaScript analiza el resultado de la acción y la app puede modificar las filas antes de serializarlas. Cada petición crea un Store y una instancia de Wasmtime. El worker conserva el proceso y el código compilado.

## Coste del worker aislado

El supervisor invocó al runner de Linux con la misma Function y una acción simulada. Cada bloque verificó la operación solicitada, el estado HTTP y el cuerpo completo. Tomamos el tiempo de CPU de los hilos del worker con `schedstat` antes y después del bloque y dividimos la diferencia por el número de lecturas. El supervisor de esta prueba directa es el mismo de la [prueba del intérprete](https://github.com/danibram/konae/tree/3cd249eb/spikes/functions-performance/concurrency/k6/interpreter). La prueba HTTP usa el Kernel de la PR con el búfer de 16 KiB.

La [tabla de las siete series](worker.tsv) recoge las medianas de cada versión y el cambio mediano dentro de las parejas. Rotamos e invertimos el orden tras dos rondas de calentamiento. Cada variante tuvo un proceso distinto. El control `same` es un segundo proceso con el mismo componente de referencia.

| Serie | Variante | Parejas | Lecturas por bloque | CPU por lectura en µs | Cambio de CPU por pareja | Parejas con menor CPU |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Hono inicial | Original | 80 | 161 | 240,73 | | |
| Hono inicial | Primer adaptador | 80 | 161 | 235,73 | −2,00 % | 50 |
| Hono inicial | Primer adaptador y ocho saltos | 80 | 161 | 215,97 | −10,51 % | 75 |
| Hono inicial | Segundo proceso original | 80 | 161 | 240,64 | −0,34 % | 42 |
| Hono revisado | Original | 70 | 151 | 245,10 | | |
| Hono revisado | Adaptador revisado | 70 | 151 | 236,72 | −2,29 % | 47 |
| Hono revisado | Segundo proceso original | 70 | 151 | 246,50 | +1,59 % | 17 |
| Hash de filas | Original | 60 | 101 | 527,58 | | |
| Hash de filas | Primer adaptador | 60 | 101 | 509,41 | −3,35 % | 53 |
| Hash de filas | Primer adaptador y ocho saltos | 60 | 101 | 521,34 | −1,67 % | 49 |

En la serie `alone`, la cota UTF-8 por sí sola eliminó 254 pasos del intérprete. La variación mediana del coste de CPU fue del +0,17 % en 64 parejas y ganó 30 de ellas. El segundo proceso de referencia varió un +2,27 %. El cambio de instrucciones es medible, pero no se aprecia ahorro de CPU en esa serie.

En la serie `third` y la prueba de hash, `adapter` usa una segunda marca interna para identificar las cabeceras del host y comprueba el tamaño del registro de temporizadores antes de vaciarlo. En `guard`, el adaptador revisado aprovecha el mecanismo existente de transferencia de cabeceras, conserva el constructor global de la app para GET y mantiene la limpieza original de temporizadores. En `records`, una segunda Function construye un Map, calcula un hash con las 20 filas y falla si detecta estado de una petición anterior.

### Cinco variantes de la tabla de saltos

Sobre el primer adaptador probamos cinco formas de dividir la tabla de 206 destinos de SpiderMonkey. Todas mantienen la consulta dinámica en memoria y el destino por defecto. Los ocho saltos de la [prueba anterior](https://github.com/danibram/konae/tree/3cd249eb/spikes/functions-performance/concurrency/k6/interpreter) comparan los índices más frecuentes antes de ejecutar la tabla. El ensayo `split` usó 54 rondas de 151 lecturas por variante. Las cifras comparan cada combinación con la referencia sin cambios.

| Variante | Cambios sobre el primer adaptador | Cambio de CPU por pareja | Parejas con menor CPU |
| --- | --- | ---: | ---: |
| adapter | Sin cambios en el intérprete | −3,67 % | 47 |
| half | Corte en 103 | −3,55 % | 45 |
| small | Cortes en 8, 128 y 144 | −5,98 % | 47 |
| zones | Cortes en 16, 48, 96, 128 y 144 | −7,04 % | 50 |
| two | Cortes en 16 y 128 con dos saltos | −6,21 % | 49 |
| hot | Corte en 128 con ocho saltos | −9,35 % | 54 |
| mix | Ocho saltos sin dividir la tabla | −9,65 % | 52 |

Dividir la tabla no mejoró la mediana de la variante de ocho saltos. En la Function que calcula el hash, añadir esos saltos redujo el ahorro del adaptador. La PR mantiene la tabla original.

## Por qué retiramos el cambio de entrada

El [cambio de entrada](https://github.com/danibram/konae/commit/4807e139) redujo la CPU en la prueba aislada, pero en la tanda larga de k6 el caudal bajó un 6,25 % y el worker pasó de 465,8 a 494,0 µs de CPU por lectura. Además, el nuevo camino de GET dependía del valor de la propiedad globalThis, que una app puede reemplazar. [Restauramos la construcción anterior de Request](https://github.com/danibram/konae/commit/30c905a9) y medimos por separado la cota UTF-8 de las cabeceras.

Un próximo ensayo podría pasar los metadatos de entrada y salida como registros WIT tipados. Permitiría comparar el coste de crear objetos desde los registros con el de serializar y analizar JSON. Debería mantener los límites de tamaño y la validación del supervisor, y distinguir las conversiones de metadatos del JSON de las filas que consume la app.

## Cómo reproducir la combinación experimental

En una copia limpia de esta rama, aplica el [primer adaptador](adapter.patch) y el parche del intérprete desde la raíz y vuelve a compilar el preparador de Linux. La primera orden solo comprueba que los parches encajan.

```sh
dir=spikes/functions-performance/concurrency/k6
git apply --check "$dir/interop/adapter.patch" "$dir/interpreter/interpreter.patch"
git apply "$dir/interop/adapter.patch" "$dir/interpreter/interpreter.patch"
```

La primera variante evita la consulta al constructor global de Request para GET y cambia el número de argumentos que expone Headers. Por eso se conserva como experimento. El adaptador revisado intentó respetar el constructor de la app, pero añadió la dependencia de globalThis descrita arriba. La versión que queda en la PR no cambia los constructores.

## Carga y controles

Ejecutamos k6 2.4.0 en Docker Linux arm64 sin red externa, con Next.js 16.4.6, Hono 4.13.19 y Wasmtime 48.0.11. El servidor dispuso de las CPU 0 a 5 y k6 de las CPU 6 a 8. Next.js arrancó un proceso por app. Konae usó mimalloc 2.0.9 en el Kernel y dos workers por app, sin fijarlos a CPU concretas.

Las seis apps tenían bases SQLite independientes en tmpfs. Cuatro lecturas de cada cinco eran públicas. La quinta usaba una sesión que rotaba entre 48 cuentas de esa app. Antes de medir comprobamos que una petición privada sin sesión recibiera 401. k6 comparó cada cuerpo HTTP 200 con las 20 filas esperadas para la app y la cuenta correspondientes. Un HTTP 503 cuenta como rechazo, nunca como lectura correcta. Una iteración que k6 no pudo iniciar tampoco cuenta como lectura.

Los workers tenían un UID distinto del Kernel, un límite de escritura de archivos de cero bytes y un límite de 64 tareas por usuario. El tiempo de CPU por lectura procede de los contadores de proceso de Linux. En saturación incluye el trabajo de atender rechazos y se divide solo por lecturas correctas. El tiempo que un worker listo para ejecutar espera una CPU se mide aparte. Los [479 µs de la sesión anterior](https://github.com/danibram/konae/blob/db4e3527/spikes/functions-performance/concurrency/k6/affinity/final/cpu.tsv) corresponden a otra tanda de 90 segundos.

La nueva [prueba del runner](https://github.com/danibram/konae/commit/79dc25b2) alterna tres usuarios sin cambiar el proceso, verifica cabeceras repetidas y valores Unicode, y quita el acceso a OCR al usuario intermedio. Con el adaptador revisado pasaron 18 pruebas seleccionadas de Wasm. Repetimos seis de ellas con la versión de la PR, incluidas las de aislamiento y límites de cabeceras, y pasaron las seis. Pasaron diez pruebas seleccionadas de Wasm con la combinación experimental, incluidas las de aislamiento, cancelación y recuperación tras un bucle. También pasaron 20 de V8 y 7 del protocolo del preparador. La prueba de V8 que requiere delegación estricta de cgroups quedó sin ejecutar en este Docker. Comprobamos también 240 combinaciones de cabeceras contra el recuento exacto de bytes UTF-8.
