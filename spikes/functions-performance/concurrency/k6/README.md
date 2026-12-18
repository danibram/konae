# Seis apps concurrentes con k6 en Docker Linux

En tres minutos de lecturas continuas, Next.js sirvió 16.858 lecturas/s y Konae 4956. Konae usó cerca de una décima parte de la memoria residente. Las dos versiones devolvieron siempre las filas correctas. La ventaja de caudal que vimos con una sola app no se mantuvo con seis.

En la [prueba de registros WIT](wit/README.md), sustituir el JSON de los metadatos de petición y respuesta redujo el caudal un 10,3 % con 24 clientes. El informe compara la entrada, la salida y ambas juntas frente al adaptador actual.

El [experimento de conversión UTF-8 en C++](native/README.md) compara los enlaces de JavaScript y las funciones de SpiderMonkey con la misma firma WIT y los mismos mensajes JSON.

La [prueba de reutilización de filas SQL](rows/README.md) mide cuánto cuesta crear los objetos JavaScript y volver a codificarlos en respuestas de 20 y 200 filas. También comprueba si la app puede modificar y clonar las filas.

El [ensayo con referencias a filas](row-replies/README.md) mide si el worker puede devolver al Kernel el número de la acción en lugar de enviarle de vuelta las filas. Incluye el tráfico entre procesos y los rechazos ante referencias inválidas.

El [desglose de CPU por fase y tipo de ruta](phases/README.md) compara seis y 24 clientes, entradas compartidas y separadas, y un GET directo frente a Hono. Incluye la comparación con Next.js sin la sonda.

La [restauración de memoria del worker](drop/README.md) mide cuánto cuesta copiar las páginas privadas y cómo cambia ese coste después de una respuesta grande o una subida.

El [mapa de páginas de SpiderMonkey](pages/README.md) identifica la primera escritura de cada página observada y compara la copia completa con la copia por bloques.

