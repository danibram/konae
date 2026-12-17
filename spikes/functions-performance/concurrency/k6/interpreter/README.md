# El intérprete de SpiderMonkey en las lecturas de Functions

## Qué ejecuta una lectura

En una petición pública de Hono contamos 6.480 pasos del intérprete entre la entrada al handler y la entrega del cuerpo. La acción simulada devolvió 20 filas. Una sonda en siete instrucciones Wasm `br_table` registró todos los pasos en una sola tabla de 206 destinos. Una segunda sonda registró el código de operación antes de la consulta en memoria y el índice después de la consulta. Ambas registraron la misma secuencia de destinos.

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
