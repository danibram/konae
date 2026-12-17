# El intérprete de SpiderMonkey en las lecturas de Functions

Los ocho saltos ahorraron tiempo en el worker aislado de Hono. Con seis apps y k6, la mediana del cambio de caudal fue del +2,14 % al alternar las versiones y del +0,05 % al medirlas a la vez. En otra Function subió el coste de CPU. La PR conserva el preparador original y guarda la variante como parche experimental.

Con 24 clientes durante 90 segundos, la versión original sirvió 5.878,5 lecturas/s, la candidata 5.974,7 y Next.js 8.269,1. Las tres tandas terminaron sin errores. La diferencia del 1,6 % entre las dos tandas de Konae es menor que la variación dentro de cada una. En los últimos 30 segundos, la [referencia](restored/details.tsv) sirvió 5.824 lecturas/s y la [candidata](sustained/details.tsv) 5.822.

Ninguna versión sostuvo las 12.000 lecturas/s solicitadas. Con esa tasa de llegada, Konae devolvió 205.880 respuestas 503 en la referencia y 196.056 con el parche. Next.js completó 10.372,6 lecturas/s y k6 dejó 48.394 iteraciones sin iniciar.

## Qué ejecuta una lectura

En una petición pública de Hono contamos 6.480 pasos del intérprete durante la ejecución del componente. La acción simulada devolvió 20 filas. Una sonda en siete instrucciones Wasm `br_table` registró todos los pasos en una sola tabla de 206 destinos. Una segunda sonda registró el código de operación antes de la consulta en memoria y el índice después de la consulta. Ambas registraron la misma secuencia de destinos.

