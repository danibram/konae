# Devolver una referencia a las filas SQL

Konae redujo un 91 % el tamaño del mensaje de respuesta del worker con 20 filas. El prototipo combinado sirvió 8.184 lecturas/s con 24 clientes, frente a 7.555 de la PR y 14.840 de Next.js. A 12.000 llegadas/s, ninguna de las dos variantes de Konae sostuvo el ritmo. Los parches quedan fuera del runtime predeterminado porque el ahorro de tráfico no produjo una mejora estable bajo saturación.

## Qué pasa por la tubería

El Kernel comprueba los permisos, aplica las reglas del actor y ejecuta SQL en cada petición. Las filas viajan al worker para que la Function pueda leerlas, clonarlas o modificarlas. El Kernel conserva el último mensaje de acción con un array en la memoria de esa invocación. Una nueva operación invalida el mensaje anterior. Al terminar la petición, el Kernel libera los datos.

| Variante | Qué devuelve el worker cuando el cuerpo coincide |
| --- | --- |
| cmpBase | El cuerpo completo, como en la PR |
| cmpRef | El número de operación junto con los datos de la petición, el estado y las cabeceras. Rust compara los bytes finales con las filas recibidas. |
| cmpBody | El cuerpo completo. El adaptador reutiliza los bytes dentro del worker. |
| cmpFast | La referencia de cmpRef. El adaptador compara el texto antes de codificar la respuesta en Wasm. |

Las dos variantes con referencia mantienen los arrays normales y la implementación original de `JSON.stringify`. Solo consideran los resultados que el decodificador de filas simples ha validado. Si la Function transforma el resultado, devuelve un cuerpo distinto o el worker no conoce la extensión, la respuesta lleva sus propios bytes. La comparación cubre el cuerpo completo. Una respuesta vacía, un byte de más o una consulta anterior de igual tamaño no pueden seleccionar por error la última consulta.

El Kernel rechaza las referencias que no correspondan a la petición, al número de operación vigente o a un mensaje guardado. Reconstruye el cuerpo con los bytes que envió y aplica la misma validación de respuesta, el límite de bytes, el plazo y los errores de la acción. El worker sigue usando un Store y una instancia de Wasmtime nuevos por petición. Este cambio no comparte memoria entre procesos.

## Comprobaciones en Linux

Un supervisor de diagnóstico rechazó cualquier respuesta que incluyera el cuerpo completo. La referencia de la PR falló esa comprobación como se esperaba. cmpRef y cmpFast la pasaron con el handler Hono y una acción simulada de 20 y 200 filas. Otra compilación codificó el mismo mensaje de las dos formas para medir su tamaño, incluido el prefijo de longitud.

| Filas | Con cuerpo | Con referencia | Reducción en el mensaje de vuelta |
| ---: | ---: | ---: | ---: |
| 20 | 3.110 bytes | 279 bytes | 91,0 % |
| 200 | 28.671 bytes | 279 bytes | 99,0 % |

Con ambas variantes y ambos tamaños, cambiar el identificador de petición produjo `capability_expired`. Alterar la secuencia o retirar el mensaje guardado produjo `worker_protocol_error`. Las compilaciones de diagnóstico solo se usaron para estas comprobaciones.

Pasaron los cuatro casos de filas de `worker_isolation` con el runner de la PR, cmpRef y cmpFast. Comprueban las ediciones, la selección de una de dos consultas, una respuesta vacía, un byte añadido, la clonación con referencias compartidas, los límites de 4.096 y 4.097 bytes y la separación de usuarios en un mismo proceso. Con cmpFast pasaron además siete casos sobre módulos, cabeceras, cancelación, errores y acceso al cuerpo.

## CPU del worker sin HTTP ni SQLite

El banco alternó el orden de las cuatro variantes. Tras dos rondas de calentamiento midió 60 bloques de 151 lecturas por variante con 20 filas y 40 bloques de 71 lecturas con 200 filas. Comprobó la respuesta completa y midió el tiempo de CPU de los hilos del worker. El supervisor de esta prueba admite referencias en las cuatro variantes. El coste del supervisor queda fuera de esta métrica.

| Variante | 20 filas en µs | Cambio por ronda | 200 filas en µs | Cambio por ronda |
| --- | ---: | ---: | ---: | ---: |
| cmpBase | 233,37 | Ref. | 350,19 | Ref. |
| cmpRef | 243,68 | +3,39 % | 387,61 | +12,14 % |
| cmpBody | 234,86 | +1,31 % | 390,06 | +12,91 % |
| cmpFast | 240,63 | +2,58 % | 389,20 | +13,14 % |

