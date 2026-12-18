# Cuánto esperan los workers para ejecutar en Linux

Con seis apps y 24 clientes, pasar de doce workers libres a seis con afinidad fija bajó la espera del planificador de 477 a 102 µs por lectura y mejoró el p95 un 17,8 % en la mediana de ocho parejas. El caudal apenas cambió. La mayor parte de la reducción de espera se obtuvo al usar un worker por app. El cambio del supervisor ahorró dos llamadas al sistema por lectura.

En 90 segundos con 24 clientes, el Kernel de la PR con 16 KiB y doce workers libres completó 8.305 lecturas/s, frente a 7.970 de la referencia y 12.962 de Next.js. Las tres tandas terminaron sin errores. La variación entre tandas impide atribuir la diferencia de caudal al búfer. La PR mantiene la afinidad y el número de workers como opciones del banco de pruebas.

## Seis apps contra Next.js

Cada servidor recibió cinco segundos de calentamiento. En las tandas de 90 segundos, cuatro clientes por app esperaron cada respuesta antes de pedir la siguiente lectura. Las tandas largas se ejecutaron por separado, así que los cambios en la carga del equipo afectan a esta comparación. Las parejas de bloques cortos permiten evaluar cada cambio por separado.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin respuesta | Sin iniciar | p95 correctas en ms | Kernel en µs | Worker en µs | Espera en µs | Llamadas de lectura |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Next.js](sustained/results.tsv) | 12.962,1 | 1.166.684 | 0 | 0 | 0 | 5,38 | N/A | N/A | N/A | N/A |
| [Konae original](sustained/results.tsv) | 7.969,6 | 717.320 | 0 | 0 | 0 | 5,69 | 203,3 | 491,8 | 491,6 | 10,69 |
| [Konae con 16 KiB y doce workers libres](final/results.tsv) | 8.305,1 | 747.496 | 0 | 0 | 0 | 5,45 | 201,8 | 479,2 | 494,5 | 8,69 |
| [Konae con 8 KiB y doce workers libres](production/results.tsv) | 9.089,0 | 818.053 | 0 | 0 | 0 | 4,84 | 181,5 | 440,2 | 442,7 | 8,68 |
| [Konae con 8 KiB y seis workers fijos](tuned/results.tsv) | 8.520,8 | 766.932 | 0 | 0 | 0 | 4,27 | 192,5 | 408,6 | 102,9 | 8,68 |

## Tasa programada de 12.000 lecturas/s

k6 programó 2.000 lecturas/s por app durante 30 segundos, con 96 clientes reservados por app. Una petición rechazada sí llegó al servidor. Las iteraciones sin iniciar se quedaron en k6. Los percentiles de esta tabla solo incluyen lecturas correctas. El banco marca como fallida cualquier tanda con errores HTTP, respuestas incorrectas o iteraciones omitidas.

En la primera tanda con búfer de 8 KiB y doce workers libres, k6 registró 123 vencimientos de su plazo de cinco segundos. Entre dos muestras de recursos transcurrieron 5,95 segundos. Al terminar faltaban nueve de los procesos iniciales y había ocho nuevos. Omitimos la CPU por lectura de esa tanda y conservamos los datos de [Usage](production/usage-outcomes.tsv). Repetimos con el mismo binario y la misma configuración. En la [repetición](repeat/linux.tsv) se mantuvieron los doce procesos y no hubo vencimientos de k6. Los datos no permiten atribuir el incidente a una causa concreta.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin respuesta | Sin iniciar | p95 correctas en ms | Kernel en µs | Worker en µs | Espera en µs | Llamadas de lectura |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Konae con 8 KiB y seis workers fijos](fixed/results.tsv) | 7.197,7 | 216.003 | 140.976 | 0 | 3.016 | 23,53 | 261,1 | 441,9 | 137,1 | 10,50 |
| [Konae con 8 KiB y doce workers libres](production/results.tsv) | 5.591,8 | 191.982 | 144.591 | 123 | 5.593 | 30,58 | N/A | N/A | N/A | N/A |
| [Repetición con 8 KiB y doce libres](repeat/results.tsv) | 7.253,5 | 217.751 | 140.999 | 0 | 1.263 | 28,38 | 262,8 | 512,9 | 561,5 | 10,49 |
| [Konae con 16 KiB y doce workers libres](final/results.tsv) | 6.574,4 | 197.280 | 151.103 | 0 | 11.619 | 37,43 | 293,0 | 548,5 | 604,7 | 10,83 |
| [Konae original](fixed/results.tsv) | 7.731,3 | 232.107 | 125.445 | 0 | 2.470 | 28,59 | 240,3 | 486,0 | 536,8 | 12,20 |
| [Next.js](fixed/results.tsv) | 11.668,8 | 350.216 | 0 | 0 | 9.798 | 43,51 | N/A | N/A | N/A | N/A |

