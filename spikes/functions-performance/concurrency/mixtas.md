# Lecturas de Functions con enteros y texto

En Docker sobre Linux arm64, Konae atendió un 8,7 % más de lecturas públicas y un 10,6 % más de lecturas con sesión al devolver 200 filas con un identificador entero y un campo de texto. La mitad central de las comparaciones quedó entre +4,0 % y +14,1 % en público y entre +3,1 % y +20,5 % con sesión. Usamos las 48 comparaciones por ruta con bloques cortos alternados para estimar la mejora.

## Qué cambia en el worker

En [la primera prueba de filas](filas.md), una respuesta mixta grande tardó un 2,6 % más. El worker comprobaba si todo era texto y al encontrar el primer entero volvía a empezar. Construía un árbol de valores en Rust, lo enviaba al hilo de ejecución y lo serializaba para que JavaScript lo leyera.

El worker de StarlingMonkey puede pasar el JSON validado de una acción a JavaScript si cada campo es texto sin escapes, un entero que Serde lee como `i64` o `u64`, un booleano o `null`. Exige claves únicas y ordenadas. Los decimales, los exponentes, `-0`, los enteros fuera de rango y los valores anidados siguen el recorrido anterior. Conservar ese recorrido evita cambiar el redondeo de los números. El cambio conserva el límite de 8 KiB para intentar esta vía. Bajar el límite a 1 KiB dio resultados dispares en la prueba exploratoria de 20 filas.

El worker comprueba la identidad de la petición y la secuencia de la operación. Solo admite el mensaje interno con JSON después de validar la respuesta satisfactoria de la acción. Los errores y las cancelaciones siguen su recorrido habitual. Cada petición crea un Store y una instancia de Wasmtime. El runner de deno_core conserva el decodificador habitual.

## Cómo se midió

El 16 de diciembre de 2026 comparamos la referencia `f1b95408` con el cambio del decodificador de `5b3543e2`. Los dos workers usaron Rust 1.95.0, Wasmtime 48.0.11 y la misma imagen nativa del componente dentro de cada prueba. Comprobamos los hashes del Kernel, preparador, workers y componente. Reutilizamos el Kernel de comparación de [la prueba de copia en escritura](cow.md). El equipo tenía nueve CPU visibles.

Medimos una app con cuatro workers, ocho conexiones, 48 cuentas y SQLite en WAL. Los tres servidores usaron Hono 4.13.19 con TrieRouter. Next.js 16.4.6 corrió con Node 26 y `next start`. Para las 200 filas, ambas consultas convirtieron el sufijo del identificador en entero en SQLite y ordenaron por el identificador original. El cliente comprobó el estado, el contenido de cada fila y el rechazo de la petición sin sesión en la ruta privada.

Los porcentajes comparan los dos resultados dentro de cada ronda y luego toman la mediana. Por eso pueden diferir del cociente de los caudales que figuran en las tablas.

### 200 filas mixtas frente a Next.js

La primera tanda rotó tres servidores en 18 rondas con 600 lecturas por ruta y servidor. El p95 agrupa las latencias individuales. El caudal es la mediana de las rondas.

| Ruta | Servidor | Lecturas/s | p95 ms | p99 ms |
| --- | --- | ---: | ---: | ---: |
| Pública | Konae anterior | 2799 | 5,32 | 8,93 |
| Pública | Konae nuevo | 3373 | 4,22 | 7,00 |
| Pública | Next.js | 3297 | 4,72 | 6,96 |
| Con sesión | Konae anterior | 2718 | 4,88 | 7,29 |
| Con sesión | Konae nuevo | 3354 | 3,94 | 5,93 |
| Con sesión | Next.js | 2677 | 5,58 | 9,04 |

En estas 64.800 lecturas, el nuevo worker obtuvo el 105,5 % del caudal de Next.js en público y el 123,4 % con sesión. Frente al anterior ganó un 17,9 % y un 18,1 %. La ventaja frente a la versión anterior se redujo al acortar los bloques.

Repetimos solo con Konae en tres arranques independientes. Cada uno alternó 16 veces cuatro bloques de 192 peticiones por ruta, en orden ABBA y BAAB. Las 73.728 lecturas adicionales dieron estos cambios emparejados. La CPU suma el tiempo de los cuatro workers por petición y excluye el Kernel.

| Ruta | Rondas ganadas | Lecturas/s | p95 | CPU |
| --- | ---: | ---: | ---: | ---: |
| Pública | 39/48 | +8,65 % | −7,05 % | −13,84 % |
| Con sesión | 42/48 | +10,63 % | −9,47 % | −16,84 % |

