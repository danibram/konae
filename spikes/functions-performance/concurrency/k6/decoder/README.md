# Cuánto ahorra el worker al validar UTF-8 una vez

El [decodificador experimental](https://github.com/danibram/konae/commit/84033b08501ceb338fc8dbfcd32fad9c42d9feec) ahorró menos de 0,2 µs para 20 filas ASCII en la prueba aislada. El ahorro con 20 filas de texto acentuado fue de unos 1,2 µs. Con seis apps y k6, la candidata perdió caudal en 11 de 16 parejas. La PR mantiene el decodificador original, una prueba de rechazo de UTF-8 inválido y la medición de CPU por lectura correcta a ritmo fijo.

Con la versión final, Konae completó 6.868 lecturas/s y Next.js 10.902 durante 90 segundos sin errores. A ritmo fijo de 12.000/s, Konae completó 5.537 lecturas/s y rechazó el 52,5 % de las solicitudes recibidas. Next.js completó 10.006 lecturas/s y k6 omitió 59.392 iteraciones.

En la [prueba final con 24 clientes](verified/cpu.tsv) el worker consumió 568,3 µs de CPU por lectura y el Kernel 243,2 µs. Suman 811,5 µs. Seis CPU completamente ocupadas permiten gastar 500 µs por lectura a 12.000/s.

## Qué cambió al alternar ambos workers

Dos Kernels con copias independientes de las bases recibieron tráfico por turnos. Cada grupo usó doce workers, con UID 10002 o 10003 para respetar el límite de 64 hilos por usuario. El banco verificó la ruta del ejecutable, UID, GID, límite de procesos y límite de escritura cero en cada bloque. Tras cinco segundos de calentamiento por grupo, alternamos bloques de cuatro segundos con 24 clientes. Después de ocho parejas intercambiamos los UID y el orden de arranque.

Las [16 parejas](http.tsv) sumaron 841.151 lecturas correctas. Comparamos los dos bloques de la misma ronda y luego tomamos la mediana de esos cambios relativos. Las medianas de cada versión pueden proceder de rondas distintas.

| Medida | Referencia | Con el cambio | Cambio por pareja | Parejas favorables |
| --- | ---: | ---: | ---: | ---: |
| CPU de workers en µs | 573,32 | 572,29 | 1,34 % | 7 de 16 |
| CPU del Kernel en µs | 239,56 | 241,88 | 2,07 % | 7 de 16 |
| Lecturas/s | 6.708,80 | 6.793,35 | -2,93 % | 5 de 16 |
| p95 en ms | 6,80 | 6,72 | 2,70 % | 5 de 16 |

El caudal bajó un 1,58 % de mediana en la primera serie y un 4,29 % al invertir los grupos. La CPU del worker cambió un −0,03 % y un +3,11 % respectivamente. La carga varió entre bloques, así que estas diferencias no demuestran que la validación causara la caída. No vimos una mejora HTTP repetible y [restauramos el decodificador anterior](https://github.com/danibram/konae/commit/fabeb35c057b27a3e2cc584eb4b4702ace85eb2b).

## Comparación con Next.js

En estas tandas usamos el runner de la [referencia](https://github.com/danibram/konae/commit/715728c87eda8e1f2448a43a510ea56d59e86117), luego la candidata y finalmente el original tras retirar el cambio. Mantuvimos Next.js, el Kernel, el preparador y las bases de datos. En las pruebas de 90 segundos medimos Next.js antes que Konae. A ritmo fijo también invertimos el orden para que Konae recibiese la carga primero.

## 24 clientes durante 90 segundos

| Tanda | Servidor | Correctas/s | HTTP 503 | Sin iniciar | p95 correctas en ms | Worker en µs | Kernel en µs |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Referencia | Next.js | 3.215,3 | 0 | 0 | 19,87 | N/A | N/A |
| Referencia | Konae | 3.654,1 | 0 | 0 | 14,74 | 941,6 | 420,2 |
| Candidata | Next.js | 9.673,7 | 0 | 0 | 7,00 | N/A | N/A |
| Candidata | Konae | 7.162,6 | 0 | 0 | 6,33 | 548,5 | 233,1 |
| Versión final | Next.js | 10.901,5 | 0 | 0 | 6,19 | N/A | N/A |
| Versión final | Konae | 6.867,6 | 0 | 0 | 6,52 | 568,3 | 243,2 |

Las pruebas de [referencia](sustained/results.tsv), [candidata](second/results.tsv) y [versión final](verified/results.tsv) usaron el mismo Kernel. Las columnas de CPU de Konae dividen el tiempo de proceso entre las lecturas correctas de la [primera tanda](sustained/cpu.tsv), la [segunda](second/cpu.tsv) y la [última](verified/cpu.tsv).

## 12.000 lecturas/s durante 30 segundos

| Tanda | Servidor | Correctas/s | HTTP 503 | Sin iniciar | p95 correctas en ms | Worker en µs | Kernel en µs |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Referencia | Next.js | 4.743,1 | 0 | 217.264 | 254,97 | N/A | N/A |
| Referencia | Konae | 1.879,6 | 226.595 | 76.847 | 121,32 | 1.239,6 | 1.072,4 |
| Candidata | Next.js | 8.394,0 | 0 | 106.229 | 128,10 | N/A | N/A |
| Candidata | Konae | 4.049,7 | 216.353 | 22.112 | 55,13 | 780,3 | 489,8 |
| Candidata, orden inverso | Konae | 5.509,0 | 182.048 | 12.604 | 44,05 | 635,0 | 356,6 |
| Candidata, orden inverso | Next.js | 9.926,5 | 0 | 61.668 | 101,96 | N/A | N/A |
| Versión final | Konae | 5.537,1 | 183.404 | 10.401 | 41,87 | 633,3 | 358,1 |
| Versión final | Next.js | 10.006,4 | 0 | 59.392 | 97,14 | N/A | N/A |

Los resultados de [referencia](fixed/results.tsv), [candidata](repeat/results.tsv), [orden inverso](post/results.tsv) y [versión final](final/results.tsv) separan los rechazos HTTP de las iteraciones que k6 no pudo iniciar. Las columnas de CPU incluyen el coste de los rechazos en la [primera](fixed/cpu.tsv), [segunda](repeat/cpu.tsv), [tercera](post/cpu.tsv) y [última](final/cpu.tsv) tanda.

En la primera prueba de la candidata a ritmo fijo, el Kernel rechazó el 64,0 % de las peticiones que llegaron. Los percentiles de la tabla solo cuentan lecturas correctas. Ninguna respuesta con estado 200 devolvió filas incorrectas.

El control de Next.js pasó de 4743 a 8394 lecturas/s a ritmo fijo con el mismo código. En la primera tanda con 24 clientes, el propio Kernel osciló entre 2332 y 5234 lecturas/s en [ventanas de 30 segundos](sustained/details.tsv). Esta variación impide atribuir al decodificador las diferencias entre tandas largas.

En los [90 segundos con la candidata](second/details.tsv), Konae pasó de 6794 lecturas/s en los primeros 30 segundos a 7496 en los últimos 30. Next.js pasó de 6848 a 13.099 lecturas/s durante su tanda.

## Cuánto cuesta decodificar una respuesta de la acción

Para respuestas de al menos 2048 bytes con filas sencillas, el worker lee las cadenas JSON desde un vector de bytes y después comprueba el UTF-8 del mensaje completo antes de reenviarlo. La candidata validaba primero el mensaje y pasaba ese texto a Serde. Ambas versiones conservan las comprobaciones del tipo de mensaje, la capacidad, la secuencia, las claves y los valores. Si la respuesta no cumple las condiciones, el worker usa el decodificador general.

En [dos series de 60 rondas](decode.tsv), cada variante procesó 600 mensajes por bloque después de seis rondas de calentamiento. Alternamos el orden en una CPU de Linux. La columna `median_delta_pct` calcula la mediana de los cambios relativos respecto al control de la misma ronda. La variante 1 valida el texto una vez. La variante 2 busca además una barra invertida en todo el mensaje para enviar directamente al decodificador general las cadenas con escapes.

| Contenido del mensaje | Bytes | Tiempo del control en ns | Tiempo con la variante 1 en ns | Cambio por ronda |
| --- | ---: | ---: | ---: | ---: |
| 20 filas ASCII | 3047 | 2154 y 1925 | 1985 y 1834 | −6,81 % y −5,60 % |
| 20 filas con texto acentuado | 3047 | 4109 y 4022 | 2932 y 2864 | −27,82 % y −28,30 % |
| 120 filas cortas | 5727 | 8107 y 7507 | 7741 y 7166 | −4,48 % y −4,41 % |
| Dos filas anchas | 16.683 | 2800 y 2804 | 2419 y 2391 | −14,36 % y −14,45 % |
| Un salto de línea por fila | 3067 | 8398 y 8324 | 8525 y 8267 | +0,81 % y +0,46 % |
| 96 saltos de línea por fila | 4967 | 18.279 y 17.224 | 18.319 y 17.363 | +0,38 % y +0,33 % |

Probamos la variante 1 con k6. La búsqueda adicional ahorró tiempo con escapes pero añadió entre un 12 % y un 13 % con dos filas anchas. Con las 20 filas ASCII, el ahorro de la variante elegida fue inferior a 0,2 µs por mensaje. Esta prueba solo mide la decodificación del mensaje del Kernel. Excluye la espera del SQL, el transporte y la ejecución de JavaScript.

## Dónde consume CPU el worker

En una tanda aparte, la [sonda del ciclo](profile/phases.tsv) recogió 127.707 muestras completas en 25 segundos. El hilo consumió de media 291,8 µs entre la entrada en Wasmtime y la primera acción, 25,4 µs en el intercambio con el Kernel y 205,2 µs desde la respuesta de la acción hasta el primer bloque HTTP. Crear el Store e instanciar el componente sumó 28,2 µs. Destruir la instancia costó 92,8 µs.

La sonda lee el reloj de CPU del hilo. Excluye la espera del SQL mientras Linux deja el hilo sin ejecutar. Destruye la instancia antes de enviar la respuesta para poder incluir su duración. El runner de producción responde antes de destruirla. Los [contadores del proceso](profile/cpu.tsv) dieron 726,1 µs por lectura durante esta tanda. Los 458,7 µs del [ensayo anterior](../queue/full/cpu.tsv) corresponden a otra sesión y al binario sin sondas.

## Cambios que descartamos

Probamos cada variante con el mismo handler de Hono y una acción que devuelve 20 filas fijas. El supervisor comprobó el nombre de la acción, el estado HTTP y el cuerpo completo. Entre bloques alternó el orden de los procesos. Cada llamada recibió su propio Store, instancia y estado JavaScript. Las [mediciones por parejas](paired.tsv) incluyen el tiempo de comunicación entre el supervisor y el worker. Para cada ronda calculamos el cambio relativo de la mediana de la variante frente a la del control.

En 48 rondas de 151 llamadas por bloque, preparar una invocación interna con una respuesta vacía antes de cargar la app ganó 24 veces. La mediana del cambio fue −0,15 %. Con una acción simulada y una respuesta JSON subió al +0,92 %. Tampoco ganaron las variantes que inicializaban URL y Headers, Request y Response, promesas o la que simplificaba la sintaxis con esbuild. Dos prototipos previos intentaron registrar de nuevo la protección de `AbortSignal.timeout`. El motor impidió el cambio y no llegaron a la medición.

También probamos a comparar cada bloque con la imagen original antes de copiarlo durante la restauración de Wasmtime. La prueba conservó el escaneo de páginas y la restauración de todos los bloques distintos. Comparamos tamaños de 128, 512, 4096 y 16.384 bytes. Con 16 KiB ganamos 32 de 50 rondas, con un cambio mediano del −1,17 %. Al repetir con 161 lecturas por bloque ganamos 52 de 110 rondas y el cambio fue del +0,38 %. La versión final conserva el algoritmo de copia de Wasmtime.

## Cómo se midió

Usamos Docker Linux arm64 sin red externa, Rust 1.95.0 para el runner, Wasmtime 48.0.11, k6 2.4.0, Hono 4.13.19 y Next.js 16.4.6. Reservamos las CPU 0 a 5 para el servidor y las 6 a 8 para k6. Las seis apps usaron bases SQLite equivalentes en memoria. Next.js arrancó un proceso por app. Konae usó un Kernel con mimalloc 2.0.9 y dos workers por app. Son ajustes del ensayo. Los valores predeterminados de la instalación siguen iguales.

Cada servidor recibió cinco segundos de calentamiento. En las tandas de 90 segundos, cuatro clientes por app esperaron la respuesta antes de pedir la siguiente lectura. A ritmo fijo, k6 preasignó 96 clientes por app para programar 2000 lecturas/s por app durante 30 segundos. Las muestras de CPU por proceso incluyen tres segundos después de la carga para que Usage guarde las últimas mediciones. k6 excluye esa espera del caudal.

Antes de medir verificamos que cada ruta privada devolvía 401 sin sesión. Cuatro lecturas de cada cinco fueron públicas. La quinta rotó entre 48 cuentas de la app. k6 comparó los identificadores y valores de las 20 filas de cada respuesta con los esperados para la app y la cuenta correspondientes. El banco marca como fallida cualquier tanda con errores HTTP, filas incorrectas o iteraciones omitidas.

Pasaron 44 pruebas unitarias del ejecutor y seis del protocolo JSON, incluida una que introduce un byte UTF-8 inválido al final de una cadena larga. En el runner pasaron seis pruebas unitarias y nueve de integración. Estas últimas incluyen la separación de cuentas y capacidades, la restauración de páginas tras un fallo, la cancelación, el reloj, las operaciones de módulos y la lectura de respuestas después de ampliar la memoria.
