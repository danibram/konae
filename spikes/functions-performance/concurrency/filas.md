# Cuánto cuesta pasar filas de Rust a JavaScript

La versión que llevé a la PR redujo el tiempo de una invocación completa del worker un 7,3 % con 200 filas de texto y un 18,7 % con 1.000. En ambos tamaños ganó las 16 rondas con el mismo componente compilado. Una respuesta grande con enteros y texto tardó un 2,6 % más. Las 352.000 lecturas HTTP de las dos comparaciones no demuestran una mejora general de caudal frente a Next.js.

El Kernel escribe la respuesta de una acción como JSON en la tubería del worker. El worker de StarlingMonkey volvía a construir un árbol de `serde_json::Value` para serializarlo otra vez. JavaScript llamaba después a `JSON.parse`. Medí si podíamos eliminar la reconstrucción en Rust y conservar el mismo resultado en JavaScript.

## Qué puede pasar directamente

La versión final solo busca filas de texto en mensajes de al menos 8 KiB. La variante de texto usa Serde para comprobar el mensaje y recorrer las filas sin reservar un objeto por cada una. Acepta una lista de objetos con claves únicas en orden ascendente y valores de texto sin escapes. Conserva el envoltorio `Ok` con los datos validados. Si el mensaje tiene otra forma, usa la ruta anterior. El worker sigue comprobando la identidad de la petición y la secuencia de la operación. Los errores y las cancelaciones siguen la misma ruta que antes.

El adaptador no almacena filas entre peticiones. Cada invocación usa un Store y una instancia nuevos. El formato del protocolo, el componente de la Function y el preparador se mantienen. El runner deno_core sigue recibiendo los valores de Rust que necesita para llamar a V8.

Probé también una variante general que deserializa la respuesta de una operación directamente en una estructura de Rust. Evita el paso intermedio de Serde para elegir el tipo de mensaje, pero crea un `Value` por campo.

### Por qué descarté el primer prototipo

El primer intento reenviaba cualquier valor válido para `RawValue`. Con una serie de 10.000 cocientes de enteros entre 97, 872 representaciones decimales diferían de la ruta anterior. Por ejemplo, el lector anterior devolvía `0.12371134020618556` y el prototipo enviaba `0.12371134020618557`. También admitía un sustituto Unicode aislado, un exponente fuera de rango y un nivel de anidación que el protocolo rechazaba. Excluí ese prototipo de las series finales. La versión revisada coincidió con el lector original en los 10.000 decimales y rechazó los mismos nueve mensajes de prueba. Una fila con un número o un escape conserva la conversión anterior.

## Conversión en el worker

En un solo proceso medí cuánto tarda el worker en leer una trama en memoria y producir la cadena que recibe JavaScript. Esta prueba compara las tres variantes iniciales sin umbral. El orden rota y se invierte entre bloques. Cada conversión debe devolver exactamente los mismos bytes. La tabla muestra la mediana de 24 tiempos medios por bloque en microsegundos. El cambio es la mediana de los porcentajes calculados por pares. La ruta de texto ganó los 24 pares de cada tamaño.

| Filas | Bytes con `Ok` | Conversiones por bloque | Referencia | General | Texto | Cambio de texto |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 20 | 2.848 | 1.500 | 8,93 | 6,80 | 1,70 | −81,0 % |
| 200 | 214.008 | 65 | 219,78 | 198,51 | 43,81 | −80,0 % |
| 1.000 | 62.008 | 30 | 369,69 | 240,25 | 51,53 | −86,0 % |

Las 200 filas contienen 1.024 caracteres de relleno cada una. Las 1.000 filas contienen 16. El tiempo de construir el árbol también depende del número de campos.

## Un mismo componente para los cuatro runners

La [prueba del worker](filas-worker.tsv) usa el mismo componente nativo de Hono y verifica que las cuatro versiones del runner declaran el mismo destino de Wasmtime. El supervisor devuelve filas fijas a través de la tubería. Mido la invocación completa, con la creación y la destrucción de la instancia, JavaScript y la respuesta. Esta prueba excluye HTTP, autenticación y SQLite.