### Control con 20 filas de texto

El control conserva la consulta habitual, con identificador de texto y 96 caracteres de relleno. La respuesta queda por debajo de 8 KiB. Hicimos dos tandas de 129.600 peticiones, con 18 rondas de 1.200 lecturas por servidor y ruta. En la segunda arrancamos primero el worker nuevo.

| Ruta | Tanda | Anterior/s | Nuevo/s | Next.js/s | Cambio emparejado | Nuevo frente a Next.js |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pública | 1 | 4978 | 4456 | 4894 | −7,47 % | 87,30 % |
| Pública | 2 | 4237 | 4611 | 5017 | +2,41 % | 93,42 % |
| Con sesión | 1 | 4494 | 3786 | 4356 | −5,11 % | 90,48 % |
| Con sesión | 2 | 4720 | 4499 | 4464 | −1,52 % | 99,65 % |

En otros tres arranques repetimos las 73.728 lecturas por bloques de cuatro con 20 filas. La mediana del cambio fue de −0,30 % en público y +1,90 % con sesión. Las rondas centrales abarcaron de −7,87 % a +9,97 % y de −4,35 % a +11,04 %, respectivamente. El nuevo worker ganó 23 de 48 comparaciones públicas y 28 de 48 con sesión. No observamos una diferencia estable para la consulta pequeña.

Las dos pruebas de 200 filas sumaron 138.528 lecturas. Las tres de 20 filas sumaron 332.928. Las 471.456 respuestas medidas pasaron las comprobaciones del cliente. El recuento excluye calentamientos y comprobaciones de acceso.

## Dentro del worker

La prueba directa usó una acción simulada que devolvía filas fijas y verificó cada respuesta completa. Alternó los dos procesos en 36 rondas de 51 invocaciones por tamaño y tipo, tras dos rondas de calentamiento. Las filas de 20 y 200 llevaban 96 caracteres de relleno. Las de 1.000 llevaban 16.

| Tipo de id | Filas | Antes µs | Después µs | Ahorro emparejado | Rondas ganadas |
| --- | ---: | ---: | ---: | ---: | ---: |
| Entero | 20 | 341,5 | 343,2 | −0,5 % | 15/36 |
| Entero | 200 | 597,5 | 507,7 | 16,0 % | 36/36 |
| Entero | 1.000 | 1454,4 | 994,9 | 35,0 % | 36/36 |
| Texto | 1.000 | 949,3 | 960,8 | −0,5 % | 16/36 |
| Decimal | 1.000 | 1614,0 | 1625,0 | −2,7 % | 17/36 |

En otra compilación añadimos marcas de tiempo monotónicas. Con 20 filas de texto, la mediana de 1.010 llamadas fue de 390 µs. De ellos, 109 µs correspondieron a la entrega de mensajes, incluidas las esperas, la lectura y la conversión del JSON. El paso al hilo de ejecución antes de invocar la Function puede incluir el final de la limpieza de la instancia anterior. La medición también incluye una cabecera adicional con las marcas de tiempo. No cabe atribuir esos 109 µs íntegros al coste de las tuberías.

Con identificadores enteros, repetimos la traza con ambos workers y 1.296 muestras por tamaño y versión. La mediana de la decodificación de la respuesta de la acción bajó de 61,1 a 15,5 µs con 200 filas y de 360,2 a 55,8 µs con 1.000. El tramo entre recibir la respuesta en el hilo de ejecución y terminar la invocación incluye la entrega a JavaScript y la construcción de la respuesta HTTP. Bajó de 265,3 a 229,1 µs y de 649,3 a 469,8 µs. Con 20 filas, la espera entre hilos al recibir la respuesta se mantuvo en 13 µs.

## Verificación

En Docker pasaron las 42 pruebas de la biblioteca del ejecutor, las tres de respuestas JSON y ocho pruebas seleccionadas de StarlingMonkey. Cubren los extremos de los enteros, redondeo, duplicados, mensajes malformados, límites, cancelación y restauración después de un error. En la prueba de acciones asíncronas, el mismo proceso recibió a distintos usuarios y pasó filas de más de 8 KiB con texto, enteros, booleanos y nulos de la primera acción a la segunda. Tras el fallo del segundo usuario, el tercero recibió sus propios datos y el estado inicial de JavaScript.

Los datos incluyen [HTTP](mixtas-http.tsv), [bloques alternados](mixtas-pares.tsv), [invocaciones directas](mixtas-worker.tsv) y [tiempos por fase en microsegundos](mixtas-ipc.tsv).