## Repetición a 12.000 llegadas/s

La tanda de 30 segundos con 16 KiB completó un 15,0 % menos de lecturas por segundo que la referencia. Para comprobar si la caída se repetía, volvimos a medir los dos binarios en orden inverso en la segunda pareja. Cada bloque usó doce workers libres, cinco segundos de calentamiento y 20 segundos de carga. El resto de los parámetros se mantuvo igual.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin respuesta | Sin iniciar | p95 correctas en ms | Kernel en µs | Worker en µs | Espera en µs | Llamadas de lectura |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Original en la pareja 1](confirm/results.tsv) | 5.975,7 | 119.545 | 112.380 | 0 | 8.080 | 38,38 | 327,9 | 597,4 | 698,5 | 13,31 |
| [16 KiB en la pareja 1](confirm/results.tsv) | 6.908,8 | 138.222 | 99.234 | 0 | 2.549 | 34,17 | 275,6 | 534,1 | 603,2 | 10,67 |
| [16 KiB en la pareja 2](confirm/results.tsv) | 6.481,5 | 129.689 | 107.220 | 0 | 3.098 | 33,03 | 296,7 | 559,4 | 632,5 | 10,98 |
| [Original en la pareja 2](confirm/results.tsv) | 5.890,4 | 117.849 | 113.903 | 0 | 8.262 | 39,75 | 331,3 | 587,4 | 652,0 | 13,37 |

Con 16 KiB, el caudal subió un 15,6 % en la primera pareja y un 10,0 % en la segunda. El p95 de las lecturas correctas y el número de rechazos bajaron en ambas. La caída del 15,0 % de la tanda anterior no se repitió. Las dos referencias también rindieron menos de 6.000 lecturas/s frente a las 7.731 de la tanda de 30 segundos. Dos parejas con esa variación no bastan para estimar una mejora estable. Ninguna configuración de Konae sostuvo la tasa solicitada.

## Dónde se espera ahora

Con 24 clientes, la [referencia](sustained/cpu.tsv) gastó 203,3 µs de CPU en el Kernel y 491,8 µs en los workers por lectura. Con [seis workers fijos y el búfer de 8 KiB](tuned/cpu.tsv) gastó 192,5 y 408,6 µs respectivamente. Los 601,1 µs totales permitirían unas 9.982 lecturas/s si las seis CPU estuvieran ocupadas por completo y el coste por lectura se mantuviera. Para 12.000/s harían falta 500 µs por lectura con esa misma ocupación.

La espera media de CPU de los workers bajó de 491,6 a 102,9 µs por lectura. En cambio, la espera por un worker libre subió. En las 5.000 últimas muestras de Usage por app, la mediana de la cola estuvo entre 0,70 y 0,77 ms en la [referencia](sustained/usage-outcomes.tsv) y entre 1,62 y 1,67 ms con [un worker fijo por app](tuned/usage-outcomes.tsv). La mediana de ejecución pasó de 0,79-0,82 ms a 0,47-0,48 ms. Los contadores del planificador y las medianas de Usage cubren muestras e intervalos distintos. No se pueden sumar para calcular latencia HTTP.

El p50 de HTTP fue casi idéntico, 2,56 ms en las dos tandas. El p95 bajó de 5,69 a 4,27 ms. La ventaja en el p95 también apareció en siete de las ocho parejas con el Kernel original. La mejora del 6,9 % en caudal de la tanda larga no se repitió en las parejas.

