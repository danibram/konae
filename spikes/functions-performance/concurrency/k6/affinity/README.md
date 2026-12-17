# Cuánto esperan los workers para ejecutar en Linux

Con seis apps y 24 clientes, pasar de doce workers libres a seis con afinidad fija bajó la espera del planificador de 477 a 102 µs por lectura y mejoró el p95 un 17,8 % en la mediana de ocho parejas. El caudal apenas cambió. La mayor parte de la reducción de espera se obtuvo al usar un worker por app. El cambio del supervisor ahorró dos llamadas al sistema por lectura.

## Comparación por parejas

Ejecutamos cuatro Kernels con copias de las mismas seis apps. Para cada versión había un Kernel con dos workers por app y otro con uno. En los Kernels originales también alternamos la afinidad libre y la fija sin reiniciar procesos. Rotamos e invertimos el orden de las seis configuraciones durante ocho rondas de cuatro segundos por configuración. Cada bloque recibió los 24 clientes por turno. Verificamos las máscaras de CPU, el UID, los límites del proceso y que siguieran los mismos workers tras cada bloque.

Las tasas y los tiempos son las medianas de [ocho bloques por configuración](compare/pairs.tsv). Para calcular [los cambios por pareja](compare/changes.tsv) medimos antes la diferencia porcentual dentro de cada ronda y luego tomamos su mediana. Un valor menor gana en los tiempos y en las llamadas de lectura. En el caudal gana el mayor.

| Servidor | Workers | Afinidad | Correctas/s | p95 en ms | CPU del Kernel en µs | CPU del worker en µs | Espera en µs | Llamadas de lectura |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Original | 12 | Libre | 8.044,0 | 5,60 | 206,2 | 488,4 | 477,1 | 10,73 |
| Original | 12 | Fija | 8.127,4 | 5,39 | 199,7 | 477,0 | 420,3 | 10,73 |
| Original | 6 | Libre | 8.178,9 | 4,61 | 210,6 | 418,4 | 132,7 | 10,71 |
| Original | 6 | Fija | 8.223,3 | 4,45 | 196,8 | 419,2 | 102,5 | 10,72 |
| Con búfer | 12 | Libre | 7.742,9 | 5,83 | 216,0 | 500,5 | 499,2 | 8,72 |
| Con búfer | 6 | Libre | 8.464,0 | 4,36 | 203,7 | 404,0 | 126,7 | 8,71 |

Con el mismo Kernel original, pasar de dos workers por app a uno redujo la espera del planificador un 72,0 % y la CPU del worker un 12,6 % en la mediana de las parejas. El p95 bajó un 14,4 %. El caudal apenas cambió, un +0,10 %. Al fijar esos seis workers a una CPU cada uno, la espera bajó un 78,1 % frente a los doce libres. El p95 mejoró un 17,8 % y el p99 un 23,1 %. El caudal cambió un −1,02 %. Las ocho rondas redujeron la espera y siete mejoraron el p95.

Con doce workers, cambiar solo la afinidad redujo la espera un 8,6 %. Con seis, fijar la CPU en lugar de dejarla libre ahorró un 19,7 % de espera. Linux tuvo menos hilos a la vez listos para ejecutar al reducir el número de workers. Una app con un solo worker también tiene que esperar a que este termine su acción antes de ejecutar la siguiente petición.

Con el búfer, el Kernel hizo dos llamadas de lectura menos por petición en las 16 parejas, una reducción del 18,8 % con doce workers y del 18,7 % con seis. El cambio mediano del caudal fue del −0,83 % y del −1,50 % respectivamente. La versión con búfer ganó cuatro de ocho parejas con doce workers y tres de ocho con seis. Estas muestras no demuestran una mejora de caudal por agrupar las lecturas.

## Cómo se leen los mensajes

