# Cuánto ahorra validar las filas desde 2 KiB

Al bajar de 8 a 2 KiB el umbral para validar filas en el worker de StarlingMonkey, una lectura de 20 filas de texto tardó un 3,3 % menos en la prueba directa. En HTTP, 48 comparaciones por ruta dieron un 2,1 % más de lecturas públicas por segundo y un 3,0 % más con sesión. La diferencia dependió del orden de ejecución.

## Qué cambia

En [la prueba anterior](mixtas.md), el worker empezó a validar filas con texto, enteros, booleanos y nulos. Las respuestas habituales de 20 filas quedaban por debajo del umbral. El worker reconstruía un árbol de valores en Rust y volvía a serializarlo para pasarlo a JavaScript.

El [decodificador](../../../kernel-rs/functions-executor/src/protocol.rs) aplica la misma validación desde 2.048 bytes de carga del mensaje, sin contar los cuatro bytes del prefijo de longitud. El tamaño incluye la identidad de la petición, la secuencia y el envoltorio de la operación. El cambio conserva el protocolo, los límites, la validación del resultado y el tratamiento de cancelaciones. Cada petición sigue usando un Store y una instancia de Wasmtime nuevos.

## Tiempo en el worker

Medimos el 16 de diciembre de 2026 en Docker con Linux arm64 y nueve CPU visibles. La referencia fue `411bb197`. Ambos workers usaron Rust 1.95.0, Wasmtime 48.0.11, el mismo componente nativo y una acción con respuesta fija. Comprobamos la identidad del proceso, el UID 10002, el límite de escritura de ficheros, el estado HTTP y el contenido de cada respuesta.

La prueba principal alternó dos procesos durante 72 rondas de 151 llamadas por versión. Tras el calentamiento, la mediana de los tiempos por bloque pasó de 354,2 a 344,6 µs. La versión de 2 KiB ganó 52 rondas. Calculamos los cambios comparando los resultados dentro de cada ronda y tomando la mediana de los porcentajes. Esa cifra puede diferir del cociente de las medianas de cada versión.

En otra serie con marcas de tiempo monotónicas, cada tamaño tuvo 2.424 muestras por versión. Los tiempos incluyen la instrumentación. La última columna agrupa la entrega de mensajes, las esperas, la lectura y la conversión del JSON. Incluye la entrega al hilo de ejecución, que puede esperar a que termine la limpieza de la instancia anterior.

| Filas | Umbral | Decodificar acción µs | Espera entre hilos tras la acción µs | Intercambio total µs |
| ---: | ---: | ---: | ---: | ---: |
| 10 | 8 KiB | 4,54 | 12,83 | 104,46 |
| 10 | 2 KiB | 4,42 | 13,00 | 105,56 |
| 20 | 8 KiB | 7,29 | 12,71 | 107,83 |
| 20 | 2 KiB | 2,71 | 12,71 | 103,38 |
| 40 | 8 KiB | 16,00 | 13,46 | 124,19 |
| 40 | 2 KiB | 4,83 | 12,85 | 110,00 |

### Qué pasa cuando hay que volver a decodificar

Alternamos 40 rondas de 71 llamadas por variante y tipo de respuesta. Los bytes de la tabla corresponden al JSON de las filas. Un cambio negativo indica menos tiempo.

| Respuesta | Bytes | Tiempo por llamada | Rondas ganadas |
| --- | ---: | ---: | ---: |
| 10 filas de texto | 1421 | +0,40 % | 18/40 |
| 20 filas de texto | 2841 | −2,94 % | 35/40 |
| 20 filas con id entero | 2651 | −2,68 % | 34/40 |
| 20 filas con id decimal | 2711 | +0,76 % | 10/40 |
| 40 filas con un decimal al final | 5674 | +1,47 % | 9/40 |
| 40 filas con un salto de línea al final | 5674 | +1,38 % | 8/40 |
| 120 filas cortas con id entero | 4451 | −10,97 % | 39/40 |
| 100 filas de texto | 14201 | +1,28 % | 10/40 |

El decimal y el salto de línea obligan a recorrer el mensaje con el decodificador habitual. Cuanto más tarde aparece el campo, más trabajo se repite. Las respuestas de 10 y 100 filas recorren la misma ruta en ambas versiones y dan una referencia de la variación de la prueba.

