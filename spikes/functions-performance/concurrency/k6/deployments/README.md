# Compartir el despliegue durante una lectura

Con seis apps y 24 clientes, Konae sirvió 8834 lecturas/s durante tres minutos con dos workers por app, el 58,8 % de las 15.024 de Next.js. Con un worker por app sirvió 7255 lecturas/s. El Kernel consumió 257 µs de CPU por lectura frente a 284 µs en el primer control. La mejora de caudal fue del 2,1 % frente a ese control y el p95 empeoró de 6,63 a 6,92 ms.

| Servidor | s | Correctas | Errores | Lecturas/s | p50 ms | p95 ms | p99 ms | CPU del servidor | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Konae anterior | 90 | 639.490 | 0 | 7.105 | 2,86 | 6,63 | 9,26 | 5,09 | 168,8 |
| Konae con referencias compartidas | 180 | 1.305.955 | 0 | 7.255 | 2,75 | 6,92 | 9,42 | 5,02 | 166,2 |
| Konae anterior, control con errores | 90 | 555.093 | 19 | 6.167 | 3,15 | 7,42 | 10,47 | 4,90 | 177,2 |
| Next.js | 180 | 2.704.409 | 0 | 15.024 | 0,87 | 4,75 | 8,26 | 5,56 | 1.949,2 |
| Konae anterior, repetición | 90 | 633.756 | 0 | 7.041 | 2,91 | 6,47 | 9,13 | 5,01 | 169,0 |
| Konae con referencias, repetición | 90 | 769.832 | 0 | 8.553 | 2,40 | 5,06 | 8,28 | 5,04 | 166,3 |
| Konae con referencias, dos workers por app | 180 | 1.590.168 | 0 | 8.834 | 2,32 | 5,12 | 7,03 | 5,63 | 288,1 |

El segundo control de la versión anterior incumplió el umbral de k6. Las seis apps devolvieron en total 19 errores HTTP 504 en los primeros 30 segundos. En esos segundos cambiaron cinco de los seis PID de los workers y hubo un intervalo de 2,70 segundos entre muestras que normalmente estaban separadas por un segundo. Las mediciones no permiten determinar la causa. Conservamos la tanda en las tablas de caudal y latencia. El cálculo de CPU por lectura exige que los PID se mantengan estables y que todas las respuestas sean correctas, así que excluye ese control.

Tras medir Next.js y probar el reparto de hilos, repetimos ambos binarios durante 90 segundos cada uno. En esa repetición, la versión anterior sirvió 7041 lecturas/s y la nueva 8553, con un p95 de 5,06 ms en la nueva. Ninguna devolvió errores. La mejor ventana de 30 segundos dio 9043 lecturas/s. La CPU del Kernel bajó un 23,0 % y la del worker, cuyo binario era idéntico, bajó un 13,3 %. La variación del worker impide atribuir todo el aumento de caudal del 21,5 % al cambio del Kernel.

Con un worker por app, la versión nueva devolvió las filas esperadas en sus 2.075.787 lecturas de las dos tandas. En la de 90 segundos consumió 219,7 µs en el Kernel y 370,3 µs en los workers por lectura. Los 589,9 µs de CPU total cabrían en el presupuesto de 600 µs si el servidor ocupara las seis CPU. Ocupó 5,04 de media.

## Cuánto falta para 10.000 lecturas/s

En la tanda de tres minutos con un worker por app, el caudal de Konae varió entre 6182 y 8520 lecturas/s por ventana de 30 segundos. El p95 de la ruta pública fue de 6,89 ms y el de la privada, de 7,03 ms. La mediana de la espera en cola por app estuvo entre 1,97 y 2,31 ms en las últimas 5000 muestras por app. Ninguna de las 30.000 muestras registró un arranque en frío.

El Kernel ahorró 26,9 µs de CPU frente al primer control. De ese ahorro, 26,7 µs corresponden a tiempo de usuario. Los workers consumieron 435,5 µs por lectura frente a 433,6 µs en el control. La suma de la nueva versión fue de 692,7 µs por lectura. Para sostener 10.000 lecturas/s con seis CPU al 100 % habría que ahorrar otros 93 µs. A la ocupación observada de 5,02 CPU, faltarían 191 µs.

Con dos workers por app, el servidor usó 5,63 CPU de media y 637,7 µs por lectura. A esa ocupación faltan unos 75 µs de ahorro por lectura. Al 100 % faltarían 38 µs.

## Qué cambia en el Kernel

Al resolver la ruta de una Function, el Kernel copiaba la publicación de la app. Tras tomar el bloqueo de publicación volvía a consultar el registro por identificador, copiaba el despliegue actual y lo envolvía en un `Arc`. Cada copia incluía el manifiesto, los módulos, el esquema y el texto de las acciones.