Una primera serie de 18 rondas con tres runners mostró que la variante de texto tardaba un 4,1 % más en una respuesta mixta de 5.981 bytes. Elegí 8 KiB para evitar la prueba de formato en las respuestas pequeñas. También cambié el orden de validación para que Serde pueda descartar una fila numérica antes de recorrer toda la trama para comprobar el UTF-8. Repetí con las cuatro versiones y añadí una respuesta mixta de 157.891 bytes.

Cada tanda descarta cinco ciclos y comprueba el estado 200 y todos los bytes de cada respuesta. Los cuatro procesos se mantienen vivos durante 16 rondas con orden rotatorio y alterno. La tabla muestra la mediana de las medianas de cada tanda. Las dos últimas columnas comparan la versión con umbral y la referencia por pares.

| Filas | Contenido | Referencia, µs | General, µs | Texto, µs | Con umbral, µs | Cambio | Tandas más rápidas |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 20 | Texto | 651 | 641 | 643 | 644 | −0,9 % | 10/16 |
| 200 | Texto | 2.452 | 2.497 | 2.351 | 2.234 | −7,3 % | 16/16 |
| 1.000 | Texto | 2.112 | 1.952 | 1.721 | 1.734 | −18,7 % | 16/16 |
| 200 | Entero y cadena con escape | 858 | 805 | 835 | 865 | −1,5 % | 10/16 |
| 200 | Entero y cadena larga | 1.921 | 1.970 | 2.014 | 1.953 | +2,6 % | 4/16 |

La variante con umbral ganó todas las rondas en los dos tamaños grandes de texto. En la respuesta mixta grande, la detección seguida del análisis habitual todavía cuesta tiempo. Los 8 KiB son una decisión de implementación y no cambian los límites de las Functions.

## Primera comparación HTTP sin umbral

En la primera serie medí 225.280 lecturas con ocho clientes en una app sobre Linux arm64. Cada versión de Konae tiene cuatro workers con UID 10002 y su propia caché de compilación. Las tres usan el mismo Kernel, el mismo preparador y el mismo módulo de Hono 4.13.19 con TrieRouter. Next.js 16.4.6 corre con Node 26.0.0 en modo producción y usa el mismo handler y una copia de la base de datos. Cada servidor recibe su tanda por separado.

SQLite tiene 12.544 filas repartidas entre un ámbito público y 48 cuentas. El cliente rota las sesiones, comprueba el rechazo sin sesión y compara las filas recibidas en cada respuesta. El orden de los servidores rota y se invierte en rondas impares. El cliente alterna también el orden de los dos tipos de acceso.

El [detalle por ronda](filas-inicial.tsv) contiene 16 tandas por combinación de servidor, acceso y tamaño. Para 20 filas descarté 48 calentamientos y medí 1.400 lecturas por tanda. Para 200 filas descarté 16 y medí 360. La tabla muestra la mediana del caudal de las tandas y el p95 de todas las latencias de cada caso. Compara los servidores dentro de cada serie, ya que la carga de la máquina varió.

| Filas | Runner | Públicas/s | p95, ms | Con sesión/s | p95, ms |
| ---: | --- | ---: | ---: | ---: | ---: |
| 20 | Referencia | 2.887 | 4,07 | 2.740 | 4,58 |
| 20 | General | 2.864 | 4,11 | 2.581 | 5,35 |
| 20 | Texto | 2.976 | 4,70 | 2.714 | 4,44 |
| 20 | Next.js | 5.028 | 3,34 | 4.470 | 3,44 |
| 200 | Referencia | 675 | 23,66 | 676 | 17,18 |
| 200 | General | 686 | 24,77 | 685 | 18,91 |
| 200 | Texto | 712 | 19,64 | 696 | 17,46 |
| 200 | Next.js | 1.329 | 17,61 | 1.066 | 15,19 |