En una lectura de Hono, el worker pide una acción y luego envía la respuesta de la Function. Antes, el supervisor leía por separado los cinco bytes iniciales de cada mensaje y su contenido. El [cambio en el supervisor](https://github.com/danibram/konae/commit/889fd4c9) usa un búfer por proceso para recoger ambas partes cuando ya están disponibles. Si el búfer contiene el comienzo del siguiente mensaje, lo consume antes de volver a esperar en `poll`.

La comunicación sigue usando tuberías no bloqueantes. El decodificador comprueba los límites de tamaño antes de reservar el cuerpo. El supervisor mantiene las comprobaciones de memoria, plazo y capacidad de cada petición. El canal de cancelación sigue separado.

Pasaron 45 pruebas unitarias del ejecutor y seis del protocolo JSON. La nueva prueba entrega dos mensajes juntos y tres bytes de la cabecera siguiente. Completa el tercero y cierra el escritor. El supervisor recibe los tres en orden y detecta el cierre. También pasaron 13 pruebas de integración seleccionadas con el runner real, incluidas las de cancelación, límites de respuesta, separación de usuarios y recuperación tras interrumpir un bucle.

## Afinidad y número de workers

Cada app tuvo cuatro clientes de k6. Primero medimos [doce workers](dual/sweep.tsv) y después [seis](single/sweep.tsv). Rotamos las configuraciones en cuatro rondas de cuatro segundos por configuración tras cinco segundos de calentamiento. Los valores son medianas de los cuatro bloques. Durante parte de la serie con doce workers, Docker descargó herramientas de Rust. Usamos estas rondas para elegir qué repetir. La compilación de Rust y las pruebas de integración posteriores terminaron antes de la comparación por parejas.

| Workers | CPU del Kernel | CPU de cada worker | Correctas/s | p95 en ms | CPU del Kernel en µs | CPU del worker en µs | Espera en µs |
| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: |
| 12 | 0 a 5 | 0 a 5 | 5.956,8 | 7,62 | 273,9 | 644,8 | 644,5 |
| 12 | 0 a 5 | Una de seis | 6.049,5 | 7,32 | 265,5 | 629,8 | 557,6 |
| 12 | 0 a 5 | Tres de seis | 5.776,9 | 7,80 | 284,4 | 655,5 | 631,7 |
| 12 | 0 y 1 | 2 a 5 | 5.709,5 | 7,43 | 294,2 | 635,0 | 821,0 |
| 12 | 0 a 5 | Dos de seis | 5.786,8 | 7,88 | 280,7 | 656,0 | 642,3 |
| 12 | 0 a 2 | 2 a 5 | 5.565,9 | 7,64 | 328,2 | 643,8 | 935,4 |
| 12 | 0 y 1 | 0 a 5 | 5.193,9 | 8,96 | 250,3 | 694,0 | 688,6 |
| 12 | 0 y 1 | Una de 2 a 5 | 5.675,0 | 7,31 | 298,3 | 642,7 | 809,2 |
| 6 | 0 a 5 | 0 a 5 | 5.470,6 | 7,46 | 309,0 | 602,4 | 192,3 |
| 6 | 0 a 5 | Una de seis | 6.117,1 | 6,45 | 269,7 | 548,7 | 139,3 |
| 6 | 0 a 5 | Tres de seis | 5.910,6 | 6,92 | 289,4 | 562,7 | 178,7 |
| 6 | 0 y 1 | 2 a 5 | 5.370,1 | 7,30 | 281,8 | 575,9 | 205,3 |

## Qué miden los contadores

Tomamos los contadores de `/proc/<pid>/task/<tid>/schedstat` antes y después de cada bloque. Sumamos el tiempo de todos los hilos de los workers y lo dividimos entre las lecturas correctas. El primer contador mide tiempo en CPU. El segundo mide cuánto tiempo pasaron listos para ejecutar sin recibir CPU. El tercero cuenta los turnos de ejecución. El segundo contador excluye la espera bloqueante en la tubería. Usage registra la cola de la app por separado. Los tiempos de espera pueden solaparse entre peticiones.

Los [669 µs anteriores](../interpreter/sustained/costs.tsv) correspondían al intérprete experimental con doce workers. El [preparador original](../interpreter/restored/costs.tsv) registró 683 µs en aquella sesión. Aquí usamos el preparador original de la PR en todas las variantes. La columna de lecturas del Kernel cuenta todas las llamadas de lectura del proceso en `/proc/<pid>/io`, incluidas las ajenas al canal de los workers. Las respuestas 503 consumen CPU y el divisor solo cuenta las respuestas correctas.

Usamos Docker Linux arm64 sin red externa, Next.js 16.4.6, Hono 4.13.19, Wasmtime 48.0.11 y k6 2.4.0. El servidor usó seis CPU y k6 otras tres. Cada app tenía su base SQLite en tmpfs. Next.js arrancó un proceso por app. Konae usó mimalloc 2.0.9 en el Kernel. Al fijar afinidad asignamos los workers por orden de PID, de forma circular, y verificamos las máscaras de cada hilo. Una CPU asignada a un worker también puede ejecutar otros hilos.

Comprobamos que la ruta privada devolviera 401 sin sesión. Cuatro lecturas de cada cinco fueron públicas. La quinta rotó entre 48 cuentas de cada app. k6 validó las 20 filas de cada respuesta frente a las que correspondían a esa app y a esa cuenta. El proceso de cada worker mantuvo un UID distinto al del Kernel, el límite de escritura de archivos en cero y el límite de procesos en 64. Cada invocación tuvo su propio Store, instancia y estado JavaScript.