El registro guarda ahora un `Arc<Deployment>` por host. La ruta y la ejecución adquieren una referencia cada una. Si una publicación cambia entre las dos consultas, la ejecución toma la versión que encuentra bajo el bloqueo y comprueba sus permisos. Al abrir una app en reposo, el Kernel vuelve a resolver el host y rechaza el cambio de identidad como antes. Una importación que actualiza los módulos modifica solo ese despliegue. Si queda algún lector, `Arc::make_mut` conserva la versión que tenía.

La app sigue recibiendo un Store, una instancia de Wasmtime y un estado de JavaScript nuevos por petición. El registro no guarda sesiones de usuario ni resultados de consultas.

### Cuánto cuesta copiar la publicación

Para medir solo las copias, cargamos la configuración y el registro de instalación de una de las seis apps de prueba, con cuatro Functions. En un único hilo de Linux medimos las dos copias anteriores frente a dos incrementos y decrementos de la cuenta de referencias. Alternamos el orden durante 42 rondas de 2048 operaciones por versión y descartamos las dos primeras.

La mediana pasó de 3263,5 a 8,5 ns por pareja. Las referencias ganaron las 40 rondas. Esta prueba incluye la liberación de los objetos. Excluye la búsqueda, los bloqueos, la contención entre hilos y las llamadas a la Function.

En dos tandas de nueve segundos medimos las [llamadas a `malloc`](malloc.tsv) con una sonda independiente de las pruebas de caudal. El Kernel pasó de 467,9 a 319,3 llamadas por lectura, un 31,8 % menos. Los bytes solicitados pasaron de 96.647 a 70.175 por lectura, un 27,4 % menos. El contador incluye las tareas de fondo del Kernel. Excluye los procesos hijos, `calloc` y `realloc`. Los bytes solicitados incluyen reservas que el Kernel libera durante la petición.

## Comparaciones cortas

Las dos versiones completaron 848.001 lecturas correctas entre las doce rondas. Compartir la publicación redujo la CPU del Kernel por lectura en las doce, un 10,5 % de mediana. En los workers la mediana subió un 1,7 % con el mismo binario. El caudal mejoró en siete rondas, un 2,8 % de mediana. La variación de las otras cinco impide trasladar el porcentaje de ahorro de CPU directamente al caudal HTTP.

### Hilos de Tokio

Repetimos [doce rondas de cuatro segundos por variante](threads.tsv) con el Kernel nuevo y tres configuraciones de Tokio. Cambiamos `TOKIO_WORKER_THREADS` en el proceso del Kernel. El límite de un worker de JavaScript por app y las seis CPU del servidor se mantuvieron en todas las variantes. Alternamos el orden de los bloques. En total k6 verificó 997.693 respuestas.

| Hilos de Tokio | Cambio de lecturas/s por pareja | Cambio de CPU del Kernel por lectura | Mediana de los p95 de cada bloque | Rondas con mejor p95 |
| --- | ---: | ---: | ---: | ---: |
| Predeterminados | Referencia | Referencia | 6,81 ms | |
| Uno | −0,40 % | −8,5 % | 5,44 ms | 12 de 12 |
| Dos | −0,04 % | −2,4 % | 5,56 ms | 12 de 12 |

Respecto a la configuración predeterminada, la mediana de la diferencia relativa de p95 por pareja fue de −18,3 % con un hilo y de −14,3 % con dos. El caudal apenas cambió. Las tandas largas usaron la configuración predeterminada. Queda por comprobar cómo afectan los hilos a las escrituras y las cargas mixtas.

### Dos workers por app

En [cuatro tandas de 25 segundos](scale.tsv) probamos dos workers por app, después uno en dos tandas consecutivas y por último dos. Cada tanda tuvo cinco segundos de calentamiento. Ajustamos el límite global a doce y seis workers respectivamente, con las mismas seis CPU y 24 clientes. Con dos por app, el caudal medio subió de 7566 a 8264 lecturas/s y la ocupación de 4,98 a 5,57 CPU. La suma de RSS aumentó de 165 a 283 MiB. k6 verificó las 791.639 lecturas sin errores.

Con dos workers por app durante tres minutos, el Kernel consumió 206,5 µs y los workers 431,2 µs de CPU por lectura. Los doce procesos mantuvieron su PID. La mediana de la espera en cola por app bajó a 0,76–0,81 ms. El caudal varió entre 8289 y 9475 lecturas/s por ventana de 30 segundos. Las tandas largas con uno y dos workers se hicieron en momentos distintos. El aumento del 21,8 % entre esas dos tandas supera el 9,2 % de las cuatro cortas. Mantenemos los límites predeterminados.

## Dónde queda el trabajo

En otra tanda de 12 segundos muestreamos una de cada 1024 llamadas a `malloc` del Kernel. En las 29.144 muestras, la copia de `Deployment` apareció en un 0,03 % de las pilas, frente al 14,8 % de la [sesión anterior](../kernel/README.md). La conversión de valores de SQLite a JSON apareció en un 12,7 %. La frecuencia de las asignaciones no mide el tiempo que consumen.

