# Por qué salió cada worker durante la prueba de KF-06

En 45 segundos con 12.000 llegadas/s, los doce procesos de Konae conservaron sus PID. Los 247.010 rechazos HTTP 503 ocurrieron con todos los workers vivos. El supervisor cerró los doce por inactividad al retirar la carga. Configuramos cinco segundos de inactividad para observar ese cierre.

Acortamos el plazo de petición en otra tanda para provocar cancelaciones sin detener procesos. Con 50 ms de plazo, el supervisor conservó el proceso en 19 invocaciones que agotaron su tiempo. En 17 tuvo que esperar un mensaje terminal, que llegó dentro de los 100 ms de gracia. En las otras dos ya estaba sincronizado. Los 41 HTTP 504 cuentan peticiones, incluidas las que pueden agotar el plazo antes de invocar al worker. El registro del supervisor solo cubre la ejecución en el proceso.

El [PID 1366](events.tsv) reprodujo la carrera de [KF-05](../recovery/README.md) con tráfico de k6. Mientras esperaba la confirmación, el supervisor recibió una operación y un milisegundo después recibió la cancelación. El mismo PID intervino en otra cancelación seis milisegundos más tarde. Solo se retiró al quedar inactivo. Este caso confirma que la carrera existe en carga sin pausas. Los datos históricos carecen de la traza necesaria para saber cuántas bajas tuvieron esa causa.

| Plazo | Duración | HTTP 200 correctos | HTTP 503 | HTTP 504 | Sin iniciar | Bajas en carga | Última de seis lecturas tras la carga |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 s | 45 s | 283.431 | 247.010 | 0 | 9.564 | 0 | 4,41 ms |
| 50 ms | 20 s | 112.648 | 121.972 | 41 | 5.344 | 0 | 2,75 ms |

Las [mediciones por app](load.tsv) cuentan desde el lanzamiento paralelo de seis lecturas públicas tras terminar k6 y cuadrar Usage. Incluyen el coste de arrancar los hilos del cliente. El banco verificó las 20 filas de cada respuesta y rechazó el acceso privado sin sesión. Usage registró exactamente las 530.441 y 234.661 peticiones enviadas. No hubo filas incorrectas ni retiradas por memoria o protocolo.

## Control con pausas

Repetimos el ensayo de recuperación de KF-05 con la traza activa, 24 clientes y un segundo de plazo. Una pausa del Kernel de 1,08 s produjo 15 HTTP 504 sin bajas. Cada app registró un éxito en los primeros 16 ms tras reanudar el Kernel. Al detener los doce workers durante 1,35 s, los doce agotaron el plazo de confirmación y el supervisor los sustituyó. Hubo 24 HTTP 504. Los doce sustitutos ya estaban presentes antes de reanudar los PID originales. Las seis apps registraron un éxito en el primer milisegundo tras la señal. Este intervalo no mide el tiempo de arranque de los sustitutos.

## Reproducción en Linux

El [parche de diagnóstico](trace.patch) se aplica en una copia de la PR en `ae634df6`. Registra hora en milisegundos, PID, tipo de evento y una causa de una lista fija. Las pruebas de rendimiento utilizan binarios sin este parche. La causa `memory_limit` recoge el rechazo del supervisor por RSS o por el contador de memoria del cgroup. Un fallo de lectura del proceso sin evidencia de falta de memoria queda como `worker_io`.

Compila el Kernel de diagnóstico en modo release y móntalo en `/bench/trace` junto a los binarios Linux del [banco de k6](../README.md). Coloca el preparador y el runner en `/bench/cmpRelease` y la biblioteca de mimalloc en `/probe/libmimalloc.so.2`. Dentro del contenedor sin red, usa el mismo usuario y permisos del banco. Monta esta carpeta en `/turnover` y el directorio de los scripts de k6 en `/probe`. El primer ensayo prepara las seis apps si faltan en `/tmp/test`.

```sh
export PYTHONPATH=/probe
python3 -B /turnover/turnover.py normal 1000 45 /bench/trace /bench/cmpRelease
python3 -B /turnover/turnover.py tight 50 20 /bench/trace /bench/cmpRelease
python3 -B /turnover/check.py /results /results
```

El verificador reconstruye los PID vivos a partir de cada alta y baja y compara el conjunto con Linux después del calentamiento, la carga, las seis lecturas y la espera en reposo. También contrasta los contadores de k6 y Usage por aplicación.

## Qué costó una lectura sin trazas de diagnóstico

En las [ocho parejas de cuatro segundos](paired.tsv), la mediana de CPU por lectura pasó de 657,12 a 644,33 µs. El cambio completó más lecturas en seis parejas de ocho. La mediana de las diferencias relativas dentro de cada pareja fue de +1,54 % en caudal y de −1,53 % en CPU total. Medimos la CPU de cada proceso con los contadores de Linux y comprobamos que los doce PID permanecieran estables. Las 551.418 lecturas de los bloques medidos devolvieron los datos esperados.