La [traza por instrucción](dispatch.tsv) contiene 133 códigos y 124 índices distintos. Usamos los nombres de [SpiderMonkey 147.0.4 para StarlingMonkey](https://raw.githubusercontent.com/bytecodealliance/firefox/FIREFOX_147_0_4_RELEASE_STARLING/js/src/vm/Opcodes.h). La frecuencia mide cuántas veces aparece una instrucción. No mide su coste de CPU.

| Índice en la tabla | Instrucción o familia | Pasos |
| ---: | --- | ---: |
| 6 | Pop | 816 |
| 140 | GetLocal | 781 |
| 1 | JumpTarget | 489 |
| 100 | Call y cinco variantes | 340 |
| 133 | InitLexical | 305 |
| 86 | GetProp | 255 |
| 127 | GetAliasedVar | 224 |
| 5 | Undefined | 207 |

Los ocho índices suman 3.417 pasos, el 52,7 %. En la variante `t8`, el preparador añade 70 bytes de código al componente. Después de la consulta en memoria, guarda el índice en una variable local de Wasm y lo compara con esos ocho valores. Cada coincidencia salta a la profundidad que indica la tabla. El resto sigue por la instrucción original, incluido el destino por defecto. El cambio conserva la consulta dinámica del motor, que también gestiona las interrupciones.

## Worker aislado

El supervisor llama al worker por el protocolo de producción. Comprueba el nombre de la acción, el estado HTTP y el cuerpo completo. Cada petición usa un Store y una instancia nuevos. El reloj incluye la comunicación con el supervisor y la respuesta simulada de la acción. Excluye la red, el Kernel y SQLite. Retiramos las sondas antes de medir.

En [100 rondas de 181 lecturas por variante](paired.tsv), la mediana de las medianas de cada bloque pasó de 286,3 a 262,5 µs. La mediana del cambio relativo dentro de cada pareja fue del −7,79 %. La variante ganó en 89 rondas. Un segundo proceso con el componente original idéntico, `refA`, ganó en 62 rondas con un cambio del −1,53 %. Alternamos y rotamos el orden tras dos rondas de calentamiento.

La serie `first` compara la sustitución de la tabla, la unión de instrucciones consecutivas y los saltos antes de consultar la memoria. La serie `second` varía el número de saltos antes de la consulta y después de ella. Las variantes `t` guardan el resultado de la consulta en una variable nueva. Escogimos ocho comparaciones para HTTP. Añadir seis más solo cambió la mediana del −7,79 % al −8,04 % en esta carga.

## Qué cambia al incluir HTTP y SQLite

Ejecutamos dos Kernels con copias de las mismas seis apps. Para cada comparación hicimos dos series de ocho parejas. En la segunda serie intercambiamos el orden de arranque, el directorio de datos y el usuario Linux de los workers. k6 comprobó las 20 filas de cada respuesta. Las 932.264 lecturas de los bloques medidos fueron correctas.

| Prueba | Lecturas/s originales | Lecturas/s con ocho saltos | Cambio por pareja | Parejas con más lecturas/s | Cambio de CPU del worker por lectura |
| --- | ---: | ---: | ---: | ---: | ---: |
| [Alternando bloques de 4 s](http.tsv) | 4.634,0 | 4.645,4 | +2,14 % | 9 de 16 | −5,92 % |
| [Dos Kernels a la vez, bloques de 5 s](shared.tsv) | 2.253,0 | 2.240,1 | +0,05 % | 8 de 16 | −0,28 % |

Las columnas de lecturas/s muestran la mediana de cada versión. Para los porcentajes calculamos primero el cambio relativo dentro de cada pareja y después la mediana. En los bloques alternos, cada Kernel recibió 24 clientes por turno. El cambio de caudal pasó del −2,10 % en la primera serie al +5,34 % al invertir los grupos. La referencia osciló entre 2.966 y 5.605 lecturas/s.

En la prueba simultánea, cada Kernel recibió 12 clientes y compartió las seis CPU con el otro. Las tasas de la tabla son por Kernel. El cambio de caudal fue del −0,24 % y del +0,41 % por serie. Comprobamos en `/proc/locks` que los dos Kernels tenían abiertos componentes compilados distintos. Esta prueba reduce el efecto de las variaciones de carga del equipo, aunque los dos procesos compiten por CPU. Ninguna de las dos comparaciones demuestra que los ocho saltos aumenten el caudal HTTP de forma repetible.

## Cómo probar el cambio

El [parche experimental](interpreter.patch) contiene la transformación del preparador y una prueba sobre el motor que distribuye ComponentizeJS 0.21.0. Desde la raíz de la PR se puede comprobar con `git apply --check spikes/functions-performance/concurrency/k6/interpreter/interpreter.patch`. Al aplicarlo y recompilar el preparador cambia la huella de construcción, así que el Kernel prepara otros componentes. El runner y el contrato de las Functions siguen iguales.

## Comprobación con los componentes de la caché HTTP

Volvimos a medir el worker aislado con los archivos nativos que el Kernel había guardado en caché. Los tres archivos de la candidata tenían la misma sección de código máquina `.text` que la versión preparada para las pruebas de aislamiento. La referencia tenía código distinto. Medimos el tiempo de respuesta con el reloj del supervisor y la CPU del worker con los contadores de `schedstat` de sus hilos antes y después de cada bloque.

En [100 parejas de 181 lecturas por archivo](cached.tsv), el cambio mediano de CPU frente al original fue del −4,39 % y del −1,70 % en los dos archivos de la comparativa entre Kernels. En el archivo de la prueba contra Next.js fue del −2,45 %. Este último ganó en 68 parejas. La latencia mediana de ese archivo bajó un 3,86 % por pareja. El ahorro del worker aislado depende del proceso y de la ejecución.

En una [segunda Function](records.mjs), la respuesta de la acción se indexa en un `Map` y el handler calcula un hash de los valores antes de devolver las mismas filas. Comprueba el hash y falla si conserva el estado de una petición anterior. En 64 parejas de 101 lecturas, la candidata gastó un 2,39 % más de CPU por pareja y tardó un 1,47 % más. Solo ahorró CPU en 22 de las 64 parejas. Los ocho destinos que elegimos a partir de Hono no aceleran cualquier programa JavaScript.

## Seis apps contra Next.js

Tras cinco segundos de calentamiento, cuatro clientes por app esperaron cada respuesta antes de pedir la siguiente lectura durante 90 segundos.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 de correctas en ms | Worker en µs | Kernel en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Next.js](sustained/results.tsv) | 8.269,1 | 744.336 | 0 | 0 | 7,99 | N/A | N/A |
| [Konae con ocho saltos](sustained/results.tsv) | 5.974,7 | 537.744 | 0 | 0 | 7,79 | 644,6 | 280,1 |
| [Konae original](restored/results.tsv) | 5.878,5 | 529.118 | 0 | 0 | 7,79 | 656,2 | 284,8 |