La [revisión de Neon sobre Functions y la PR #131](review-neon.md) propone siete experimentos y detalla cómo comprobar el aislamiento y distinguir el coste de las lecturas del de los rechazos.

El [ensayo de saturación del Kernel](refusals/README.md) mide por separado los rechazos públicos y los que requieren sesión. Compara los cambios en Usage y en la validación del JSON con la versión anterior y con Next.js.

La [prueba de recuperación de workers](recovery/README.md) sigue los PID de las seis apps durante pausas del Kernel y de los workers. También reproduce una cancelación con una acción pendiente y comprueba el aislamiento de la siguiente petición.

El [diagnóstico de KF-06](turnover/README.md) cruza los PID de Linux con las cancelaciones y retiradas que registró el supervisor bajo carga.

El [perfil de ejecución de StarlingMonkey](guest/README.md) mide el trabajo que el adaptador puede adelantar al preparar la Function. Compara los pasos del intérprete, la CPU con 20 y 200 filas y el caudal frente a Next.js.

La [comparación de admisión por app](admission/README.md) repite la carga a 12.000 lecturas/s en ambos órdenes. Separa el p95 de la cola del p95 HTTP y compara el reparto de CPU entre seis, ocho, nueve y doce workers.

El [ensayo de cambios de contexto](switches/README.md) mide la CPU del supervisor al enviar y recibir mensajes. Compara los hilos de Tokio con un hilo por worker, con y sin afinidad, y repite la carga contra Next.js en ambos órdenes.

El [perfil de CPU del worker](worker-cpu/README.md) cruza las muestras de instrucciones del intérprete con el tiempo de las llamadas Wasm y la restauración de la memoria. Compara dos cambios en los saltos de SpiderMonkey y repite las lecturas contra Next.js.

El [recuento de objetos, propiedades y promesas](guest-allocations/README.md) mide cuánto cuesta esperar dos veces el resultado de una Function. Compara el enlace Wasm que devuelve la promesa del adaptador con el anterior y con Next.js.

El [coste de una lectura GET](read-budget/README.md) separa la CPU del Kernel y la del worker, mide el canal del cuerpo vacío y la huella de idempotencia y compara seis apps con Next.js.

La [prueba de llamadas internas de SpiderMonkey](internal-calls/README.md) cuenta las entradas en cada función Wasm y compara tres límites de expansión con la misma imagen inicial. Mide el coste en un worker y repite la carga de seis apps frente a Next.js.

Con cuatro clientes esperando respuestas por app, un worker por app repartió el caudal de forma más uniforme que la configuración predeterminada. El resultado justifica medir cuánto tiempo retiene cada app el segundo worker cuando otras esperan. En la [prueba posterior con tráfico desigual](sharing/README.md), las dos apps saturadas perdieron un 31 % de caudal al limitar cada app a un worker.

La [comparativa de cuatro y 32 Functions por app](declarations/README.md) mide cuánto cuesta copiar las declaraciones y repite las lecturas contra Next.js con el Kernel actualizado. El [perfil de CPU del worker](worker/README.md) separa las etapas de una lectura y compara cuatro formas de repartir las CPU. El [perfil de entrada](entry/README.md) mide la mejora al inicializar la vista de memoria y el decodificador UTF-8 durante la preparación. El [perfil de respuesta](reply/README.md) mide cuánto cuesta devolver las filas de una acción al cliente y compara las lecturas con Next.js. El [perfil del Kernel](kernel/README.md) compara el coste de preparar la petición y serializar las filas de SQL con seis apps activas. La [prueba con despliegues compartidos](deployments/README.md) mide el ahorro al evitar dos copias por petición y compara uno y dos workers por app. El [informe de Usage](retention/README.md) compara el coste de guardar las latencias y las tandas de tres minutos con glibc y mimalloc.

La [prueba del adaptador de StarlingMonkey](dispatch/README.md) compara 24 parejas de bloques HTTP y mide los rechazos al pedir 12.000 lecturas/s con seis apps.

El [perfil de la cola de Functions](queue/README.md) mide cuánto tarda cada app en conseguir un worker y cómo cambia la espera al limitar las solicitudes admitidas.

El [ensayo del decodificador de respuestas](decoder/README.md) compara el coste de validar el texto UTF-8 de las acciones y repite la prueba de 12.000 lecturas/s con k6.

El [perfil del intérprete de SpiderMonkey](interpreter/README.md) identifica las instrucciones más frecuentes en una lectura y mide el coste de los saltos de Wasm.

El [ensayo del intérprete y el paso de datos entre JavaScript y Rust](interop/README.md) compara los cambios del adaptador con cinco variantes de la tabla de saltos de SpiderMonkey.

La [prueba de afinidad y comunicación con el Kernel](affinity/README.md) compara seis y doce workers, la espera de CPU y las llamadas de lectura por petición.

## Cuatro clientes por app

Cada cliente espera la respuesta antes de enviar el siguiente GET. Next.js y Konae con seis workers recibieron tres minutos de tráfico continuo cada uno, tras diez segundos de calentamiento. La comprobación de los límites predeterminados de Konae duró un minuto después de otros diez segundos de calentamiento. Las tres tandas terminaron sin errores ni filas incorrectas.

| Servidor | Lecturas correctas | Lecturas/s | p50 ms | p95 ms | p99 ms | CPU del servidor | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js, seis procesos | 3.034.459 | 16.858 | 0,80 | 4,23 | 7,11 | 5,56 | 1937 |
| Konae, seis workers | 892.185 | 4956 | 4,11 | 9,15 | 13,00 | 5,01 | 194 |
| Konae, ocho workers | 296.179 | 4936 | 4,06 | 9,96 | 14,30 | 5,32 | 228 |

Next.js multiplicó por 3,40 el caudal de Konae en las tandas de tres minutos. La suma de RSS de sus procesos fue unas diez veces mayor. En la [prueba de una app](../entrada.md) medimos un solo proceso de Next.js y cuatro workers de Konae. Aquí las seis apps de Next.js pueden usar seis procesos a la vez. No cabe extrapolar el resultado de una sola app a este reparto.

El caudal de Konae pasó de 5843 lecturas/s en los primeros 30 segundos a 3854 en los últimos 30. El p95 pasó de 7,47 a 10,95 ms. Los seis procesos conservaron sus PID. Next.js osciló entre 14.257 y 18.371 lecturas/s por intervalo de 30 segundos. No repetimos las tandas largas en orden inverso. La prueba no determina la causa de la variación.

## Qué app esperó más

| Configuración | App 0 | App 1 | App 2 | App 3 | App 4 | App 5 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js, lecturas/s | 2812 | 2813 | 2835 | 2833 | 2777 | 2789 |
| Konae con seis workers, lecturas/s | 832 | 829 | 831 | 794 | 838 | 833 |
| Konae con ocho workers, lecturas/s | 643 | 1181 | 1178 | 643 | 646 | 645 |
| Cola con seis workers, mediana en ms | 3,40 | 3,42 | 3,46 | 3,61 | 3,43 | 3,44 |
| Cola con ocho workers, mediana en ms | 4,26 | 0,97 | 1,06 | 4,27 | 4,19 | 4,22 |

Con ocho workers, dos apps sirvieron 1,83 veces el caudal de las otras cuatro. En la muestra final, el tiempo de ejecución de las seis quedó entre 1,17 y 1,26 ms, pero las dos más rápidas esperaron unos 3,2 ms menos en cola. Ninguna de las dos configuraciones registró arranques en frío en sus últimas 30.000 invocaciones con cuatro clientes por app.

El reparto concuerda con la posibilidad de que dos apps retuvieran un segundo worker. La muestra de procesos no vincula cada PID a una app. Para comprobar esa hipótesis habría que registrar a qué app pertenece cada reserva y cuánto dura mientras las demás esperan. El ensayo tampoco mide lo que pierde una app que puede usar más de un worker cuando sus vecinas están ociosas.

## Ritmo fijo de 3600 GET por segundo

Durante un minuto, k6 programó 600 peticiones/s por app aunque hubiera otras en curso. Cada escenario comenzó con 16 clientes virtuales y pudo usar hasta 32. Los 503 cuentan como respuestas del servidor. Una iteración omitida indica que k6 no pudo iniciar la petición prevista. Los percentiles de esta tabla usan solo las respuestas HTTP correctas. Pueden favorecer al servidor que rechaza más peticiones.

| Servidor | Correctas | HTTP 503 | Omitidas por k6 | p95 ms | p99 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Next.js | 213.242 | 0 | 2762 | 8,31 | 59,96 |
| Konae, seis workers | 214.011 | 1689 | 306 | 4,01 | 15,37 |
| Konae, ocho workers | 209.573 | 5663 | 770 | 11,94 | 25,91 |

El 0,78 % de las peticiones enviadas a Konae con seis workers y el 2,63 % con ocho recibieron un 503. El cliente registró errores `queue_full`. No hubo respuestas 429 ni resultados con datos de otra app o cuenta. Los tres servidores tuvieron ráfagas en las que k6 agotó sus clientes disponibles.

Con seis workers observamos los mismos seis PID durante todo el minuto. Con ocho, el muestreo de procesos una vez por segundo detectó 70 PID distintos. La muestra final de 30.000 invocaciones registró 23 arranques en frío con ocho y ninguno con seis. El recuento de PID puede perder procesos breves. Los datos no permiten atribuir cada rechazo a un arranque.

### Control con más clientes virtuales

Repetimos dos veces 30 segundos a 3600 GET/s con 96 clientes virtuales preasignados por app. En la primera repetición, un cambio al lanzador mientras el proceso estaba en marcha interrumpió la copia de los JSON después de la prueba. Recuperamos los totales y percentiles del registro de consola. En la segunda ejecución se guardaron los resúmenes completos. Para comparar ambas usamos aquí el p95 de todas las solicitudes, incluidos los errores.

| Repetición | Servidor | Correctas | Errores HTTP | Omitidas por k6 | p95 ms |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | Next.js | 107.914 | 0 | 92 | 2,00 |
| 1 | Konae, seis workers | 107.343 | 661 | 0 | 2,78 |
| 1 | Konae, ocho workers | 107.691 | 314 | 0 | 3,71 |
| 2 | Next.js | 105.363 | 0 | 2.642 | 84,07 |
| 2 | Konae, seis workers | 106.017 | 1.686 | 303 | 5,27 |
| 2 | Konae, ocho workers | 102.939 | 5.045 | 21 | 17,58 |

La primera repetición invirtió el orden de las dos configuraciones de Konae por número de rechazos. Next.js pasó de un p95 de 2,00 a 84,07 ms entre repeticiones. Incluso con 96 clientes, k6 omitió 2642 iteraciones frente a Next.js y 303 frente a Konae con seis workers en la segunda repetición. La carga a ritmo fijo expuso fallos que los clientes en espera no detectaron. El número de clientes disponibles, los arranques y la duración cambiaron entre pruebas. Estas cifras no bastan para elegir un límite de workers para todas las instalaciones.

La [serie inicial](results.tsv) incluye 4.867.001 solicitudes enviadas. El [control de ritmo](rate-check.tsv) incluye las tres tandas de 30 segundos de la segunda repetición. En ambos casos los errores entran en la columna `errors`, las filas incorrectas en `wrong_data` y las iteraciones omitidas en `dropped`. Los campos `success_p95_ms` y `success_p99_ms` se limitan a respuestas satisfactorias.

## Montaje

Ejecutamos k6 2.4.0 en Docker Linux arm64 el 16 de diciembre de 2026. El contenedor tenía nueve CPU visibles y 8 GB de memoria en la máquina virtual. Limitamos los servidores a las CPU 0 a 5 y k6 a las CPU 6 a 8. El tráfico HTTP pasó por la interfaz local, sin red externa. Las tandas se ejecutaron una detrás de otra.

- Un Kernel ejecutó las seis apps con StarlingMonkey y Wasmtime 48.0.11. Usamos el worker y el Kernel de `b0f778dc` con los mismos SHA-256 que en la [prueba de entrega directa](../entrada.md). Los workers corrieron con UID y GID 10002. Cada petición creó un Store y una instancia nuevos.
- Next.js 16.4.6 ejecutó seis procesos de producción con Node 26, uno por app. Cada uno abrió su copia de las bases de datos de esa app. La referencia implementa el mismo handler, consulta y autenticación de sesión. El Kernel también aplica las reglas de admisión, los permisos de las acciones, el aislamiento de cada invocación y el registro de uso.
- Cada app tenía 48 cuentas sintéticas y 256 filas por cuenta y para el ámbito público. Usamos Hono 4.13.19 con TrieRouter y SQLite en WAL. Los valores identifican la app, la cuenta y la fila. Comprobamos antes de medir que la ruta privada sin sesión devolvía 401.
- Por cada cinco GET, cuatro eran públicos y uno usaba la sesión de una de las 48 cuentas por turnos. Las peticiones públicas rotaron entre 2048 direcciones de prueba por app. k6 verificó el estado 200 y comparó el cuerpo completo con el JSON esperado de 20 filas. La medición de HTTP incluye las respuestas de error salvo donde indicamos que se cuentan solo los éxitos.

La primera configuración de Konae permitía seis workers globales y uno por app. La segunda usaba los límites predeterminados de ocho globales y dos por app. Ambas admitían ocho peticiones simultáneas por app. No cambiamos el planificador ni los límites de producción.

Los tiempos del servidor proceden de las últimas 5000 invocaciones que conservaba cada app al terminar cada fase. Son una muestra del final. El cliente midió todas las peticiones. El consumo de CPU se calcula a partir de los contadores de los procesos en Linux. La memoria es la mediana de la suma de RSS del servidor y sus procesos hijos, muestreada cada segundo. Puede contar páginas compartidas varias veces. Excluye el generador de carga.

## Repetir la prueba

Se necesitan Docker con Buildx y las CPU 0 a 8 disponibles, Python 3.11 o posterior, Bash y el historial de Git que contiene el [fixture de referencia](https://github.com/danibram/konae/tree/a72833edb0f769dd1946e7cf0af97038896f532d/spikes/functions-next). Desde la raíz del repositorio, usa una carpeta de salida vacía para cada ejecución.

```sh
probe=spikes/functions-performance/concurrency/k6
bash "$probe/docker.sh" "$(mktemp -d)" --smoke
bash "$probe/docker.sh" "$(mktemp -d)"
bash "$probe/docker.sh" "$(mktemp -d)" --rate-check
```

El script construye la imagen de prueba y ejecuta el contenedor sin red externa. `BENCH_BINARIES` permite montar una carpeta con los binarios Linux `kernel`, `konae-functions-prepare` y `konae-functions-runner-wasm` ya compilados. Usamos esos binarios para las mediciones. La serie original usó la imagen de Next.js y el preparador de la prueba de entrada. La comprobación con 96 clientes usó el script de esta carpeta.

`--smoke` reduce las cargas a cinco segundos. `--rate-check` usa cinco segundos con cuatro clientes por app y treinta a ritmo fijo con 96 clientes por app. Los nombres de las series se conservan en todos los modos. La columna `seconds` indica la duración real configurada y `target_rps` vale cero cuando cada cliente espera la respuesta para enviar otra petición.

El informe conserva los [resultados](results.tsv), el [detalle por app, ruta e intervalo de 30 segundos](details.tsv) y las [muestras finales del Kernel](usage.tsv). En la carpeta de salida se guardan los resúmenes de k6, los contadores de procesos y las tablas. Para regenerarlas, ejecuta `python3 "$probe/summarize.py" /ruta/a/la/salida`. El análisis escribe los TSV y sale con error si detecta respuestas incorrectas, fallos HTTP o iteraciones omitidas. Es lo que ocurrió en la serie original.

## Comparar el reparto de workers

Ejecuta `bash spikes/functions-performance/concurrency/k6/docker.sh "$(mktemp -d)" --sharing` desde la raíz. Docker compila el Kernel actual y otra copia con [el parche de rotación](rotate.patch). Con `BENCH_BINARIES`, añade el segundo Kernel como `candidate` junto a los tres ejecutables habituales. El modo de comparación solo mide Konae.

Cada tanda arranca un Kernel, calienta las seis apps durante cinco segundos y mide otros treinta. Primero alterna el Kernel actual y la variante en orden A, B, B, A. Después prueba 3600 lecturas/s con 64 clientes preasignados por app. En las tandas `mix`, las dos primeras apps mantienen cuatro clientes cada una y las cuatro restantes reciben 100 lecturas/s cada una. En esas tandas `target_rps` vale cero porque el caudal total depende de las respuestas. Las últimas tandas comparan los límites de workers del Kernel actual.

El archivo `usage-outcomes.tsv` separa las últimas 5000 muestras de cada app por resultado. Para medir la cola de las lecturas que terminaron bien, usa las filas con `outcome=ok`. Los rechazos rápidos pueden bajar la mediana de `usage.tsv` aunque las lecturas correctas esperen más. Los dos archivos usan la misma muestra. Las mediciones antiguas sin resultados desglosados solo generan `usage.tsv`.

El informe separa los errores HTTP de las peticiones que k6 no pudo enviar. Las muestras de Usage de las apps con menos de 5000 lecturas pueden incluir el calentamiento o tandas anteriores. Usa el detalle de k6 para comparar esas apps.

## Medir solo lecturas y CPU por petición

El modo `--reads` calienta cada servidor cinco segundos y mide tres minutos de lecturas con cuatro clientes por app. Arranca primero Next.js y luego Konae con seis workers. Escribe `cpu.tsv` con los tiempos del Kernel y de los workers por lectura correcta. El [informe de CPU](cpu/README.md) compara los cambios de la ruta HTTP y calcula el presupuesto para 10.000 lecturas/s.

```sh
bash spikes/functions-performance/concurrency/k6/docker.sh "$(mktemp -d)" --reads
```

Con `--target-rps`, k6 programa una tasa fija de lecturas durante 30 segundos por servidor. Primero mide Next.js y luego Konae con dos workers por app. Cada servidor recibe cinco segundos de calentamiento. k6 preasigna 96 clientes por app para la fase de tasa fija. La tasa total debe ser un múltiplo positivo de seis. A 12.000 lecturas/s le corresponden 2000 a cada app.

```sh
bash spikes/functions-performance/concurrency/k6/docker.sh "$(mktemp -d)" --target-rps 12000
```

Para probar una cola más corta, usa `--target-admissions 4`. El límite cuenta las peticiones en ejecución y las que esperan dentro de cada app. `--target-instances` fija el número total de workers y `--target-threads` el de hilos de Tokio en el Kernel. `queue.json` guarda estos ajustes. Sin opciones, el ensayo usa ocho admisiones por app, doce workers y el número de hilos que elige Tokio.

```sh
BENCH_USAGE_BARRIER=1 bash spikes/functions-performance/concurrency/k6/docker.sh "$(mktemp -d)" \
  --target-rps 12000 --target-slots 2 --target-instances 12 --target-admissions 4
```

`queue.tsv` separa las lecturas correctas de los rechazos dentro de las últimas 5.000 filas de Usage por app. El p95 de cola toma el primer valor que cubre al menos el 95 % del grupo ordenado. La cola incluye desde la entrada en la Function HTTP hasta que el Kernel verifica el bundle. Para medir la latencia HTTP del bloque completo, usa `success_p95_ms` en `results.tsv`.

En este modo, `cpu.tsv` divide toda la CPU del Kernel y de los workers entre las lecturas correctas. Incluye la CPU que costó rechazar solicitudes. Las iteraciones que k6 omitió no llegaron al servidor. El resumen omite la medida de CPU si faltan lecturas válidas, si hubo filas incorrectas o si cambiaron los procesos durante una tanda fallida.

El resumen guarda los TSV antes de devolver un error si el servidor rechaza peticiones, devuelve filas incorrectas o k6 omite iteraciones. La columna `dropped` cuenta las iteraciones que k6 no pudo iniciar. También puedes usar `BENCH_MIMALLOC` con `--target-rps` para cambiar el asignador del Kernel.

El modo `--worker-counts` añade una tercera tanda de tres minutos con dos workers por app. El límite global sube de seis a doce procesos. El servidor conserva las mismas seis CPU y k6 mantiene los 24 clientes. El resumen comprueba el número de workers y que sus identificadores coincidan al inicio y al final de cada medición de CPU.

```sh
bash spikes/functions-performance/concurrency/k6/docker.sh "$(mktemp -d)" --worker-counts
```

Para añadir una cuarta tanda con doce workers y mimalloc solo en el Kernel, apunta `BENCH_MIMALLOC` al archivo de la biblioteca de Linux para la arquitectura del contenedor. Docker lo monta en modo de lectura. El script comprueba que el Kernel lo haya cargado antes de medir. La instalación de Konae conserva el asignador predeterminado.

```sh
out=$(mktemp -d)
docker run --rm debian:bookworm-slim sh -ec '
  apt-get update >&2
  apt-get install -y --no-install-recommends libmimalloc2.0 >&2
  cat /usr/lib/*/libmimalloc.so.2
' > "$out/libmimalloc.so.2"
BENCH_MIMALLOC="$out/libmimalloc.so.2" bash spikes/functions-performance/concurrency/k6/docker.sh "$out/results" --worker-counts
```

## Medir la espera de CPU de los workers

En Linux, `--reads`, `--worker-counts` y `--target-rps` guardan los contadores de cada hilo antes y después de la carga. Si el contenedor permite leer `schedstat` y los contadores de E/S, `linux.tsv` recoge la CPU, la espera para ejecutar y el número de turnos de los workers por lectura correcta. Las columnas `kernel_reads` y `kernel_writes` incluyen todas las llamadas de lectura y escritura del proceso del Kernel, incluidas las ajenas a las tuberías. En saturación, los contadores incluyen el trabajo de las solicitudes rechazadas.

`switches.tsv` separa los cambios de contexto voluntarios e involuntarios del Kernel y de los workers por lectura correcta. El banco lee `/proc/PID/task/TID/status` y compara solo los hilos con el mismo identificador y hora de inicio en ambos extremos. Las columnas `exited_threads` y `new_threads` indican cuántos quedaron fuera en cada extremo. Las tasas principales cubren los hilos estables. Para los que solo aparecen al final, `new_voluntary_per_ok` y `new_involuntary_per_ok` muestran sus contadores acumulados divididos por las lecturas correctas. Faltan los cambios de los hilos que terminan antes de la segunda muestra. El recuento incluye otras tareas del proceso. Un cambio voluntario puede deberse a una tubería, un bloqueo o una espera de trabajo.

Con `--pin-workers`, el banco ordena los procesos por PID tras el calentamiento y asigna sus hilos a las CPU 0 a 5 por turnos. El Kernel sigue usando las seis CPU. El banco verifica las máscaras al principio y al final y guarda el reparto en archivos `.pins`. Next.js y k6 mantienen sus afinidades habituales. Con `--target-slots 1` se puede probar la tasa fija con un worker por app en lugar de los dos habituales.

```sh
bash spikes/functions-performance/concurrency/k6/docker.sh /tmp/konae-pinned --worker-counts --pin-workers
bash spikes/functions-performance/concurrency/k6/docker.sh /tmp/konae-fixed --target-rps 12000 --target-slots 1 --pin-workers
```