| Mediana | Base | Cambio |
| --- | ---: | ---: |
| Lecturas/s | 8.558 | 8.717 |
| p95 en ms | 5,17 | 5,05 |
| CPU del Kernel en µs | 191,83 | 190,78 |
| CPU de los workers en µs | 465,20 | 452,53 |

Calculamos la mediana del total después de sumar Kernel y workers en cada bloque. El Kernel usó menos CPU en cuatro parejas. El cambio más visible apareció en los workers pese a que usamos el mismo binario del runner en ambos casos. En una comparación de 30 segundos, la base atendió un 1,1 % más de lecturas. El ensayo HTTP no demuestra una mejora sostenida.

En la base `ae634df6`, Tokio construía dos temporizadores incluso si el permiso estaba libre. En `731aa27d`, la espera comprueba primero si el permiso está disponible y solo programa el siguiente despertar si hace falta. Conserva la comprobación del plazo y la cancelación antes y después de adquirir el permiso. En `a443db27`, el Kernel toma prestada la definición de la acción y calcula una vez por consulta el tamaño JSON de las claves y los separadores. Mantiene el coste de cada valor y los límites de 1.000 filas y 2 MiB.

Para separar estos costes del ruido del servidor, medimos el tiempo de CPU de un hilo en Linux con Rust optimizado y SQLite en memoria. Extraímos la espera y la conversión de filas de ambas revisiones, fijamos el hilo a la CPU 3 y alternamos el orden. Cada bloque incluyó 50.000 adquisiciones de un permiso y un mutex libres, y 10.000 consultas de 20 filas o 1.000 consultas de 200 filas. Comparamos el JSON de ambas versiones antes de medir. La prueba excluye la resolución de permisos, la copia de la acción, el transporte y el intérprete.

| Trabajo aislado | Parejas | Mediana base | Mediana cambio | Parejas con menor coste |
| --- | ---: | ---: | ---: | ---: |
| [Dos esperas sin contención](micro.tsv) | 60 | 245 ns | 128 ns | 60 |
| [Consulta de 20 filas](micro.tsv) | 60 | 4,86 µs | 4,90 µs | 24 |
| [Consulta de 200 filas](micro200.tsv) | 12 | 44,66 µs | 43,07 µs | 11 |

El ahorro mediano dentro de cada pareja fue de 117 ns para las esperas y de 1,79 µs para 200 filas. Con las 20 filas del ensayo HTTP, la mediana de la diferencia fue de 16 ns más por consulta. Ninguno de estos cambios explica por sí solo la variación del caudal de k6.

## Comparación con Next.js

Docker Linux arm64 asignó las CPU 0 a 5 al servicio y las CPU 6 a 8 a k6 2.4.0. El equipo físico era compartido. El Kernel cargó mimalloc y usó dos workers Wasm por app. Next.js 16.4.6 usó seis procesos de Node 26. Cada app tenía su base SQLite y 48 cuentas. Una de cada cinco lecturas usó sesión. Cada bloque duró 30 segundos tras cinco de calentamiento. k6 comprobó el cuerpo completo de cada HTTP 200.

| Carga | Servicio | Correctas/s | p95 correctas, ms | HTTP 503 | Sin iniciar |
| --- | --- | ---: | ---: | ---: | ---: |
| 24 clientes | Konae base | 8.837,8 | 5,01 | 0 | 0 |
| 24 clientes | Konae con cambios | 8.741,5 | 5,06 | 0 | 0 |
| 24 clientes | Next.js | 12.272,4 | 5,54 | 0 | 0 |
| 12.000/s | Next.js | 11.328,0 | 62,27 | 0 | 20.132 |
| 12.000/s | Konae con cambios | 7.874,7 | 26,04 | 120.812 | 2.905 |
| 12.000/s | Konae base | 7.043,1 | 30,30 | 142.097 | 6.444 |

En la [prueba a tasa fija](http.tsv) k6 usó hasta 576 usuarios virtuales. Las llegadas sin iniciar no alcanzaron el servidor. No hubo HTTP 504, fallos de transporte ni respuestas con filas incorrectas en los seis bloques medidos. Los contadores de Usage por app cuadraron con k6 y los PID de Konae al principio y al final coincidieron.

Con 24 clientes, el Kernel con cambios gastó 186,67 µs de CPU por lectura y los workers 459,08 µs. El total de 645,75 µs supera en 145,75 µs el presupuesto de 500 µs que dejan seis CPU a 12.000 lecturas/s. A tasa fija, la CPU por lectura correcta incluye también el trabajo de los rechazos.

Pasaron 54 pruebas del Kernel, cuatro de ciclo de vida con procesos reales, seis de aislamiento del runner Wasm y cuatro del banco de Usage. El runner mantuvo separadas las cuentas y las capacidades, restauró la memoria tras un error e interrumpió un bucle. Las pruebas del Kernel cubren la cancelación al adquirir el permiso, el acceso de solo lectura y los límites de filas y bytes.
