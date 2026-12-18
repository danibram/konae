# Coste de guardar las latencias de las Functions

Con seis apps y 24 clientes, Konae promedió 10.014 lecturas/s en tres tandas de tres minutos con dos workers por app y mimalloc en el Kernel. La mediana fue de 10.129 lecturas/s, el 54,6 % de las 18.541 de Next.js. Dos de las tres tandas superaron el objetivo. La [primera se quedó en 9637](#asignación-de-memoria-del-kernel).

Con glibc, el asignador predeterminado, y dos workers por app, Konae alcanzó 9710 lecturas/s durante tres minutos. Con un worker por app sirvió 9242 lecturas/s. El cambio en la escritura de métricas redujo la CPU del Kernel un 6,8 % de mediana en doce comparaciones por parejas.

| Servidor | Lecturas correctas | Lecturas/s | p50 ms | p95 ms | p99 ms | CPU del servidor | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 3.337.424 | 18.541 | 0,737 | 3,935 | 6,706 | 5,58 | 1.996,0 |
| Konae con un worker por app | 1.663.584 | 9.242 | 2,264 | 4,085 | 7,882 | 5,05 | 163,3 |
| Konae con dos workers por app | 1.747.856 | 9.710 | 2,136 | 4,477 | 6,085 | 5,70 | 286,6 |

k6 verificó 6.748.864 respuestas en las tres tandas, sin errores HTTP, filas incorrectas ni iteraciones omitidas.

Con dos workers por app, el caudal subió un 5,1 % frente a uno, el p95 subió 0,39 ms y el p99 bajó 1,80 ms. La mediana de la espera en cola por app pasó de 1,44–1,63 ms a 0,61–0,67 ms. Ninguna de las 60.000 muestras de Usage registró un arranque en frío.

El Kernel consumió 199,1 µs de CPU por lectura con seis workers y 181,1 µs con doce. En los workers el coste pasó de 347,5 a 406,6 µs. Con doce, cada lectura usó 587,7 µs en total y el servidor ocupó 5,70 CPU de media. Para sostener 10.000 lecturas/s con esa ocupación habría que ahorrar 17,7 µs por lectura. La ventana de 30 segundos más rápida dio 9901 lecturas/s y la más lenta 9606.

En la [prueba anterior](../deployments/README.md) Next.js sirvió 15.024 lecturas/s con el mismo código. Aquí sirvió un 23,4 % más. Esa variación impide atribuir todo el aumento de caudal entre sesiones al cambio en Usage.

## Efecto del cambio en Usage

Las [doce rondas por parejas](paired.tsv) comparan la versión con despliegues compartidos de `23d9757a` y la que incluye los cambios en Usage de `0c75e4de`. En esta prueba cada servidor usó un worker por app. Ambos permanecieron activos con copias independientes de las bases y recibieron tráfico por turnos. Primero calentamos cada versión durante cinco segundos. Después alternamos bloques de cinco segundos, con cada versión en primer lugar seis veces. Las tareas de fondo podían seguir ejecutándose entre bloques. k6 verificó 1.076.584 lecturas sin errores.

| Medida | Mediana anterior | Mediana nueva | Mediana del cambio por pareja | Rondas favorables |
| --- | ---: | ---: | ---: | ---: |
| CPU del Kernel por lectura | 216,77 µs | 200,41 µs | −6,79 % | 12 de 12 |
| CPU de los workers por lectura | 360,10 µs | 357,68 µs | −0,02 % | 6 de 12 |
| CPU total por lectura | 576,66 µs | 557,92 µs | −2,48 % | 11 de 12 |
| Lecturas/s | 8808 | 9166 | +3,44 % | 11 de 12 |
| p95 | 4,47 ms | 4,21 ms | −6,43 % | 11 de 12 |

Cada cambio relativo compara los dos bloques de la misma ronda. Las medianas de cada versión pueden proceder de rondas distintas. El consumo del worker apenas cambió. La reducción de CPU se concentró en el Kernel.

## Asignación de memoria del Kernel

Probamos [mimalloc 2.0.9 y glibc](allocator.tsv) con dos workers por app, doce en total. El Kernel cargó `libmimalloc.so.2` mediante `LD_PRELOAD` en las tandas con mimalloc. Comprobamos la biblioteca en el mapa de memoria del Kernel durante la primera tanda corta y la larga. El supervisor limpia el entorno antes de iniciar los workers. Las versiones del runner, el preparador y el Kernel no cambiaron.

En cuatro tandas de 25 segundos medimos mimalloc, glibc y luego ambas en orden inverso. Con mimalloc el Kernel consumió 168 y 165 µs por lectura, frente a 181 y 180 µs con glibc. El caudal pasó de 9763 a 9935 lecturas/s en la primera pareja y de 9930 a 10.094 en la segunda. Las cuatro tandas llegaron a 993.163 lecturas correctas.

En la primera tanda de tres minutos, mimalloc dio 9637 lecturas/s con p95 de 4,57 ms. Las ventanas de 30 segundos dieron 9784, 9992, 9873, 9833, 9307 y 9036 lecturas/s. El Kernel consumió 173 µs de CPU y los workers 417 µs por lectura.

En la segunda, k6 verificó 1.823.277 lecturas a 10.129/s. El primer intervalo de 30 segundos dio 9701/s. Los cinco siguientes superaron las 10.000/s. Cada app atendió entre 1678 y 1697 lecturas/s. La ruta pública dio un p95 de 4,21 ms y la privada de 4,71 ms. La CPU del Kernel bajó a 165,4 µs por lectura y la de los workers a 400,3 µs con los mismos binarios.

En la tercera, las seis ventanas superaron las 10.000 lecturas/s. La más lenta dio 10.071 y la más rápida 10.598. El Kernel consumió 165,0 µs y los workers 394,4 µs por lectura.

| Tanda de tres minutos | Lecturas correctas | Lecturas/s | p95 ms | p99 ms | CPU del servidor | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Primera | 1.734.746 | 9.637 | 4,572 | 6,253 | 5,68 | 297,4 |
| Segunda | 1.823.277 | 10.129 | 4,322 | 5,922 | 5,72 | 297,8 |
| Tercera | 1.849.769 | 10.276 | 4,258 | 5,813 | 5,74 | 305,9 |

Las [tres tandas con mimalloc](mimalloc/results.tsv) sumaron 5.407.792 lecturas correctas, sin errores ni iteraciones omitidas. En [11 de las 18 ventanas de 30 segundos](mimalloc/details.tsv) Konae alcanzó las 10.000 lecturas/s. Los doce PID se mantuvieron durante cada tanda. Las [muestras de Usage](mimalloc/usage.tsv) permiten comparar las colas de las seis apps. La [CPU por lectura](mimalloc/cpu.tsv) bajó en el Kernel y también en los workers, que conservaron su asignador. El cambio de biblioteca por sí solo no explica toda la diferencia entre las tandas.

Las tres mediciones usaron el mismo binario de producción y cambiaron los límites de workers solo para la prueba. Repetir el resultado requiere medir con la carga y las CPU de cada instalación. El Kernel conserva el asignador y los límites predeterminados.

## Hilos de Tokio con doce workers

En [seis tandas de 20 segundos](tune.tsv), el Kernel usó la configuración predeterminada de Tokio, dos hilos y uno. Repetimos en orden inverso. Cada tanda tuvo cinco segundos de calentamiento. Las 1.094.490 respuestas fueron correctas.

| Hilos del Kernel | Lecturas/s en cada pasada | p95 en cada pasada |
| --- | ---: | ---: |
| Predeterminados | 9518 y 9681 | 4,69 y 4,58 ms |
| Dos | 9187 y 9219 | 4,37 y 4,40 ms |
| Uno | 8462 y 8648 | 4,35 y 4,34 ms |

Con menos hilos mejoró el p95, pero bajó el caudal en ambas pasadas. Todas las tandas largas mantuvieron los valores predeterminados.

## Afinidad de los workers

En [ocho tandas de 15 segundos](affinity.tsv) ordenamos los doce procesos por PID y repartimos sus hilos por turnos entre grupos disjuntos de CPU. Con una CPU por grupo, dos workers compartían cada CPU. Con dos, cuatro workers compartían cada pareja. Con tres, seis workers compartían cada trío. El Kernel siempre pudo usar las seis CPU. Verificamos las afinidades tras el calentamiento y al final de la carga. Repetimos en orden inverso.

| CPU disponibles para cada worker | Lecturas/s en cada pasada | CPU de los workers por lectura en cada pasada |
| --- | ---: | ---: |
| Seis | 9383 y 9807 | 420 y 405 µs |
| Dos | 9478 y 9742 | 410 y 402 µs |
| Una | 9214 y 9527 | 423 y 411 µs |
| Tres | 9763 y 9287 | 401 y 421 µs |

Ninguna restricción de afinidad mejoró el caudal en ambas pasadas respecto al reparto libre. Todas las respuestas fueron correctas.

## Carga sostenida

Usamos Docker Linux arm64 sin red externa, Rust 1.95 en modo release, Wasmtime 48.0.11, k6 2.4.0, Hono 4.13.19 y Next.js 16.4.6. El servidor tenía las CPU 0 a 5 y k6 las 6 a 8. Next.js arrancó un proceso por app. Konae usó un Kernel con UID 10001 y workers con UID 10002. Cada petición tuvo su propio Store, instancia de Wasmtime y estado de JavaScript. Las dos configuraciones de Konae usaron los mismos binarios. Cambiaron los límites por app y global, de uno y seis workers a dos y doce.

En la comparación con glibc, cada servidor recibió cinco segundos de calentamiento y tres minutos de tráfico. El orden fue Next.js, Konae con seis workers y Konae con doce. Cada uno leyó copias equivalentes de las bases SQLite en memoria. Las seis apps recibieron cuatro clientes por app. Cada cliente esperó la respuesta antes de emitir la siguiente petición. Cuatro lecturas de cada cinco fueron públicas. La quinta rotó entre las 48 cuentas de la app.

Antes de la carga comprobamos que la ruta de miembros devolvía 401 sin sesión. Durante la carga k6 comparó las 20 filas de cada respuesta con las de la app y la cuenta correspondientes. El tiempo de CPU por lectura incluye tres segundos para vaciar la cola de Usage al final de cada tanda de Konae. El caudal de k6 excluye esa espera. Las tandas con mimalloc se ejecutaron después, en otro contenedor de la misma imagen, con las mismas seis CPU y la misma carga. La suma de RSS puede contar varias veces páginas compartidas.

## Qué cambia en Usage

El Kernel escribe las latencias de las Functions y de sus acciones por lotes. Conserva como máximo 10.000 muestras por tabla y borra las que superan la edad máxima. Antes enumeraba los identificadores sobrantes dos veces, primero para calcular la fecha máxima eliminada y después para borrar las filas.

Ahora busca el identificador de la fila 10.001 en orden descendente. Si existe, elimina las filas con ese identificador o uno menor. Usa el índice de tiempo para descartar las muestras antiguas. Calcula ambos límites antes de borrar, ya que el orden de inserción y las marcas de tiempo pueden diferir. El indicador de retención conserva la fecha máxima eliminada y nunca retrocede. La actualización del indicador y ambos borrados ocurren en la misma transacción.

La conexión reutiliza la sentencia de inserción de latencias de las acciones. El escritor sigue borrando los detalles de errores antiguos al comenzar cada lote. La inicialización de la tabla ya no repite ese recorrido. La [prueba de SQLite](../deployments/README.md#un-experimento-con-el-historial-de-usage) mide solo la limpieza de la tabla, sin contar el resto del trabajo de la petición.

## Comprobaciones

Pasaron 476 pruebas del Kernel en Docker Linux arm64. La prueba de retención cubre las dos tablas, los huecos en la numeración, fechas desordenadas, el límite exacto y los registros que sobran por ambos criterios. Otra prueba comprueba que tanto un lote de latencias como un lote vacío borran los detalles antiguos.

De las 20 pruebas omitidas por defecto en esa selección ejecutamos siete con el worker real en modo de desarrollo. Las siete pasaron. Entre ellas hay casos de autenticación, sustitución de un proceso entre despliegues y reutilización tras un error del handler.

## Cómo repetir la carga

Con nueve CPU disponibles para Docker, desde la raíz de la revisión `fc8ed302` o de esta versión del informe, ejecuta el siguiente comando.

```sh
bash spikes/functions-performance/concurrency/k6/docker.sh "$(mktemp -d)" --worker-counts
```

El comando ejecuta las tres tandas largas. Las rondas de cinco segundos con dos binarios se ejecutaron aparte. Las tablas incluyen el [resumen de k6](results.tsv), el [detalle por app, ruta y ventana de 30 segundos](details.tsv), la [CPU por lectura](cpu.tsv) y las [últimas 5000 muestras de Usage por app](usage.tsv).

Para repetir la prueba adicional de mimalloc, sigue las [instrucciones de la carga con doce workers](../README.md#medir-solo-lecturas-y-cpu-por-petición). Usamos `libmimalloc2.0` de Debian Bookworm, versión `2.0.9+ds-2` para arm64. La prueba inicial usó un script aparte. En las otras dos ejecutamos la cuarta tanda de `91417495` con las apps ya preparadas.
