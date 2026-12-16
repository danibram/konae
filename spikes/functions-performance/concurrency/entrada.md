# Entrada de invocaciones en StarlingMonkey sobre Linux

Con ocho conexiones y cuatro workers, la entrega directa de peticiones aumentó el caudal un 5,52 % en la ruta pública y un 3,65 % en la ruta con sesión. Ganó 35 y 37 de las 48 rondas por ruta en la prueba de bloques alternados. El p95 público bajó un 2,22 %. El de sesión subió un 0,43 %.

## Por qué aparecían otros 12 µs

La [prueba del canal de respuestas](canales.md) separó dos pasos. El worker ya leía las respuestas de las acciones en el hilo que ejecutaba JavaScript. Al empezar cada petición, otro hilo todavía leía y decodificaba la orden del Kernel y la enviaba al hilo de ejecución. En aquella prueba, este segundo paso duraba 12,92 µs. Incluía el tiempo que faltara para destruir la instancia anterior.

Separamos los dos costes con marcas de tiempo monotónicas a ambos lados de la entrega y de la destrucción de la instancia. Descartamos la primera traza porque imprimir cada muestra dejaba una pausa artificial entre llamadas. La [traza en memoria](entrada-trace.tsv) acumula las muestras de cada bloque antes de escribirlas. Excluye la primera llamada del bloque y las rondas de calentamiento.

| Lectura de 20 filas | Muestras | Entrega tras decodificar | Limpieza dentro de la espera | Espera con el hilo libre |
| --- | ---: | ---: | ---: | ---: |
| Sin pausa | 2400 | 9,04 µs | 8,46 µs | 0,17 µs |
| Pausa de 250 µs | 720 | 14,67 µs | 0,00 µs | 14,52 µs |

Sin pausa, la instancia anterior seguía en proceso de destrucción al enviar el 99,33 % de las órdenes. La mediana de la limpieza completa fue de 43,75 µs. Gran parte transcurrió mientras el Kernel recibía la respuesta y preparaba la siguiente petición. La espera activa durante 4, 12 o 24 µs empeoró el tiempo de la invocación un 1,83 %, un 0,62 % y un 1,99 % en 48 rondas de 101 llamadas por variante. La descartamos.

En [6000 lecturas HTTP](entrada-live.tsv), el envío entre hilos coincidió con la limpieza anterior en el 3,17 % de las lecturas públicas y el 4,13 % de las lecturas con sesión. Con el hilo libre, la entrega tardó 21,36 y 21,67 µs. Esto explica por qué las llamadas consecutivas a un solo worker predicen mal el resultado HTTP.

## Cómo recibe el worker una petición

El [supervisor](../../../kernel-rs/functions-executor/src/supervisor.rs) ofrece enviar las invocaciones por la tubería que ya lleva los resultados de acciones y los fragmentos binarios. El [worker](../../../kernel-rs/functions-runner-wasm/src/main.rs) confirma por separado cada opción. Si alguno de los dos binarios es anterior a este cambio, la entrada estándar sigue recibiendo las órdenes. Deno conserva su ruta. La versión de IPC sigue siendo 8.

Cuando ambos extremos aceptan, el hilo de Wasmtime lee y decodifica cada orden. Otro hilo escucha las cancelaciones en la entrada estándar y puede interrumpir Wasmtime aunque JavaScript entre en un bucle. Las dos tuberías pueden entregar mensajes en distinto orden. Como el supervisor admite una sola petición por worker, basta con guardar una cancelación anticipada. Solo se aplica si coinciden generación, número de petición y token. El worker comprueba la cancelación antes de crear la instancia.

El [lector](../../../kernel-rs/functions-runner-wasm/src/replies.rs) conserva los bytes de una trama incompleta. Si una respuesta antigua termina de llegar entre invocaciones, el worker la descarta. Mientras espera una acción, vuelve a comprobar el plazo y la cancelación tras cada espera de hasta 1 ms en `poll`. Cuando está ocioso, comprueba el cierre del canal de control cada segundo. Los datos disponibles lo despiertan de inmediato. Cada petición sigue creando su propio Store y su propia instancia. El cambio no abre descriptores adicionales.

## Traza desde el Kernel