Las columnas de tiempo muestran la mediana de CPU por lectura. Los cambios son medianas de las diferencias porcentuales frente a cmpBase en cada ronda. [Medidas del worker](worker.tsv)

### Control con el mismo ejecutable

El runner de referencia de la PR se había compilado antes de esta sesión. En una segunda serie, una recompilación sin cambios de código consumió un 21,47 % más de CPU con 20 filas y un 12,09 % más con 200. Las dos usaron Rust 1.95.0 y el mismo componente compilado. La prueba no identifica el origen de esa diferencia. Por eso las comparaciones de binarios distintos no bastan para atribuir un cambio al protocolo.

Para separarlo, el supervisor activó o desactivó la oferta de referencias al lanzar el mismo runner con el mismo componente en cada pareja. El banco rotó las variantes a lo largo de [48 rondas](controls.tsv). Un porcentaje negativo indica menos CPU del worker al activar las referencias.

| Variante | 20 filas | Rondas con menos CPU | 200 filas | Rondas con menos CPU |
| --- | ---: | ---: | ---: | ---: |
| cmpRef | +2,80 % | 10 de 48 | +0,43 % | 22 de 48 |
| cmpFast | -0,15 % | 25 de 48 | -2,22 % | 38 de 48 |

Con 20 filas, cmpRef añade una copia y una comparación de bytes en Rust. cmpFast evita la copia y la segunda codificación UTF-8, pero apenas cambia el tiempo de CPU. La comprobación no incluye el coste que asume el Kernel al reconstruir la respuesta.

## k6 con seis apps en Docker Linux arm64

El servidor usó las CPU 0 a 5 y k6 2.4.0 las CPU 6 a 8. Konae usó dos workers por app, Hono 4.13.19, Wasmtime 48.0.11 y mimalloc en el Kernel. Next.js 16.4.6 usó seis procesos. Cada app tenía su propia base SQLite. Cada GET pedía 20 filas. Una petición de cada cinco usaba una sesión de las 48 cuentas de la app.

El banco comprobó el rechazo HTTP 401 de las lecturas privadas sin sesión y verificó los procesos del runner al terminar el calentamiento y al finalizar cada tanda. Los workers usaron un usuario distinto del Kernel y límites de cero bytes por archivo y 64 procesos. k6 comparó cada HTTP 200 con las filas exactas de la app y la cuenta correspondientes.

Los servidores recibieron cinco segundos de calentamiento cada uno. Las tablas siguen el orden de ejecución. Los percentiles de latencia incluyen solo las peticiones correctas. La CPU por lectura incluye el trabajo de atender los errores y se divide entre las respuestas correctas.

### Cuatro clientes por app durante 90 segundos

| Servidor | Lecturas correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Konae PR | 7.555,1 | 679.987 | 0 | 0 | 6,21 | 9,55 | 218,7 | 514,1 |
| Konae con referencia y cuerpo diferido | 8.183,6 | 736.557 | 0 | 0 | 5,62 | 7,97 | 202,0 | 476,8 |
| Next.js | 14.840,0 | 1.335.652 | 0 | 0 | 4,79 | 8,38 | N/A | N/A |

[Medidas de k6](sustained/results.tsv) · [CPU por lectura](sustained/cpu.tsv) · [Colas de CPU](sustained/linux.tsv) · [Por app, sesión y tramo](sustained/details.tsv)

En los tramos de 30 segundos, la PR pasó de 8.568 a 7.431 y 6.668 lecturas/s. cmpFast registró 8.170, 8.434 y 7.948. La ganancia del 8,3 % en tandas consecutivas queda dentro de la variación de la propia PR.

Entre Kernel y workers, la PR consumió 732,79 µs de CPU por lectura y cmpFast 678,77 µs. Con seis CPU, servir 12.000 lecturas/s exige bajar a 500 µs como máximo. Incluso en la mejor de estas dos tandas haría falta ahorrar otro 26,3 % del total.

### 12.000 llegadas por segundo durante 30 segundos

k6 programó 2.000 llegadas por segundo y reservó 96 usuarios virtuales por app. Las iteraciones sin iniciar se quedaron en k6. Los errores HTTP 503 corresponden a peticiones que sí llegaron al servidor.

