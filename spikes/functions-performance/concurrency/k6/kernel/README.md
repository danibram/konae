# CPU del Kernel en seis apps con Functions

La última versión de Konae atendió 7209 lecturas/s durante tres minutos con seis apps, el 50,6 % al 59,9 % del caudal de Next.js. El p95 fue de 6,08 ms. El caudal subió de 6574 a 7506 lecturas/s entre la primera y la última ventana de 30 segundos. Las seis tandas largas sumaron 8.200.208 respuestas correctas.

## Comparación con dos controles

Para estimar el efecto de los cambios en el Kernel usamos una tanda entre dos controles. Se hizo antes del último ajuste en la codificación de los identificadores. En esta comparación Konae atendió 6324 lecturas/s durante tres minutos, un 10,3 % por encima de la media de los dos controles de esta sesión. El p95 bajó a 7,27 ms desde 7,93 y 8,40 ms. La versión con filas planas compartió más datos de la petición y evitó crear un mapa y copiar las claves para cada una de las 20 filas.

| Servidor | s | Lecturas correctas | Lecturas/s | p50 ms | p95 ms | p99 ms | CPU del servidor | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js al inicio | 180 | 2.566.110 | 14.256 | 0,93 | 4,91 | 8,47 | 5,59 | 1.957,3 |
| Konae anterior, primera tanda | 90 | 529.161 | 5.879 | 3,45 | 7,93 | 11,02 | 5,02 | 173,7 |
| Konae con filas planas | 180 | 1.138.416 | 6.324 | 3,23 | 7,27 | 10,13 | 5,03 | 170,2 |
| Konae anterior, segunda tanda | 90 | 502.973 | 5.588 | 3,58 | 8,40 | 12,09 | 4,98 | 176,4 |
| Next.js al final | 180 | 2.165.848 | 12.032 | 1,12 | 5,67 | 9,74 | 5,66 | 1.906,2 |