Con 200 filas, la variante de texto ganó 10 de las 16 rondas públicas y 9 con sesión frente a la referencia. La mediana de la diferencia por ronda fue del +4,5 % y del +3,2 %. El p95 público bajó 4,02 ms. Con sesión subió 0,28 ms. Konae alcanzó el 54 % del caudal mediano de Next.js en públicas y el 65 % con sesión.

Con 20 filas, la variante de texto ganó 7 rondas públicas y 8 con sesión. La mediana de la diferencia por ronda fue del −2,1 % y del +1,7 %. El p95 público empeoró 0,63 ms. Al dividir las medianas de caudal en vez de comparar cada ronda, los cambios fueron del +3,1 % y del −0,9 %. La variación entre rondas impide afirmar que haya una mejora de caudal para estas respuestas pequeñas.

El [análisis por pares](filas-inicial-pares.tsv) compara cada variante con la referencia en la misma ronda. `old` identifica la referencia, `general` la estructura de Rust y `rowsrunner` la ruta de texto. La CPU de los cuatro workers por lectura, medida con los contadores de `/proc`, bajó un 3,4 % en las lecturas públicas de 200 filas y un 2,6 % con sesión. El coste del Kernel se mide aparte.
## Comprobación HTTP de la versión con umbral

Volví a medir el binario que incluye el umbral de 8 KiB con el mismo Kernel, preparador, cliente y configuración de SQLite. Alterné la referencia, la versión con umbral y Next.js durante 12 rondas de cada tamaño. El cliente verificó 126.720 lecturas adicionales. Los tiempos de cada ronda están en [filas.tsv](filas.tsv) y las comparaciones en [filas-pares.tsv](filas-pares.tsv).

| Filas | Runner | Públicas/s | p95, ms | Con sesión/s | p95, ms |
| ---: | --- | ---: | ---: | ---: | ---: |
| 20 | Referencia | 1.153 | 17,20 | 1.255 | 13,54 |
| 20 | Con umbral | 1.104 | 15,75 | 1.035 | 13,78 |
| 20 | Next.js | 1.555 | 14,59 | 1.482 | 14,73 |
| 200 | Referencia | 364 | 50,56 | 382 | 46,05 |
| 200 | Con umbral | 439 | 44,82 | 435 | 51,91 |
| 200 | Next.js | 558 | 40,37 | 453 | 44,93 |

En las lecturas públicas de 200 filas, la mediana de la diferencia por ronda fue del +8,5 % frente a la referencia. La versión con umbral ganó 7 de 12 rondas. Con sesión ganó 5 y la mediana fue del −4,1 %. El p95 público bajó de 50,56 a 44,82 ms y el de sesión subió de 46,05 a 51,91 ms.

La máquina se ralentizó durante esta serie. Next.js pasó de 1.587 lecturas públicas por segundo en la segunda ronda a 255 en la última. Con sesión, dividir las medianas de Konae y Next.js da un 96 % y la mediana de las proporciones por ronda da un 80 %. Konae superó a Next.js en 2 de las 12 rondas con sesión. Estas diferencias impiden concluir que ambos servidores rindan igual.

Con 20 filas, los mensajes se quedan por debajo de 8 KiB y siguen la ruta anterior. La mediana por ronda bajó un 0,7 % en públicas y un 2,0 % con sesión. Las medianas de caudal quedaron en el 71 % y el 70 % de las de Next.js respectivamente. Al dividir las medianas de las lecturas con sesión, la pérdida respecto a la referencia de Konae llega al 17,6 %. El p95 público mejoró 1,45 ms y el de sesión empeoró 0,24 ms.

## Comprobaciones

Usé el mismo contrato web en deno_core y StarlingMonkey. Las pruebas del protocolo cubren el orden y la duplicación de claves, los valores escapados, los mensajes incompletos y el rechazo de una variante interna enviada por la tubería. Otra prueba devuelve la identidad del actor y texto Unicode desde una acción, envía las filas a otra y comprueba el estado después de un error del handler.
