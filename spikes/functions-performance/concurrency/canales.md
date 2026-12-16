# Canal de respuestas para las Functions en Linux

El worker de StarlingMonkey tardó un 4,3 % menos en atender una lectura de 20 filas con una acción simulada. Ganó 65 de 72 rondas. En la prueba HTTP con Next.js, la diferencia emparejada frente al worker anterior fue de +1,5 % en público y +1,6 % con sesión. La mejora dentro del worker fue mayor que la del recorrido HTTP completo.

## Qué viaja por cada tubería

El [supervisor](../../../kernel-rs/functions-executor/src/supervisor.rs) ofrece una segunda tubería a los workers de componentes preparados en Linux. El worker hereda el extremo de lectura en modo no bloqueante. Confirma la recepción en el mensaje de arranque. Si cualquiera de los dos extremos es anterior al cambio, ambos siguen usando el canal compartido de IPC 8.

Las invocaciones y las cancelaciones siguen llegando por la entrada estándar. El hilo receptor puede interrumpir Wasmtime aunque la Function entre en un bucle. Las respuestas a las acciones y los fragmentos binarios viajan por la tubería nueva. El hilo que ejecuta JavaScript [lee esas respuestas](../../../kernel-rs/functions-runner-wasm/src/replies.rs) sin esperar a que el otro hilo se las reenvíe. El coste fijo es un descriptor adicional por worker en el Kernel y otro en el proceso del worker.

Al esperar datos, el hilo de ejecución comprueba la cancelación y el plazo entre intentos de lectura. Cada espera en `poll` tiene un límite de 1 ms. El sistema puede tardar más en reanudar el hilo. El lector conserva los bytes de una respuesta parcial. El puente descarta las respuestas de peticiones anteriores y comprueba la identidad y la secuencia antes de entregar los datos. Cada petición sigue usando un Store y una instancia nuevos.

## Prueba directa y traza

Comparamos `3f898ed4` con el prototipo y después con el cambio integrado en `d6023518`. Usamos Docker sobre Linux arm64 el 16 de diciembre de 2026 con nueve CPU visibles, Wasmtime 48.0.11 y Rust 1.95.0 para el runner. Todos los workers directos ejecutaron el mismo componente nativo y usaron el UID 10002 con el límite de escritura de ficheros a cero. La prueba comprobó la respuesta completa y que cada proceso mantuviera su PID.

Cada tanda alternó 72 rondas de 151 invocaciones por versión tras dos rondas de calentamiento. Los tiempos son medianas de los bloques. Calculamos los porcentajes dentro de cada ronda y luego tomamos su mediana. Por eso un porcentaje puede diferir del cociente de las medianas de las dos versiones.

| Tanda | Anterior µs | Nuevo µs | Cambio de tiempo | Rondas ganadas |
| --- | ---: | ---: | ---: | ---: |
| Prototipo | 338,90 | 312,27 | −6,66 % | 66/72 |
| Integrada | 321,15 | 305,00 | −4,33 % | 65/72 |

En una compilación aparte añadimos marcas de tiempo monotónicas a 2.424 invocaciones por tamaño y versión. El intervalo entre terminar de decodificar la respuesta de la acción y devolverla al código que la espera incluía el salto entre hilos. En la nueva versión solo queda el trabajo local, incluida la comprobación de identidad. La instrumentación añade una cabecera y no se usa en las mediciones de caudal.

| Filas | Entrega anterior µs | Entrega directa µs | Intercambio total anterior µs | Intercambio total nuevo µs |
| ---: | ---: | ---: | ---: | ---: |
| 10 | 13,33 | 0,38 | 111,21 | 97,52 |
| 20 | 13,08 | 0,46 | 109,50 | 95,38 |
| 40 | 13,06 | 0,46 | 114,29 | 100,38 |

El intercambio total incluye la lectura y escritura de mensajes, la conversión de JSON y las esperas. Al empezar una petición de 20 filas, la entrega del comando al hilo de ejecución todavía tarda 12,92 µs. La [prueba de entrada de invocaciones](entrada.md) separa la limpieza de la instancia anterior de la espera entre hilos y mide el cambio posterior en la entrega de las órdenes.

