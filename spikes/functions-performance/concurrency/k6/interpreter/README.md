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