Con 12.000 llegadas/s programadas, la [cola de las solicitudes aceptadas](fixed/usage-outcomes.tsv) tuvo una mediana por app de 4,98 a 5,20 ms con seis workers fijos y de 3,71 a 3,80 ms con los doce libres de la referencia. Los seis workers fijos devolvieron 15.531 respuestas 503 más. Por ese motivo mantenemos la afinidad como opción del banco. La tasa fija de Next.js también se quedó por debajo del objetivo. k6 no pudo iniciar 9.798 iteraciones.

Con [16 KiB y doce workers libres](final/cpu.tsv), la CPU por lectura sumó 681,0 µs con 24 clientes. Para llegar a 500 µs habría que reducir el coste un 26,6 % incluso si se aprovecharan las seis CPU al completo. El Kernel hizo 8,69 llamadas de lectura por respuesta correcta frente a 10,69 de la referencia. La espera del planificador quedó en 494,5 µs por lectura, cerca de los 491,6 de la referencia.

## Comparación por parejas

Ejecutamos cuatro Kernels con copias de las mismas seis apps. Para cada versión había un Kernel con dos workers por app y otro con uno. El primer búfer tenía 8 KiB. En los Kernels originales también alternamos la afinidad libre y la fija sin reiniciar procesos. Rotamos e invertimos el orden de las seis configuraciones durante ocho rondas de cuatro segundos por configuración. Cada bloque recibió los 24 clientes por turno. Verificamos las máscaras de CPU, el UID, los límites del proceso y que siguieran los mismos workers tras cada bloque.

Las tasas y los tiempos son las medianas de [ocho bloques por configuración](compare/pairs.tsv). Para calcular [los cambios por pareja](compare/changes.tsv) medimos antes la diferencia porcentual dentro de cada ronda y luego tomamos su mediana. Un valor menor gana en los tiempos y en las llamadas de lectura. En el caudal gana el mayor.

| Servidor | Workers | Afinidad | Correctas/s | p95 en ms | CPU del Kernel en µs | CPU del worker en µs | Espera en µs | Llamadas de lectura |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Original | 12 | Libre | 8.044,0 | 5,60 | 206,2 | 488,4 | 477,1 | 10,73 |
| Original | 12 | Fija | 8.127,4 | 5,39 | 199,7 | 477,0 | 420,3 | 10,73 |
| Original | 6 | Libre | 8.178,9 | 4,61 | 210,6 | 418,4 | 132,7 | 10,71 |
| Original | 6 | Fija | 8.223,3 | 4,45 | 196,8 | 419,2 | 102,5 | 10,72 |
| 8 KiB | 12 | Libre | 7.742,9 | 5,83 | 216,0 | 500,5 | 499,2 | 8,72 |
| 8 KiB | 6 | Libre | 8.464,0 | 4,36 | 203,7 | 404,0 | 126,7 | 8,71 |

Con el mismo Kernel original, pasar de dos workers por app a uno redujo la espera del planificador un 72,0 % y la CPU del worker un 12,6 % en la mediana de las parejas. El p95 bajó un 14,4 %. El caudal apenas cambió, un +0,10 %. Al fijar esos seis workers a una CPU cada uno, la espera bajó un 78,1 % frente a los doce libres. El p95 mejoró un 17,8 % y el p99 un 23,1 %. El caudal cambió un −1,02 %. Las ocho rondas redujeron la espera y siete mejoraron el p95.

Con doce workers, cambiar solo la afinidad redujo la espera un 8,6 %. Con seis, fijar la CPU en lugar de dejarla libre ahorró un 19,7 % de espera. Con esos seis workers el p95 aumentó un 3,7 % y el caudal bajó un 3,4 % al fijarlos. Una app con un solo worker también tiene que esperar a que este termine su acción antes de ejecutar la siguiente petición.

Con el búfer de 8 KiB, el Kernel hizo dos llamadas de lectura menos por petición en las 16 parejas, una reducción del 18,8 % con doce workers y del 18,7 % con seis. El cambio mediano del caudal fue del −0,83 % y del −1,50 % respectivamente. La versión con búfer ganó cuatro de ocho parejas con doce workers y tres de ocho con seis. Estas muestras no demuestran una mejora de caudal por agrupar las lecturas.

## Cómo se leen los mensajes