Con una tasa programada de 12.000 lecturas/s, k6 reservó 96 clientes por app durante 30 segundos. Las iteraciones sin iniciar nunca llegaron al servidor. k6 marca como fallida cualquier tanda con errores HTTP, filas incorrectas o iteraciones omitidas.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 de correctas en ms | Worker en µs | Kernel en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Konae con ocho saltos](fixed/results.tsv) | 4.845,6 | 145.514 | 196.056 | 18.463 | 48,94 | 709,7 | 420,7 |
| [Next.js](fixed/results.tsv) | 10.372,6 | 311.631 | 0 | 48.394 | 87,84 | N/A | N/A |
| [Konae original](restored-rate/results.tsv) | 4.539,7 | 136.263 | 205.880 | 17.867 | 49,62 | 734,1 | 444,1 |

Las tandas largas corresponden a momentos distintos. Medimos Next.js, la candidata y, después de las pruebas a ritmo fijo y del worker aislado, la versión original. Las parejas de bloques cortos permiten comparar el cambio del intérprete con menos tiempo entre mediciones.

La CPU por lectura correcta incluye las peticiones rechazadas y los tres segundos posteriores a la carga en los que Usage guarda las últimas muestras. k6 excluye esa espera al calcular el caudal. Los contadores del Kernel y del worker están en las tablas de la [candidata con 24 clientes](sustained/cpu.tsv), la [candidata a ritmo fijo](fixed/cpu.tsv), la [referencia con 24 clientes](restored/cpu.tsv) y la [referencia a ritmo fijo](restored-rate/cpu.tsv).

## Dónde se acumula la espera

Con el parche y [24 clientes](sustained/usage-outcomes.tsv), la mediana de espera en cola por app estuvo entre 1,00 y 1,07 ms. Con [12.000 llegadas/s programadas](fixed/usage-outcomes.tsv), la mediana de las lecturas aceptadas subió a 5,87-6,39 ms en cola y 1,30-1,37 ms en ejecución. Son las últimas 5.000 muestras de Usage por app, separadas por resultado. Las respuestas 503 no entran en las medianas de las lecturas aceptadas.

El [coste del worker con 24 clientes](sustained/costs.tsv) fue de 645 µs de CPU por lectura. Los hilos de esos workers acumularon otros 669 µs por lectura esperando a que Linux les asignara CPU. La espera del planificador y la cola de Functions miden intervalos distintos y pueden solaparse entre peticiones. El Kernel consumió 280 µs de CPU por lectura. Con las seis CPU al 100 %, sostener 12.000 lecturas/s exigiría pasar de 925 a 500 µs de CPU total por lectura.

## Entorno y aislamiento

Ejecutamos k6 2.4.0 en Docker Linux arm64 sin red externa. El servidor usó las CPU 0 a 5 y k6 las 6 a 8. Next.js 16.4.6 arrancó un proceso por app. Konae usó Hono 4.13.19, ComponentizeJS 0.21.0, Wasmtime 48.0.11, dos workers por app y mimalloc 2.0.9 en el Kernel. Son ajustes del ensayo. Los límites de la instalación no han cambiado.

Cada app tenía su base SQLite en tmpfs. Antes de medir comprobamos que la ruta privada devolvía 401 sin sesión. Cuatro lecturas de cada cinco fueron públicas. La quinta rotó entre 48 cuentas de la app. Cada respuesta correcta tenía que coincidir byte a byte con las 20 filas esperadas para la app y la cuenta.

Pasaron seis pruebas unitarias del preparador y siete de protocolo. Una de ellas comprueba en el motor fijado que los ocho saltos tienen la misma profundidad que sus entradas en la tabla y que el código anterior y posterior sigue intacto. También pasaron 12 pruebas seleccionadas de integración del runner con el mismo ejecutable que usó k6. Cubren la separación entre usuarios, la restauración de memoria tras un fallo, las acciones asíncronas, la cancelación y la interrupción de un bucle. En esta última prueba el primer usuario escribe su identificador antes del bucle. El segundo usuario recibe su propio identificador en el mismo proceso.

La prueba de interrupción también pasó con el preparador original que conserva la PR.
