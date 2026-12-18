# Cuánto cuesta convertir dos veces las filas SQL

Konae no alcanzó 12.000 lecturas/s con seis apps. Con 24 clientes, la PR sirvió 7.006 lecturas/s, el prototipo 5.204 y Next.js 9.677. Al alternar los servidores, el prototipo ganó cinco de ocho rondas con una mejora mediana del 2,99 %. El parche queda como experimento porque rompe la clonación de las filas.

## Qué cambia en el adaptador

La ruta habitual convierte el JSON de una acción en objetos JavaScript. Cuando la Function devuelve las filas tal cual, Hono vuelve a serializarlas y el adaptador codifica el cuerpo en UTF-8. El [parche experimental](reuse.patch) evita esos pasos para la primera respuesta apta de cada petición. La cadena original aún cruza de Rust a Wasm y Rust conserva una copia de los bytes hasta terminar la petición.

El worker verifica la petición y la secuencia de la operación antes de marcar las filas. El prototipo acepta arrays compactos de campos de texto sin escapes con claves ordenadas, únicas y que no empiezan por un dígito. El resto sigue el recorrido habitual. Cada instancia de Wasmtime arranca con un `Proxy` que envuelve un array vacío. Si la Function consulta una fila o modifica el array, el adaptador crea los objetos en ese momento. Si llama directamente a `JSON.stringify` sin opciones y sin un método `toJSON` heredado, el adaptador devuelve la cadena original.

El puente solo envía los bytes guardados cuando el cuerpo de una respuesta sin consumir coincide con la última cadena marcada. Vuelve a comprobar la cancelación, el plazo y el límite de bytes. Cada invocación usa un Store y una instancia nuevos. El Kernel sigue ejecutando la consulta y aplicando las reglas de la acción y del actor en cada petición.

Para reproducir una variante, aplica solo su parche con `git apply` desde la raíz de la PR en `2d0d1a0e`. Vuelve a compilar el preparador y el runner de Wasm y prepara las Functions con ese par.

## Compatibilidad y aislamiento

El worker con cmpSlot pasó los 20 casos seleccionados de `worker_isolation` sobre estado entre peticiones, errores, permisos, cancelación, cabeceras, cuerpos y límites. Las pruebas nuevas comprueban que una petición no herede los datos de otra, que se respeten las ediciones, los reemplazos y los métodos `toJSON`, que una segunda acción no cambie las filas de la primera y que el límite de 4.096 bytes rechace 4.097.

Una prueba adicional clona un objeto con dos referencias al mismo array de filas. La PR y cmpBody conservaron la identidad dentro de la copia sin modificar el original. Con cmpSlot, `structuredClone` lanzó `DataCloneError` porque recibió un Proxy. El prototipo también sustituye la función global `JSON.stringify`. Por estos motivos, el adaptador de la PR conserva los arrays normales.

El banco verificó los doce procesos del runner tras el calentamiento y al terminar cada tanda de Konae. Los workers usaron un usuario distinto del Kernel, con el límite de tamaño de archivo en cero y el límite de procesos en 64. Las pruebas cubren esos casos concretos de aislamiento.

## CPU del worker sin HTTP ni SQLite

El banco invocó el handler Hono con una acción simulada y comprobó el cuerpo completo en cada lectura. Alternó el orden de las cinco variantes tras dos rondas de calentamiento. Cada bloque incluyó 151 lecturas con 20 filas o 71 con 200 filas. La tabla muestra la mediana de CPU por lectura y la mediana del cambio frente al control de la misma ronda.

| Variante | Cambio | 20 filas en µs | Cambio en 60 rondas | 200 filas en µs | Cambio en 40 rondas |
| --- | --- | ---: | ---: | ---: | ---: |
| cmpBase | PR | 251,48 | Ref. | 356,33 | Ref. |
| cmpBody | Reutiliza solo los bytes del cuerpo | 242,82 | -2,19 % | 403,41 | +11,78 % |
| cmpLazy | Difiere la creación de objetos y conserva el envío habitual | 242,94 | -3,03 % | 351,86 | -3,37 % |
| cmpBoth | Combina los cambios con un Proxy por resultado apto | 237,50 | -4,48 % | 306,76 | -13,02 % |
| cmpSlot | Prepara un único Proxy por instancia y combina los cambios | 238,90 | -5,35 % | 297,09 | -16,55 % |

En [las rondas del worker](worker.tsv), cmpSlot gastó menos CPU que cmpBase en 49 de 60 rondas con 20 filas y en 37 de 40 con 200. Otra compilación de cmpBoth abortaba si llegaba a crear los objetos o no usaba los bytes de Rust. Completó las lecturas de control de 20 filas.

## Seis apps concurrentes

Docker Linux arm64 reservó las CPU 0 a 5 para el servidor y las CPU 6 a 8 para k6 2.4.0. Konae usó Hono 4.13.19, Wasmtime 48.0.11, mimalloc en el Kernel y dos workers por app. Next.js 16.4.6 usó seis procesos. Cada app tenía su propia base SQLite con 256 filas por cuenta y otras 256 públicas.

El banco verificó el rechazo con HTTP 401 de las lecturas privadas sin sesión. Una de cada cinco peticiones usó una sesión entre 48 cuentas de la app. k6 comparó cada HTTP 200 con el cuerpo exacto de esa app y esa cuenta. Las tablas siguen el orden de ejecución tras cinco segundos de calentamiento por servidor. La latencia corresponde a las peticiones correctas. Para calcular la CPU por lectura se divide el tiempo total de CPU entre las lecturas correctas. El total incluye el trabajo de atender errores.