En una lectura de Hono, el worker pide una acción y luego envía la respuesta de la Function. Antes, el supervisor leía por separado los cinco bytes iniciales de cada mensaje y su contenido. El [cambio en el supervisor](https://github.com/danibram/konae/commit/889fd4c9) usa un búfer por proceso para recoger ambas partes cuando ya están disponibles. Si el búfer contiene el comienzo del siguiente mensaje, lo consume antes de volver a esperar en `poll`.

La comunicación sigue usando tuberías no bloqueantes. El decodificador comprueba los límites de tamaño antes de reservar el cuerpo. El supervisor mantiene las comprobaciones de memoria, plazo y capacidad de cada petición. El canal de cancelación sigue separado.

Pasaron 45 pruebas unitarias del ejecutor y seis del protocolo JSON. La nueva prueba entrega dos mensajes juntos y tres bytes de la cabecera siguiente. Completa el tercero y cierra el escritor. El supervisor recibe los tres en orden y detecta el cierre. También pasaron 13 pruebas de integración seleccionadas con el runner real, incluidas las de cancelación, límites de respuesta, separación de usuarios y recuperación tras interrumpir un bucle.

## Cuánto cuesta recibir respuestas de distinto tamaño

Usamos un solo proceso del runner y el mismo componente nativo de Hono que en k6. La acción simulada devolvió 0, 20 o 100 filas. El supervisor verificó el nombre de la acción, el estado HTTP y el cuerpo completo. Entre bloques, con el búfer vacío y el worker sincronizado, alternamos la lectura sin almacenamiento previo y la lectura con búfer. Medimos 64 parejas de 151 llamadas por tamaño tras dos rondas de calentamiento.

El reloj de CPU del hilo supervisor incluye el envío, la preparación de la respuesta simulada y la comprobación de la salida. Excluye la espera bloqueante y el trabajo del worker. Cada tamaño del búfer tuvo su propia serie y control. Los porcentajes son las medianas de los cambios relativos por pareja frente a la lectura sin búfer.

| Búfer | Filas | Cambio en CPU del supervisor | Parejas con menor CPU | Cambio en llamadas de lectura |
| --- | ---: | ---: | ---: | ---: |
| [8 KiB](micro.tsv) | 0 | −3,03 % | 51 de 64 | −2 |
| 8 KiB | 20 | −2,40 % | 48 de 64 | −2 |
| 8 KiB | 100 | +2,12 % | 8 de 64 | 0 |
| [16 KiB](bigger.tsv) | 0 | −5,00 % | 57 de 64 | −2 |
| 16 KiB | 20 | −2,80 % | 60 de 64 | −2 |
| 16 KiB | 100 | −0,37 % | 37 de 64 | −2 |

Con 100 filas la respuesta de prueba supera 8 KiB. Elegimos 16 KiB porque ahorró dos llamadas al sistema en los tres tamaños. El ahorro de CPU con 100 filas fue pequeño. El cambio reserva 16 KiB por worker en el supervisor, 192 KiB en total con doce workers. El tamaño del búfer no limita el mensaje. El decodificador sigue aceptando respuestas mayores por partes.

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

Medimos primero Next.js y el Kernel de referencia durante 90 segundos. Después medimos el Kernel con búfer de 8 KiB y seis workers fijos durante 90 segundos y a tasa fija. A continuación repetimos la tasa fija con la referencia y con Next.js. Después medimos el Kernel con búfer y doce workers libres bajo ambas cargas. Al final repetimos ambas cargas con el búfer de 16 KiB y doce workers libres. La configuración de doce workers asigna dos a cada app y la de seis asigna uno. No cambiamos los valores predeterminados del producto.

Los contadores de las tandas largas incluyen los tres segundos posteriores a la carga en los que Usage termina de guardar las últimas muestras. k6 excluye esa espera del caudal. Se pueden consultar los tiempos de CPU y las esperas de la [referencia](sustained/linux.tsv), los [seis workers fijos](tuned/linux.tsv), la [tasa fija](fixed/linux.tsv), los [doce workers libres con 8 KiB](production/linux.tsv) y la [versión de 16 KiB](final/linux.tsv).

En las [repeticiones a tasa fija](confirm/linux.tsv) mantuvimos el mismo número de clientes, apps y CPU. Comparamos el mismo Kernel original con el mismo binario de 16 KiB de las tandas largas. Cada bloque arrancó un Kernel nuevo.