En una compilación aparte, el Kernel añadió una marca temporal al preparar cada orden, antes de serializarla. El worker la retiró antes de invocar JavaScript. La [traza del prototipo](entrada-route.tsv) incluye 4800 lecturas por ruta y versión. La entrada termina cuando el hilo de ejecución obtiene la orden. La entrega mide solo el tramo que empieza al terminar la decodificación. La última columna incluye la creación de la instancia y termina antes de invocar el código de la app.

| Ruta | Versión | Entrega | Entrada | p95 de entrada | Hasta invocar JavaScript |
| --- | --- | ---: | ---: | ---: | ---: |
| Pública | Anterior | 22,71 µs | 60,88 µs | 221,75 µs | 82,06 µs |
| Pública | Directa | 0,33 µs | 32,44 µs | 102,63 µs | 44,44 µs |
| Con sesión | Anterior | 23,31 µs | 62,79 µs | 238,58 µs | 85,33 µs |
| Con sesión | Directa | 0,33 µs | 33,02 µs | 106,08 µs | 45,50 µs |

Los intervalos incluyen las esperas del sistema operativo. Las medianas de los tramos no se suman. El trabajo anterior a la decodificación aún ocupa unos 27 µs en el prototipo. Incluye la preparación de la orden, la escritura en la tubería, el despertar del worker y la lectura de la trama.

## Pruebas sin instrumentación

Usamos Docker en Linux arm64 el 16 de diciembre de 2026 con nueve CPU visibles. Comparamos el worker de `261d5ba9` con el prototipo y después con el cambio integrado en `b0f778dc`. Cada tanda usó el mismo Kernel, preparador y componente nativo para las dos versiones de Konae. Verificamos las huellas SHA-256 y el UID 10002 de los workers. El motor fue StarlingMonkey en Wasmtime 48.0.11, compilado con Rust 1.95.0.

En la [prueba directa](entrada-worker.tsv), un supervisor respondió a la acción con 20 filas en memoria. Comprobamos la respuesta completa y que cada worker mantuviera su PID. Cada tanda alternó 72 rondas de 151 invocaciones por versión tras dos rondas de calentamiento.

| Tanda | Anterior µs | Nuevo µs | Cambio de tiempo | Rondas ganadas |
| --- | ---: | ---: | ---: | ---: |
| Prototipo | 318,81 | 314,52 | −1,86 % | 48/72 |
| Integrada | 294,56 | 288,35 | −2,35 % | 63/72 |

## HTTP frente a Next.js

Usamos una app con cuatro workers, ocho conexiones, 48 cuentas, Hono 4.13.19 con TrieRouter y SQLite en WAL. Next.js 16.4.6 corrió con Node 26 y `next start`. El cliente verificó el estado, las 20 filas de cada respuesta y el rechazo de las lecturas privadas sin sesión.

En cada tanda, [rotamos tres servidores](entrada-http.tsv) durante 18 rondas de 1200 peticiones por ruta y servidor. Arrancamos el prototipo antes que la referencia e invertimos el orden en la prueba integrada. Mostramos la mediana de peticiones por segundo y el p95 de todas las latencias individuales en milisegundos. Para los porcentajes calculamos el cociente en cada ronda y luego tomamos la mediana. Esos valores pueden diferir del cociente de las medianas de cada servidor.

La primera ejecución integrada recibió un 429 en la última ronda después de 17 rondas completas. Dejamos fuera la tanda entera. La repetimos con un segundo de pausa entre rondas, fuera del intervalo medido, sin tocar las cuotas. El Kernel permite 120 acciones por usuario cada diez segundos y repone 12 por segundo. Cada ronda usa 26 por usuario y servidor, incluido el calentamiento. Durante la preparación de una serie de bloques cortos, el alta de una cuenta sintética devolvió un 500. No pudimos determinar la causa. Repetimos ese arranque antes de medir.

| Tanda | Ruta | Anterior | Nuevo | Next.js | Cambio de caudal | Nuevo / Next.js | p95 anterior | p95 nuevo | p95 Next.js |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Prototipo | Pública | 4134 | 4687 | 4861 | +10,20 % | 97,97 % | 4,04 | 3,14 | 4,45 |
| Prototipo | Con sesión | 3834 | 4091 | 4324 | +4,60 % | 101,59 % | 4,26 | 3,65 | 4,00 |
| Integrada | Pública | 6286 | 6702 | 5815 | +7,05 % | 113,09 % | 1,76 | 1,71 | 2,62 |
| Integrada | Con sesión | 6059 | 6307 | 5639 | +5,59 % | 114,13 % | 1,80 | 1,91 | 2,71 |