| Servidor | Lecturas correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 11.347,6 | 340.482 | 0 | 19.522 | 60,67 | 102,22 | N/A | N/A |
| Konae con referencia y cuerpo diferido | 7.803,1 | 234.191 | 124.431 | 1.394 | 26,87 | 42,51 | 236,7 | 477,9 |
| Konae PR | 7.849,2 | 235.522 | 121.601 | 2.880 | 26,40 | 44,39 | 236,5 | 475,3 |

[Medidas de k6](fixed/results.tsv) · [CPU por lectura](fixed/cpu.tsv) · [Colas de CPU](fixed/linux.tsv) · [Por app, sesión y tramo](fixed/details.tsv)

A tasa fija, cmpFast rindió un 0,6 % menos que la PR y devolvió 2.830 errores HTTP 503 más. Los dos consumieron cerca de 237 µs en el Kernel y 477 µs en los workers por lectura correcta. Next.js respondió sin errores y k6 dejó 19.522 iteraciones sin iniciar.

### Ocho rondas en orden alterno

Cuatro servidores de Konae mantuvieron copias separadas de los mismos datos. El banco dirigió la carga a uno cada vez durante cuatro segundos, rotó el orden y lo invirtió en rondas alternas. Cada porcentaje refleja la mediana de los cambios frente a cmpBase en la misma ronda. Los [datos por ronda](paired.tsv) incluyen los bytes que el Kernel lee y escribe según `/proc/PID/io`. Los contadores abarcan todos los descriptores del proceso, incluidas las conexiones HTTP y las bases SQLite.

| Variante | Mediana de lecturas/s | Cambio por ronda | Rondas con más lecturas/s | Cambio en CPU del worker |
| --- | ---: | ---: | ---: | ---: |
| cmpBase | 8.410,5 | Ref. | Ref. | Ref. |
| cmpRef | 8.629,6 | 4,12 % | 5 de 8 | -3,72 % |
| cmpBody | 8.467,5 | -1,53 % | 2 de 8 | 2,97 % |
| cmpFast | 8.499,8 | 2,96 % | 6 de 8 | -1,57 % |

cmpRef ganó cinco de ocho rondas y cmpFast seis. La mediana de bytes leídos por el Kernel bajó de 14.569 con cmpBase a 11.823 con cmpRef y 11.856 con cmpFast. Los bytes escritos cambiaron poco, de 8.788 a 8.788 y 8.793 respectivamente. El ahorro en tráfico de vuelta se ve en HTTP, pero el Kernel sigue enviando las filas al worker.

### Repetición a tasa fija con cmpRef

Como cmpRef tuvo el mayor cambio mediano de caudal en las rondas alternas, repetimos la prueba de 12.000 llegadas/s con esa variante. Invertimos el orden de la PR y Next.js para reducir la influencia del orden de ejecución.

| Servidor | Lecturas correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Konae PR | 5.761,7 | 172.887 | 158.905 | 28.213 | 40,36 | 73,99 | 347,2 | 596,0 |
| Konae solo referencia | 7.977,1 | 239.373 | 119.142 | 1.490 | 26,12 | 40,88 | 236,2 | 467,8 |
| Next.js | 11.678,0 | 350.432 | 0 | 9.573 | 42,50 | 79,23 | N/A | N/A |

[Medidas de k6](repeat/results.tsv) · [CPU por lectura](repeat/cpu.tsv) · [Colas de CPU](repeat/linux.tsv) · [Por app, sesión y tramo](repeat/details.tsv)

La PR cayó de 7.849 a 5.762 lecturas correctas/s entre las dos tandas a tasa fija, sin cambiar de binario. cmpRef alcanzó 7.977 y devolvió 119.142 respuestas HTTP 503. La variación de la referencia supera la ventaja de los prototipos en las rondas alternas. Las muestras de los errores HTTP 503 de Konae indicaron `queue_full`. k6 no detectó filas de otra app o cuenta en ninguna prueba.

## Parches

Desde la raíz del repositorio en `49ab0aac`, aplica [reference.patch](reference.patch) para cmpRef. Para cmpFast aplica también [buffered.patch](buffered.patch) después del primero. Es necesario recompilar el Kernel y el runner de Wasm. cmpFast requiere recompilar además el preparador y volver a preparar las Functions. cmpBody usa el parche independiente de la comparación anterior.