## HTTP frente a Next.js

Usamos cuatro workers en una app, ocho conexiones, 48 cuentas, Hono 4.13.19 con TrieRouter y SQLite en WAL. Next.js 16.4.6 corrió con Node 26 y `next start`. En cada arranque, las dos versiones de Konae usaron el mismo Kernel, preparador y componente nativo. Verificamos las huellas SHA-256, el estado, las 20 filas de cada respuesta y el rechazo de la petición privada sin sesión.

En cada tanda rotamos tres servidores durante 18 rondas de 1.200 lecturas por ruta y servidor. El prototipo se inició después de la referencia. La versión integrada se inició antes. Los caudales son lecturas por segundo y el p95 agrupa las latencias individuales. Las dos tandas suman 259.200 lecturas.

| Tanda | Ruta | Anterior | Nuevo | Next.js | Cambio de caudal | Nuevo frente a Next.js |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Prototipo | Pública | 5472 | 5039 | 5699 | +3,87 % | 93,98 % |
| Prototipo | Con sesión | 4600 | 4750 | 5329 | +5,63 % | 101,08 % |
| Integrada | Pública | 5737 | 5662 | 5499 | +1,54 % | 98,17 % |
| Integrada | Con sesión | 5418 | 5673 | 4797 | +1,61 % | 111,38 % |

En la versión integrada el p95 público pasó de 2,36 a 2,08 ms y el de sesión subió de 2,28 a 2,39 ms. Next.js registró 3,08 y 3,41 ms. El caudal público de Konae quedó cerca del de Next.js en esta máquina. La variación entre arranques impide generalizar ese resultado.

Repetimos solo con los dos workers de Konae en tres arranques independientes. Cada uno alternó 16 veces cuatro bloques de 192 peticiones por ruta, en orden ABBA y BAAB. Estas 73.728 lecturas dan un total de 332.928 con el piloto y 203.328 sin él.

| Ruta | Rondas ganadas | Cambio de caudal | Cambio de p95 | Cambio de CPU de los workers |
| --- | ---: | ---: | ---: | ---: |
| Pública | 34/48 | +2,83 % | −2,13 % | 0,00 % |
| Con sesión | 34/48 | +3,90 % | −2,24 % | 0,00 % |

Cuando el worker anterior abrió y cerró los bloques, el caudal subió un 9,43 % en público y un 4,58 % con sesión. Con el nuevo en esas posiciones, las diferencias se redujeron al 0,70 % y al 2,15 %.

## Cancelación y compatibilidad

Un supervisor de prueba dejó incompleta la respuesta de una acción en 12 posiciones, desde cero bytes hasta el último byte pendiente. Envió la cancelación por la entrada estándar, esperó la confirmación y completó los fragmentos pendientes después. A continuación llamó a la misma Function con otro usuario. En las 240 repeticiones por versión, la siguiente petición devolvió los datos correctos en el mismo proceso. La prueba inyectó los fragmentos directamente. En producción, el supervisor retira al worker si la escritura falla a mitad de trama.

En la versión integrada, la mediana desde el envío de la cancelación hasta la respuesta fue de 0,64 ms. El p95 fue de 1,44 ms y el máximo de 4,40 ms. Había compilaciones en curso. El worker rechazó con `worker_protocol_error` el cierre de la tubería, una trama malformada y mensajes con token, generación o petición futura incorrectos.

Pasaron 47 pruebas del ejecutor, cuatro del binario de StarlingMonkey y 11 casos de integración seleccionados. Incluyen un bucle infinito, la cancelación durante una acción, recursos binarios, una subida de 100 MB y la restauración del estado tras un error. El supervisor anterior ejecutó el nuevo worker y el nuevo supervisor ejecutó el anterior. Pasaron 20 pruebas de Deno. Una prueba que requiere delegación estricta de cgroups quedó sin ejecutar.

Datos de [invocaciones directas](canales-worker.tsv), [tiempos por fase en microsegundos](canales-ipc.tsv), [HTTP](canales-http.tsv) y [bloques alternados](canales-pares.tsv).
