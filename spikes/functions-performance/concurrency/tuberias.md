# Cuánto ahorra leer las respuestas del worker sin un hilo intermedio

Al leer directamente de la tubería, el supervisor pasó de cuatro a dos cambios de contexto por invocación con 20 filas. En 24 rondas con el mismo componente de StarlingMonkey, el tiempo de una invocación bajó un 2,4 % con 20 filas, un 8,1 % con 1.000 filas cortas y un 18,6 % con 200 filas largas. La prueba incluye una acción con respuesta fija.

Con 200 filas y sesión, las lecturas HTTP por segundo subieron un 9,0 % por ronda frente a la versión anterior. Konae ganó en 15 de 18 rondas y alcanzó el 71,1 % del caudal de Next.js. Sin sesión ganó en 9 de 18 y el caudal apenas cambió.

## Qué cambia en el supervisor

Antes, un hilo por worker leía la salida estándar, decodificaba cada mensaje e intentaba entregarlo por un canal de cuatro posiciones. El hilo que invocaba la Function esperaba en ese canal. Para una lectura con una acción, el supervisor recibía dos mensajes del worker. El primero pedía la acción y el segundo devolvía la respuesta HTTP.

Ahora el [supervisor](../../../kernel-rs/functions-executor/src/supervisor.rs) espera directamente en la tubería con `poll`. La salida del worker funciona en modo no bloqueante. El hilo que recoge los diagnósticos de stderr sigue activo. El supervisor comprueba el plazo, la cancelación y la memoria en cada vuelta. Espera como máximo 5 ms por intento, igual que con el canal. La tubería conserva su capacidad original.

El [lector de tramas](../../../kernel-rs/functions-executor/src/protocol.rs) conserva la cabecera y la parte recibida del mensaje si la tubería se queda sin datos. Valida la longitud y el marcador binario antes de reservar el cuerpo. Si la petición vence, el supervisor puede terminar de leer esa misma respuesta durante los 100 ms de gracia. Para reutilizar el worker exige que la respuesta corresponda a la petición cancelada. Si el worker no responde, lo retira.

El cambio conserva el protocolo, las comprobaciones de identidad y secuencia y la instancia de Wasmtime nueva por petición. No reduce el tamaño de los datos enviados. En la prueba de 200 filas, el cuerpo de 214.001 bytes sigue viajando hacia el worker dentro del resultado de la acción y vuelve al supervisor dentro de la respuesta.

## Qué medí antes de elegir

El [primer experimento](tuberias-variantes.tsv) alternó cuatro versiones durante 16 rondas con el mismo binario de StarlingMonkey y el mismo componente nativo de Hono. La tabla muestra la mediana de la diferencia de tiempo por ronda frente a `22febb12`. Un valor negativo indica menos tiempo.

| Prototipo | 20 filas, 2.841 B | 1.000 filas, 62.001 B | 200 filas, 214.001 B |
| --- | ---: | ---: | ---: |
| Lectura directa | −4,8 % | −11,6 % | −10,5 % |
| Dos tuberías de 256 KiB | −2,0 % | −6,0 % | −7,9 % |
| Ambos cambios | −4,1 % | −5,9 % | −12,6 % |

Con 200 filas, ampliar las tuberías de 64 a 256 KiB redujo de 7,59 a 2 las llamadas de escritura del supervisor por petición. Al combinarlo con la lectura directa, la mediana del p95 de los bloques subió de 2,30 a 2,90 ms frente a la lectura directa sola. Mantuve las tuberías originales. La implementación final vuelve a comprobar el presupuesto después de cada fragmento parcial. El prototipo seguía leyendo mientras hubiera datos disponibles.

## Cuánto tarda una lectura por la tubería

Comparé la versión final con el supervisor anterior en 24 rondas por tamaño. Usé el mismo worker y el mismo componente nativo para las dos versiones. El [worker completo](tuberias-worker.tsv) ejecuta Hono, crea una instancia por petición y llama a una acción que devuelve filas fijas. El [proceso de eco](tuberias-eco.tsv) sustituye ese worker por un proceso de Rust que pide la misma acción y devuelve las filas. El eco incluye la copia de las filas, los controles de protocolo, la conversión de JSON y la comunicación entre procesos. Los dos ensayos excluyen SQLite, autenticación y HTTP.