En las cinco tandas, k6 comprobó 6.902.508 lecturas sin errores HTTP, respuestas incorrectas ni iteraciones omitidas. Konae alcanzó entre el 44,4 % y el 52,6 % del caudal de Next.js. Medimos Next.js antes de los experimentos cortos y tras el último control. Después medimos [un cambio adicional en el identificador de cada petición](#el-identificador-de-cada-petición).

En la tanda con filas planas, cada app atendió entre 1047 y 1060 lecturas/s. El caudal agregado osciló entre 5603 y 6706,5 lecturas/s en las seis ventanas de 30 segundos. El p95 fue de 7,22 ms para las lecturas públicas y 7,44 ms para las privadas. En las últimas 5000 muestras de Usage por app, la mediana de la espera en cola estuvo entre 2,04 y 2,12 ms. Ninguna de las 30.000 muestras registró un arranque en frío.

## Cuánto falta para 10.000 lecturas/s

| CPU por lectura | Antes, µs | Después, µs | Diferencia |
| --- | ---: | ---: | ---: |
| Kernel | 365,0 | 321,5 | −11,9 % |
| Workers | 508,7 | 475,2 | −6,6 % |
| Total | 873,7 | 796,7 | −8,8 % |

Para calcular el coste anterior dividimos la CPU de las dos tandas de referencia por el total de sus lecturas. El Kernel pasó de 2,54 a 1,24 fallos de página menores por lectura. El coste del worker también bajó y los controles difirieron en 291 lecturas/s. Las pruebas cortas ayudan a separar los efectos. La comparación larga mide el conjunto de los cambios bajo las condiciones de esta sesión.

La [sesión anterior](../reply/README.md) dio 7175 lecturas/s y 301 µs de CPU del Kernel para la versión de referencia. Los controles de esta sesión dieron 357 y 373 µs. La versión con filas planas quedó por debajo de aquella marca. La diferencia de 34 lecturas/s entre la última versión y aquella sesión es menor que la variación observada entre controles.

Con seis CPU al 100 %, cada lectura puede gastar 600 µs de CPU para sostener 10.000 lecturas/s. En la comparación con controles faltaban 197 µs de ahorro. En la tanda final el Kernel consumió 287,8 µs y los workers 422,1 µs. Los 709,9 µs de CPU por lectura superan el presupuesto en 110 µs con ocupación plena o en 199 µs si se mantiene la ocupación observada de 5,11 CPU. El tiempo de espera en cola es tiempo de reloj y queda fuera de esta suma.

## Qué medimos

Docker Linux arm64 disponía de nueve CPU. El servidor usó las CPU 0 a 5 y k6 2.4.0 las 6 a 8. Cada app atendía a cuatro clientes que esperaban la respuesta para enviar otra petición. El 80 % de las lecturas eran públicas. El resto rotó entre 48 cuentas de cada app. k6 comprobó las 20 filas de cada respuesta, incluidos los valores que identifican la app y la cuenta. Antes de medir, comprobamos que la ruta privada de cada app devolvía 401 sin sesión.

En Konae, un Kernel atendió a seis apps con un worker por app. Cada petición usó su propio Store y su propia instancia de Wasmtime 48.0.11. El Kernel usó UID 10001 y los workers UID 10002. Next.js 16.4.6 arrancó un proceso por app. Ambos usaron Hono 4.13.19 y las bases de datos del mismo conjunto de prueba en tmpfs. Docker bloqueó la red externa.

### Cómo elegimos los cambios

En una primera muestra de 12.195 pilas de CPU del Kernel, el 11,2 % incluía la consulta y la conversión de filas. El 3,5 % pasaba por la normalización de rutas de bases de datos y el 1,9 % por la creación del búfer de trazas. Esta sonda de diagnóstico usó el binario de la sesión anterior mientras compilábamos la referencia. Los porcentajes orientan la investigación y no se suman al coste medido por lectura.

Comparamos tres variantes compiladas con Rust 1.95 en modo release. El commit `846405c0` sube el límite de recursión del compilador para que pueda calcular el tamaño del futuro de arranque. Usamos ese ajuste en las tres.

* `base` conserva la implementación anterior.
* `local` comparte el estado HTTP con la tarea bloqueante y evita iniciar una tarea de lectura si el cuerpo ya terminó. Dimensiona la traza según los registros que recibe, conserva el máximo de 160 y contabiliza en la cola del exportador la capacidad reservada. Cuando el registro de bases protegidas está vacío, el Kernel puede responder a las consultas de protección y generación sin resolver la ruta en el sistema de archivos. Cada llamada vuelve a consultar el registro.
* `rows` añade una representación plana de los resultados de las consultas de Functions. Guarda los nombres de las columnas una vez y serializa las celdas como objetos JSON. Si los nombres se repiten o están desordenados, recurre al mapa habitual. El mensaje conserva el formato, la capacidad de la petición y la secuencia. Las mutaciones mantienen sus guardas.

Las [ocho tandas de 25 segundos](short.tsv) mostraron mucha variación. El mismo binario de referencia pasó de 6180 a 3734 lecturas/s. Para reducir el tiempo entre comparaciones arrancamos las tres variantes con copias independientes de las bases y el mismo runner. Tras cinco segundos de calentamiento por variante, k6 envió tráfico a una sola cada vez. Cada ronda rotó o invirtió el orden de los bloques de cuatro segundos.

En las [diez rondas](paired.tsv), `rows` superó a `base` en caudal en ocho y consumió menos CPU del Kernel por lectura en nueve. La mediana de los cambios calculados dentro de cada ronda fue de +5,2 % en caudal y −8,3 % en CPU. Frente a `local`, ganó seis rondas en caudal y ocho en CPU. Los bloques cortos incluyen el ruido de los procesos inactivos y de las escrituras diferidas de Usage.

La comparación con dos controles usa el código de filas planas de `d2432008`. Tras las rondas cortas unificamos la comprobación de límites de las columnas, validamos la forma de las filas en el constructor y recompilamos el runner. La referencia y la versión de filas planas usan el mismo preparador y el mismo motor. Solo hay una versión del servidor activa en cada tanda, con procesos nuevos y cinco segundos de calentamiento.

## Coste de preparar las filas

Para separar esta parte del resto de la petición, ejecutamos una consulta preparada sobre 256 filas en SQLite en memoria. Cada ejecución leyó 20 filas con dos columnas y codificó el mensaje completo de respuesta al worker. Antes de medir comprobamos que los dos mensajes coincidían byte por byte.

Alternamos el orden de las dos versiones en 42 rondas de 1024 ejecuciones por versión. Tras descartar las dos primeras rondas, la mediana del tiempo por operación pasó de 8,98 a 7,34 µs. La versión plana ganó 38 de las 40 rondas. Ese 18 % corresponde solo a la consulta y la serialización dentro de un proceso. La prueba excluye HTTP, IPC y la ejecución de JavaScript.

## Asignaciones de memoria del Kernel

Medimos las [llamadas a `malloc`](malloc.tsv) en tres tandas de ocho segundos, con una sonda independiente de las mediciones de velocidad. La primera serie de cambios redujo sobre todo el tamaño de las reservas. La representación plana de 20 filas con dos columnas evitó unas 60 asignaciones más por lectura.

| Versión | Llamadas por lectura | Bytes solicitados por lectura |
| --- | ---: | ---: |
| Referencia | 564,4 | 141.232 |
| Estado HTTP compartido y ajustes de trazas y rutas | 559,6 | 111.732 |
| Versión con filas planas | 499,4 | 98.594 |

La versión con filas planas hizo un 11,5 % menos de llamadas y pidió un 30,2 % menos de bytes. La sonda cuenta todo el proceso del Kernel, incluidas las tareas de fondo. Excluye los procesos hijos, `calloc` y `realloc`. Los bytes de cada llamada cuentan aunque el Kernel los libere durante la petición. El RSS de la tabla inicial suma las páginas residentes de los procesos y puede contar varias veces páginas compartidas.

En otra tanda de 12 segundos muestreamos aproximadamente una de cada 1024 llamadas a `malloc` del Kernel. De 28.417 muestras, el 14,8 % incluía la copia de `Deployment` y el 6,4 % la generación del identificador aleatorio de la petición. Estos porcentajes miden frecuencia de asignación. Para saber cuánto cuesta copiar un despliegue habría que medirlo por separado sin perder la comprobación de la versión tras tomar el bloqueo de publicación.

### Cambiar de asignador

Con el mismo Kernel de filas planas y el mismo runner repetimos [diez rondas alternas](allocators.tsv) de cuatro segundos por variante. Solo cambiamos el asignador del Kernel mediante `LD_PRELOAD`. El proceso del worker arranca con un entorno limpio.

| Asignador frente a glibc | Cambio de lecturas/s | Rondas con más lecturas/s | Cambio de CPU del Kernel por lectura | Rondas con menos CPU |
| --- | ---: | ---: | ---: | ---: |
| jemalloc 5.3.0 | −5,0 % | 3 de 10 | −4,7 % | 6 de 10 |
| mimalloc 2.0.9 | +2,1 % | 7 de 10 | −8,5 % | 9 de 10 |

Los porcentajes son las medianas de los cambios dentro de cada ronda. El p95 mediano de los bloques fue de 7,09 ms con glibc, 7,83 ms con jemalloc y 7,22 ms con mimalloc. La ventaja de caudal de mimalloc fue pequeña y el p95 no mejoró. Todas las tandas largas usaron glibc.

### El identificador de cada petición

El supervisor sigue pidiendo 32 bytes aleatorios al sistema para cada petición. Antes formateaba cada byte en una cadena temporal. Ahora reserva una cadena de 64 caracteres y escribe los dos dígitos hexadecimales de cada byte. Una prueba compara la salida con la versión anterior para los 256 valores de byte, incluidos los ceros iniciales.

En una prueba aislada de la conversión, sin incluir la generación de entropía, la mediana cayó de 989 a 27 ns. Alternamos el orden durante 42 rondas de 16.384 conversiones por versión. Tras descartar las dos primeras, la nueva versión ganó las 40 restantes.

La [sonda de memoria](malloc.tsv) midió 468,5 llamadas por lectura frente a 499,4 con las filas planas y 564,4 al principio. La reducción acumulada fue del 17,0 %.

Tras el cambio de codificación, `fb97a239` sirvió 1.297.700 lecturas correctas en tres minutos, 7.209 lecturas/s con un p95 de 6,08 ms. El Kernel consumió 287,8 µs de CPU por lectura y los workers 422,1 µs. Esta sexta tanda se ejecutó después de los experimentos de memoria, sin controles contiguos. El ahorro de cerca de 1 µs al codificar el identificador es menor que la variación entre tandas. La tabla inicial separa la comparación con controles de esta última medición.

## Qué comprobamos

Las pruebas cubren columnas desordenadas y repetidas, valores nulos, texto y blobs, el límite de 1000 filas y el de 2 MiB. El receptor sigue rechazando respuestas de otra petición. Siete pruebas con el worker real verificaron los recuentos de Usage, la autenticación, las transacciones, el plazo de ejecución, la cancelación, la reutilización tras un error, los cambios de despliegue y la ejecución de cron. Los ensayos de k6 comprueban que cada cliente recibe las filas de su app y cuenta. Estas comprobaciones cubren casos concretos de aislamiento.

Pasaron 252 pruebas del Kernel, 44 del ejecutor, cinco del protocolo JSON y seis del runner. De las 16 que el Kernel omitió en esa selección, ejecutamos siete con el worker real por separado y la de consulta aislada. El worker de esas siete pruebas usó el modo de desarrollo. k6 usó la configuración de Linux con UID separados. Tras cambiar la conversión a hexadecimal repetimos las pruebas del ejecutor y del protocolo JSON y la carga de k6.

La prueba del número de transacciones de Usage falló tres veces en cinco intentos aislados. El observador contaba también las escrituras de creación del esquema y de activación de WAL. En `18d0bbbc` inicializamos la base antes de tomar la primera muestra y esperamos esa lectura antes de escribir. Pasó diez veces seguidas con el mismo límite de cinco cambios para 100 registros. El ajuste solo afecta a la prueba.

## Cómo repetir la carga

Desde la raíz del repositorio, con nueve CPU disponibles en Docker, ejecuta el siguiente comando en la revisión que quieras medir. Usa `846405c0` para la versión anterior, `d2432008` para las filas planas y `fb97a239` para el cambio de codificación.

```sh
out=$(mktemp -d)
bash spikes/functions-performance/concurrency/k6/docker.sh "$out/reads" --reads
```

El comando ejecuta las tandas estándar de lectura de tres minutos. Para esta comparación medimos también la referencia durante 90 segundos antes y después de la versión con filas planas, en el mismo contenedor. Las rondas de cuatro segundos, el recuento de asignaciones y la consulta aislada fueron experimentos independientes.

Los [resultados por tanda](results.tsv) incluyen percentiles de latencia, CPU y memoria. El [desglose](details.tsv) separa las apps, el acceso público y privado y las ventanas de 30 segundos. La [CPU por lectura](cpu.tsv) suma el tiempo de usuario y sistema de cada grupo de procesos entre las dos lecturas de los contadores de Linux. Esa ventana incluye tres segundos para que Usage termine de escribir tras k6. Los [últimos registros de Usage por app](usage.tsv) incluyen el tiempo de espera en cola.