### Alternativas descartadas

El primer prototipo que pasaba la trama al hilo de JavaScript y validaba allí las filas ahorró un 6,3 % en 48 rondas. También aplazaba la lectura de errores de operación que el hilo receptor usa para interrumpir Wasmtime. Lo descartamos. Sus 129.600 peticiones HTTP con resultados correctos figuran como `discarded` y quedan fuera de la comparación final.

Una segunda versión limitó la entrega diferida a posibles respuestas de filas de 2 a 8 KiB. Ahorró un 5,0 % en 64 rondas frente al 4,0 % de cambiar solo el umbral. Exigía introducir un nuevo mensaje interno y aplazar la validación. Reutilizar la memoria del mensaje para el JSON dio un 3,6 % de ahorro. Conservamos el cambio de umbral por separado.

## HTTP frente a Next.js

Usamos una app, cuatro workers, ocho conexiones, 48 cuentas, Hono 4.13.19 con TrieRouter y SQLite en WAL. Next.js 16.4.6 corrió con Node 26 y `next start`. Reutilizamos el Kernel y el preparador de [la comparación anterior](cow.md). Los dos workers compartieron el componente nativo de cada arranque. Comprobamos las huellas SHA-256, el estado HTTP, las 20 filas de cada respuesta y el rechazo de la petición sin sesión en la ruta privada.

La tabla muestra lecturas por segundo y porcentajes emparejados. Cada tanda rotó los tres servidores durante 18 rondas de 1.200 lecturas por ruta y servidor. En la primera arrancamos primero el worker de 2 KiB y en la segunda el de 8 KiB.

| Ruta | Tanda | Konae 8 KiB | Konae 2 KiB | Next.js | Cambio de caudal | Konae a 2 KiB frente a Next.js |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pública | 1 | 5791,3 | 5837,7 | 5836,6 | +1,75 % | 100,53 % |
| Pública | 2 | 5626,3 | 5802,0 | 6182,7 | +3,52 % | 96,59 % |
| Con sesión | 1 | 5598,9 | 5590,7 | 5051,3 | +0,64 % | 106,21 % |
| Con sesión | 2 | 5366,6 | 5584,3 | 5318,2 | +4,84 % | 105,32 % |

En la segunda tanda, el p95 público de Konae subió de 2,10 a 2,32 ms frente a 3,01 ms de Next.js. Con sesión pasó de 2,15 a 2,19 ms frente a 3,09 ms. La mejora de caudal no garantizó una mejora de las latencias altas.

### Bloques cortos

Repetimos la comparación entre los dos workers de Konae en tres arranques independientes. Cada uno alternó 16 veces cuatro bloques de 192 peticiones por ruta, en orden ABBA y BAAB. Las 73.728 lecturas se suman a las 259.200 de las dos tandas finales.

| Ruta | Cambio de caudal | Rondas ganadas | Cambio de p95 | Cambio de CPU de los workers |
| --- | ---: | ---: | ---: | ---: |
| Pública | +2,13 % | 31/48 | −2,20 % | 0,00 % |
| Con sesión | +3,04 % | 32/48 | −2,39 % | −4,76 % |

Cuando el worker anterior abrió y cerró el bloque, el cambio de caudal fue de +7,21 % en público y +3,26 % con sesión. Con el nuevo en esas posiciones fue de −0,29 % y −0,53 %. La prueba directa muestra un ahorro al procesar las filas. El caudal HTTP depende también del orden y de la carga del equipo.

## Verificación

El cambio de `e6108973` pasó 42 pruebas de biblioteca, cuatro de respuestas JSON y ocho pruebas seleccionadas de StarlingMonkey en Linux. La prueba nueva compara las respuestas de 2.047, 2.048 y 2.049 bytes con el decodificador habitual. Las pruebas del worker cubren cancelación, límites y reutilización del proceso entre usuarios tras un fallo.

Se pueden consultar los [tiempos del worker](umbral-worker.tsv), la [traza en microsegundos](umbral-ipc.tsv), las [series HTTP](umbral-http.tsv) y los [bloques alternados](umbral-pares.tsv).