| Proceso | Filas | Antes, µs | Ahora, µs | Cambio por ronda | Victorias | Cambios de contexto del supervisor |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Eco | 20 | 108,8 | 85,9 | −20,4 % | 24/24 | 4,00 → 2,00 |
| Eco | 1.000 | 496,3 | 407,8 | −18,5 % | 24/24 | 5,00 → 2,99 |
| Eco | 200 | 847,4 | 598,1 | −30,4 % | 24/24 | 9,48 → 7,43 |
| StarlingMonkey | 20 | 638,1 | 629,2 | −2,4 % | 16/24 | 4,00 → 2,00 |
| StarlingMonkey | 1.000 | 1.851,0 | 1.672,5 | −8,1 % | 18/24 | 5,00 → 2,91 |
| StarlingMonkey | 200 | 2.701,0 | 2.154,2 | −18,6 % | 20/24 | 9,41 → 7,06 |

Las dos series usan procesos distintos. Restar sus tiempos no permite aislar el coste de JavaScript. Cada bloque de StarlingMonkey mide 260, 70 y 65 invocaciones para 20, 1.000 y 200 filas, respectivamente. El eco mide 900, 130 y 110.

La versión de eco ganó en las 24 rondas de cada tamaño. Con 200 filas bajó de 847 a 598 µs. Los procesos escribieron la misma cantidad de datos con las dos versiones. El cambio ahorra dos cambios de contexto del supervisor por petición y evita transferir objetos ya decodificados entre hilos. Las mediciones no separan el coste de cada uno de esos efectos.

La máquina varió durante las pruebas. Con 200 filas y StarlingMonkey, la mediana de la referencia osciló entre 2,22 y 6,50 ms por bloque. En la mitad central de las rondas, el ahorro de tiempo estuvo entre el 11,2 % y el 24,3 %. Con 20 filas, ese intervalo fue desde un ahorro del 10,4 % hasta un empeoramiento del 5,3 %.

## Lecturas HTTP frente a Next.js

El cliente verificó 162.000 lecturas en [18 rondas por tamaño](tuberias.tsv). Cada ronda incluyó 1.200 lecturas por servidor y acceso con 20 filas, y 300 con 200 filas. Las dos últimas columnas comparan el caudal de la versión final con cada referencia en la misma ronda.

| Filas | Acceso | Antes/s | Ahora/s | Next.js/s | p95 de Konae antes y ahora, ms | Cambio | Fracción de Next.js |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 20 | Público | 2.550 | 2.534 | 4.763 | 4,92 → 6,97 | +2,0 % | 50,9 % |
| 20 | Con sesión | 2.492 | 2.349 | 4.003 | 6,83 → 5,61 | +5,7 % | 61,0 % |
| 200 | Público | 920 | 898 | 1.645 | 15,02 → 15,80 | +0,2 % | 51,9 % |
| 200 | Con sesión | 741 | 878 | 1.258 | 16,01 → 12,90 | +9,0 % | 71,1 % |

Las tasas de cada columna son medianas independientes. Dividirlas puede dar un cambio distinto al que se observa al comparar dos servidores en la misma ronda. Con 20 filas y sesión, la mediana del caudal bajó de 2.492 a 2.349 lecturas por segundo, pero la versión nueva ganó 12 de 18 rondas y la mediana de los cambios fue del +5,7 %.

Con 200 filas y sesión también bajó la CPU del Kernel por lectura en las 18 rondas, un 10,1 % como mediana. Con acceso público bajó un 8,1 % y el p95 global empeoró de 15,02 a 15,80 ms. La CPU se calcula a partir de los contadores de proceso en `/proc`, con resolución de 10 ms repartidos entre las lecturas de cada bloque.

## Segunda serie de 20 filas