En una tanda independiente de 15 segundos recogimos 15.963 pilas de CPU del Kernel. El 13,9 % incluía el escritor de Usage y el 5,5 % el recorte de las muestras de latencia. El 10,5 % incluía la consulta de una Function. Los porcentajes se solapan. Las sondas no se cargaron en las tandas de caudal.

### Un experimento con el historial de Usage

El Kernel conserva las últimas 10.000 muestras de latencia por tabla y descarta las que superan la edad máxima. El código actual enumera los identificadores que sobran al calcular la fecha máxima eliminada y vuelve a enumerarlos al borrar. Probamos en SQLite 3.51.3 en memoria una alternativa que busca una vez el identificador de la primera fila que sobra. Usa ese límite para borrar por rango y el índice de tiempo para descartar las muestras antiguas. Calcula ambos límites antes de borrar.

Comparamos las filas conservadas y la fecha máxima eliminada en diez casos, incluidos huecos en los identificadores, fechas desordenadas y límites que se solapan. Ambos métodos coincidieron. En cinco casos medimos 42 rondas alternando el orden, descartamos dos de calentamiento y deshicimos la transacción después de cada operación. Con 10.200 filas y 200 por eliminar, la mediana cayó de 504 a 101 µs por operación de limpieza. Con 10.000 filas y ninguna por eliminar pasó de 354 a 57 µs. Estos tiempos son por lote. El experimento excluye la escritura del indicador de retención y la confirmación de la transacción. Las tandas HTTP mantienen la limpieza original.

## Cómo medimos las lecturas

Usamos Docker Linux arm64 sin red externa, Rust 1.95 en modo release, Wasmtime 48.0.11, k6 2.4.0, Hono 4.13.19 y Next.js 16.4.6. El servidor usó las CPU 0 a 5 y k6 las 6 a 8. Un Kernel atendió a seis apps con un worker por app salvo en las pruebas con dos. El Kernel usó UID 10001 y los workers UID 10002. Next.js arrancó un proceso por app. Ambos leyeron copias de las mismas bases SQLite en memoria.

Cada app recibió tráfico de cuatro clientes. Cada uno esperó la respuesta antes de enviar el siguiente GET. Cuatro de cada cinco lecturas fueron públicas. La quinta rotó entre 48 cuentas de la app. Antes del calentamiento, comprobamos que la ruta de miembros rechazaba con un 401 las peticiones sin sesión. Durante la carga k6 comparó los identificadores y valores de las 20 filas con los de la app y la cuenta correspondientes.

En las [rondas alternas](paired.tsv) mantuvimos ambos servidores activos con copias independientes de las bases. Tras cinco segundos de calentamiento por versión, una sola recibió tráfico en cada bloque de cinco segundos. Cada versión fue primero en seis de las doce rondas. Los porcentajes de cambio son las medianas de las diferencias relativas dentro de cada pareja. Las tareas de fondo de ambos servidores siguieron activas durante estos bloques.

En la [prueba sostenida](results.tsv) arrancamos procesos nuevos para cada tanda. Tras cinco segundos de calentamiento medimos la referencia durante 90 segundos, la versión nueva durante 180, otra vez la referencia durante 90 y Next.js durante 180. La [CPU por lectura](cpu.tsv) suma el tiempo de usuario y sistema de cada grupo de procesos y lo divide por sus lecturas correctas. Cada comparación usa un control de la misma sesión. La ventana de CPU de Konae incluye tres segundos para vaciar la cola de Usage. k6 excluye esa espera.

El [desglose](details.tsv) muestra el caudal y los percentiles por app, tipo de acceso y ventana de 30 segundos. Las [muestras de Usage](usage.tsv) contienen las últimas 5000 invocaciones de cada app. La suma de RSS de los procesos puede contar varias veces páginas compartidas.

## Comprobaciones y reproducción

Pasaron 475 pruebas del Kernel en Linux. De las 20 omitidas por defecto en esa selección ejecutamos siete con el worker real en modo de desarrollo. Las siete pasaron. También comprobamos la compilación de la CLI y sus pruebas con `cargo check --release --locked --offline -p konae --tests`.

Una prueba confirma que el host y el identificador de la app apuntan a la misma publicación. Sustituye una ruta anónima por una que exige sesión sin cambiar la versión del artefacto. El lector original aún ve la declaración anterior, pero el Kernel comprueba la nueva y devuelve 401. Otra prueba comprueba que cambiar la visibilidad de una app no cambia las referencias de las demás.

Desde la raíz del repositorio, con nueve CPU disponibles en Docker, ejecuta la carga estándar de tres minutos en cada revisión. La referencia es `f41a18ae` y la versión con el registro compartido es `23d9757a`.

```sh
out=$(mktemp -d)
bash spikes/functions-performance/concurrency/k6/docker.sh "$out/reads" --reads
```

El comando ejecuta las tandas de lectura de Konae y Next.js. Los controles de 90 segundos, los bloques alternos, el recuento de asignaciones y la prueba de las copias se ejecutaron aparte.