### Cuatro clientes por app y 20 filas durante 90 segundos

| Servidor | Lecturas correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Konae PR | 7.006,1 | 630.572 | 0 | 0 | 6,57 | 9,58 | 233,5 | 547,8 |
| Konae con reutilización | 5.203,9 | 468.379 | 0 | 0 | 8,84 | 13,52 | 304,7 | 682,8 |
| Next.js | 9.677,1 | 870.971 | 0 | 0 | 7,00 | 12,81 | N/A | N/A |

[Medidas de k6](sustained/results.tsv) · [CPU por lectura](sustained/cpu.tsv) · [Colas de CPU](sustained/linux.tsv) · [Por app, sesión y tramo](sustained/details.tsv)

El caudal de la PR pasó de 7.675 a 7.586 y después a 5.758 lecturas/s en tramos de 30 segundos. El Kernel usó el mismo binario y pasó de 233,47 a 304,67 µs por lectura entre las dos tandas. Esa variación impide atribuir toda la diferencia al parche.

### 12.000 lecturas programadas por segundo

k6 programó 2.000 llegadas/s por app durante 30 segundos y reservó 96 usuarios virtuales por app. Las iteraciones sin iniciar se quedaron en el generador de carga. Las respuestas HTTP 503 sí llegaron al servidor.

| Servidor | Lecturas correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 10.565,7 | 317.492 | 0 | 42.521 | 84,88 | 139,79 | N/A | N/A |
| Konae con reutilización | 6.333,5 | 190.075 | 163.164 | 6.767 | 32,39 | 52,87 | 317,0 | 552,2 |
| Konae PR | 5.843,1 | 175.342 | 176.391 | 8.275 | 36,54 | 58,74 | 337,0 | 601,6 |

[Medidas de k6](fixed/results.tsv) · [CPU por lectura](fixed/cpu.tsv) · [Colas de CPU](fixed/linux.tsv) · [Por app, sesión y tramo](fixed/details.tsv)

A tasa fija, cmpSlot completó un 8,4 % más de lecturas correctas por segundo que la PR y devolvió 13.227 errores HTTP 503 menos. Ambos servidores de Konae rechazaron más de 160.000 peticiones. El p95 de las solicitudes correctas excluye esos rechazos. Next.js completó 10.566 lecturas/s y k6 dejó 42.521 iteraciones sin iniciar.

Con seis CPU, el presupuesto para alcanzar 12.000 lecturas/s es de 500 µs por lectura entre Kernel y workers. Con 24 clientes la PR consumió 781,29 µs de CPU. Habría que recortar un 36 % del total incluso si se aprovechasen las seis CPU por completo.

### Ocho rondas de cuatro segundos por variante

El banco mantuvo cuatro servidores activos con copias separadas de los mismos datos. Envió tráfico a uno cada vez, rotó el orden y lo invirtió en rondas alternas. Cada cambio compara las variantes con cmpBase en la misma ronda. Los [resultados por ronda](paired.tsv) incluyen la CPU del Kernel y de los workers.

| Variante | Mediana de lecturas/s | Cambio por ronda | Rondas con más lecturas/s | Cambio en CPU del worker |
| --- | ---: | ---: | ---: | ---: |
| cmpBase | 7.354,1 | Ref. | Ref. | Ref. |
| cmpBody | 7.402,5 | 0,75 % | 4 de 8 | -0,11 % |
| cmpBoth | 7.361,3 | 0,42 % | 4 de 8 | -1,78 % |
| cmpSlot | 7.725,9 | 2,99 % | 5 de 8 | -3,78 % |

cmpSlot redujo la CPU del worker en seis de las ocho rondas. Su ganancia de caudal fue mucho menor que la variación de las tandas largas. cmpBody mantuvo arrays normales y ganó cuatro rondas. Con una diferencia mediana de +0,75 % de caudal y -0,11 % de CPU del worker, los datos no justifican añadir esa ruta al adaptador.

### Cuatro clientes por app y 200 filas durante 45 segundos

El banco aumentó el límite SQL y la comprobación de k6 a 200 filas en ambos servidores. Este ensayo mide el efecto del tamaño de la respuesta por separado.

| Servidor | Lecturas correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 5.569,2 | 250.626 | 0 | 0 | 10,33 | 18,23 | N/A | N/A |
| Konae con reutilización | 4.636,3 | 208.664 | 0 | 0 | 9,40 | 14,15 | 429,4 | 717,4 |
| Konae PR | 4.494,5 | 202.280 | 0 | 0 | 9,62 | 13,71 | 401,3 | 813,7 |
| Konae solo bytes | 4.874,5 | 219.369 | 0 | 0 | 8,78 | 12,25 | 382,7 | 757,6 |

[Medidas de k6](wide/results.tsv) · [CPU por lectura](wide/cpu.tsv) · [Colas de CPU](wide/linux.tsv) · [Por app, sesión y tramo](wide/details.tsv)

Con 200 filas, [cmpBody](cmpBody.patch) sirvió un 8,5 % más de lecturas/s que la PR. Esta variante conserva el análisis y la serialización de JavaScript y solo evita recodificar el cuerpo cuando coincide con la cadena de la acción. En la misma comparación, cmpSlot sirvió un 3,2 % más de lecturas/s que la PR en una sola tanda por servidor. La reducción del 16,55 % en la CPU del worker aislado no se trasladó en la misma proporción al recorrido completo. k6 no detectó respuestas con filas incorrectas en ninguna de las pruebas.