## Bloques alternados

En cada tanda hicimos tres arranques independientes con las dos versiones de Konae. En cada arranque alternamos 16 rondas de cuatro bloques de 192 peticiones por ruta en orden ABBA y BAAB. Agrupamos los dos bloques de cada versión dentro de la ronda. Las [48 comparaciones por ruta](entrada-pairs.tsv) miden el cambio de caudal, p95 y tiempo de CPU de los workers. Los contadores de CPU tienen poca resolución en bloques cortos.

| Tanda | Ruta | Rondas ganadas | Caudal | p95 | CPU de workers |
| --- | --- | ---: | ---: | ---: | ---: |
| Prototipo | Pública | 34/48 | +7,13 % | −9,82 % | 0,00 % |
| Prototipo | Con sesión | 32/48 | +7,46 % | −5,56 % | 0,00 % |
| Integrada | Pública | 35/48 | +5,52 % | −2,22 % | 0,00 % |
| Integrada | Con sesión | 37/48 | +3,65 % | +0,43 % | +5,32 % |

Las dos tandas suman 406.656 lecturas HTTP sin instrumentar. Cada una incluye 129.600 lecturas con Next.js y 73.728 en bloques alternados. Las trazas, el calentamiento y las comprobaciones sin sesión quedan fuera de ese total.

En las tres series integradas, el cambio de caudal público fue del +0,90 %, +8,43 % y +4,88 %. Con sesión fue del +2,60 %, +4,88 % y +3,24 %. Si la referencia abría y cerraba la ronda, el cambio mediano era del +9,67 % en público y +5,04 % con sesión. Con el nuevo worker en esas posiciones se reducía al +0,46 % y +1,70 %. Los porcentajes de la tabla usan los tiempos del TSV redondeados a la milésima de milisegundo.

El caudal creció en las dos rutas, con más variación en público. El p95 con sesión subió de 1,80 a 1,91 ms en la comparación integrada de tres servidores. En esa tanda, incluso la referencia anterior superó a Next.js. En el piloto, el prototipo quedó cerca de Next.js. El cambio entre tandas fue mayor que la diferencia entre workers. Estas mediciones no establecen una ventaja general frente a Next.js ni un ahorro de CPU.

## Cancelación y aislamiento

En la versión integrada pasaron 47 pruebas del ejecutor, seis del binario de StarlingMonkey y 13 casos de integración seleccionados. Entre ellos están la restauración de páginas dispersas y densas después de un error, un bucle infinito, recursos binarios, una subida de 100 MB, las respuestas de acciones asíncronas y la alternancia de Functions. Deno pasó 20 pruebas. Una requiere delegación estricta de cgroups y quedó sin ejecutar.

Un supervisor de prueba inyectó 440 cancelaciones. En cada caso, el mismo proceso atendió a continuación a otro usuario.

- En 240 llamadas cortó la respuesta de una acción en 12 posiciones. Tras recibir la confirmación de cancelación, completó los fragmentos pendientes y verificó los datos de la siguiente llamada. La confirmación tardó 1,07 ms de mediana, 1,53 ms en el p95 y 3,27 ms como máximo.
- En 100 llamadas envió la cancelación antes de la orden. También envió una cancelación antigua y otra con un token erróneo durante la siguiente acción. La petición correcta terminó con éxito.
- En otras 100 llamadas cortó la orden en diez posiciones y la completó después de cancelar. La siguiente petición incluyó una cabecera de 12 KiB y devolvió las filas esperadas.

El supervisor de producción retira al worker si la escritura falla a mitad de trama. La inyección de fragmentos comprueba qué sucede si los bytes terminan de llegar. El worker rechazó con `worker_protocol_error` el cierre de la tubería durante una acción, una trama malformada y respuestas con token, generación o número de petición futura incorrectos. El supervisor anterior ejecutó el nuevo worker y el nuevo supervisor ejecutó el anterior.