Repetí la prueba de 20 filas porque el p95 de las lecturas públicas subió de 4,92 a 6,97 ms. La versión nueva llegó a 22,1 ms en el bloque 17 y ganó en p95 en 9 de los 18 bloques. La mediana del cambio por bloque fue del +0,45 %.

En la [segunda serie](tuberias-repeticion.tsv) dupliqué las lecturas de cada bloque a 2.400 e invertí el orden de arranque de los Kernels. Fueron 12 rondas, otras 172.800 lecturas verificadas.

| Acceso | Antes/s | Ahora/s | Next.js/s | p95 de Konae antes y ahora, ms | Cambio | Fracción de Next.js |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Público | 2.260 | 2.297 | 3.782 | 5,74 → 5,96 | +6,8 % | 64,1 % |
| Con sesión | 2.266 | 2.267 | 3.323 | 6,01 → 6,54 | −1,4 % | 63,3 % |

Con bloques más largos, la subida del p95 público se redujo a 0,22 ms. El caudal público mejoró en 7 de 12 rondas, pero la diferencia cambió de signo al separar las rondas pares e impares. Con sesión, el caudal cayó un 1,4 % y el p95 subió de 6,01 a 6,54 ms. Las dos series de 20 filas no demuestran una mejora estable en HTTP. El resultado más consistente fue la reducción de tiempo en el proceso de eco. Entre las pruebas HTTP destacó la de 200 filas con sesión.

## Cómo repetir la comparación

Usé Linux arm64 en Docker, Rust 1.91.1 en release, Wasmtime 38.0.4, Hono 4.13.19 con TrieRouter, Node 26.0.0 y Next.js 16.4.6 con `next start`. Alterné el orden de las variantes y lo invertí en las rondas impares. Cada comparación por pares usa la mediana de los cambios relativos dentro de una misma ronda.

En las pruebas sin HTTP, cada bloque arranca un worker y descarta las primeras 12 peticiones de cada tamaño. El cliente compara el estado y todos los bytes del cuerpo. El tiempo incluye clonar las filas en Rust para responder a la acción. Los percentiles son los valores de la posición entera de cada percentil en los tiempos ordenados del bloque, empezando en cero. Las tablas resumen los bloques por su mediana. Medí los cambios de contexto voluntarios e involuntarios sumando los contadores de los hilos en `/proc/<pid>/task`. Las lecturas de `/proc/<pid>/io` incluyen las consultas de la propia sonda.

En HTTP, un cliente con ocho conexiones consultó una app con 12.544 filas en SQLite WAL. Cada Kernel contó con cuatro workers con UID 10002. Cada variante tuvo una copia de la base de datos. Para cada tamaño comprobé el mismo SHA-256 del componente nativo en los dos Kernels. Cada ronda alternó el orden de las lecturas públicas y las de 48 sesiones sintéticas. El cliente comprobó el rechazo sin sesión y validó todas las filas. Los calentamientos quedan fuera del recuento. El caudal de cada servidor es la mediana de sus rondas. El p95 agrupa las peticiones del mismo tamaño y acceso.

## Respuestas parciales y aislamiento

Las pruebas de protocolo cortan dos mensajes consecutivos en todas las posiciones posibles. Incluyen una escritura binaria, una cabecera fragmentada, una espera sin datos, un cierre con datos pendientes y longitudes inválidas. Otra prueba con un proceso auxiliar fuerza el vencimiento a los 80 ms en nueve puntos de una respuesta. El proceso termina de escribir cuando recibe la cancelación. Las nueve veces, el mismo proceso atendió la petición siguiente y devolvió el usuario correcto. Cuando dejó de responder, el supervisor lo retiró en 182 ms desde el inicio de la petición, incluidos los 100 ms de gracia.

En Docker pasaron 40 pruebas del ejecutor, 20 de deno_core y 15 seleccionadas de StarlingMonkey. Una prueba de deno_core requiere delegación de cgroups y quedó sin ejecutar. La prueba de subida por fragmentos verificó 100.000.000 bytes. Las pruebas de aislamiento incluyeron cambios de usuario, errores del handler y restauración de la memoria después de modificar páginas dispersas y contiguas.
