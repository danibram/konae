# Cuándo el Kernel sustituye a un worker bajo saturación

Una respuesta 504 indica que se agotó el plazo de la petición. El PID puede sobrevivir si el supervisor recibe a tiempo el final de la invocación. En KF-05 encontramos una carrera que descartaba un worker recuperable. La corregimos en `d61cbfb7`. Las dos ejecuciones históricas que acabaron con uno y cero workers carecen de una traza por proceso que permita atribuir cada baja a esa carrera.

## La acción pendiente y la cancelación

El runner Wasm puede enviar una acción y esperar el resultado mientras el supervisor envía Cancel por otra tubería. Si el primer mensaje que leía el supervisor era la acción pendiente, cerraba el proceso sin esperar la confirmación.

La [prueba del runner](../../../../../kernel-rs/functions-runner-wasm/tests/worker_isolation.rs) deja que la petición de Alice envíe una acción antes de que el supervisor lea la tubería. Con la base `b9139843` falló la comprobación del PID. Con el cambio, el callback de la acción no se ejecutó y Bob obtuvo sus propios datos en el mismo proceso.

El [supervisor](../../../../../kernel-rs/functions-executor/src/supervisor.rs) solo descarta una petición de acción en tránsito cuando usa comandos directos, terminó de escribir la trama, coinciden la capacidad completa y la secuencia siguiente, y la acción cabe en los límites. Exige después un mensaje terminal de cancelación para esa misma capacidad. Las dos lecturas comparten los 100 ms originales. Si falta la confirmación, llega otra acción o los identificadores difieren, cierra el worker. Cada petición sigue usando una instancia nueva.

## Qué ocurrió con los procesos

Con k6 y 24 clientes, pausamos por separado el Kernel y sus doce workers en un contenedor Linux sin red exterior. Seis apps compartían el servicio. Cada episodio duró cuatro segundos. El plazo de la petición era un segundo. Comprobamos los PID, el usuario y el grupo del runner, los contadores de Usage por app y el contenido de cada HTTP 200.

| Pausa | Versión | HTTP 504 | PID originales al final | PID totales al final | Tiempo hasta registrar un 200 en cada app |
| --- | --- | ---: | ---: | ---: | ---: |
| Kernel, cuatro pausas de 1,075 s | Base | 64 | 12 en cada ronda | 12 | 9 a 43 ms |
| Kernel, cuatro pausas de 1,075 s | Cambio | 52 | 12 en cada ronda | 12 | 11 a 21 ms |
| Workers, una pausa de 1,35 s | Base | 24 | 0 | 12 | 293 ms |
| Workers, una pausa de 1,35 s | Cambio | 24 | 0 | 12 | 32 ms |

El reloj de recuperación empieza al enviar SIGCONT. Usamos el primer 200 registrado en cada app a partir de entonces y tomamos el máximo de los seis tiempos. Antes de enviar SIGCONT ya había cuatro PID nuevos en la base y doce con el cambio. La base volvió a tener doce PID unos 268 ms después. La [secuencia de procesos](timeline.tsv) muestra los cambios observados. Una sola ronda por versión no permite estimar una mejora en el tiempo de arranque. La [tabla por episodio](recovery.tsv) muestra las pausas medidas.

Cuando un proceso no puede confirmar la cancelación, el supervisor lo termina para evitar que una invocación pendiente contamine la siguiente. La siguiente petición admitida puede abrir otro proceso. Contar procesos al final de la carga no distingue la retirada de un proceso de la espera hasta el siguiente arranque. Las pausas controladas permitieron verificar la recuperación. Ninguna de ellas mide cuántas veces aparece la carrera de la acción pendiente con tráfico ordinario.

Pasaron 52 pruebas del ejecutor y seis casos seleccionados del runner Wasm en Linux. Incluyen la secuencia de cancelación, la separación de usuarios, un bucle interrumpido y la restauración de memoria tras un error. En la copia de las pruebas dentro de Docker ampliamos la última comprobación a 132 invocaciones. La suite del ejecutor también rechaza una segunda acción, una confirmación ausente, una capacidad distinta y una secuencia incorrecta.

## Cuántas lecturas completó el servicio

Usamos Docker Linux arm64, seis CPU para el servicio y tres para k6 2.4.0. Cada una de las seis apps tenía 48 cuentas sintéticas y dos workers Wasm. Next.js 16.4.6 usó seis procesos Node 26.0.0. Cada GET debía devolver las 20 filas de la app y del usuario esperados. Una de cada cinco lecturas usó sesión. El Kernel cargó mimalloc. La base recompilada tuvo el mismo SHA-256 que el binario de KF-01. Cambió el supervisor del Kernel y se mantuvo el mismo runner.

Con 24 clientes, en los primeros 30 segundos la base completó 8.006 lecturas/s y el cambio 7.741. Next.js completó 3.301. Las tres ejecuciones terminaron sin errores. Al invertir el orden en una segunda tanda de 15 segundos con los mismos 24 clientes, Next.js completó 10.270 lecturas/s, el cambio 4.949 y la base 6.959. Tampoco hubo errores.

El coste por lectura con el cambio en la primera tanda fue de 197 µs de CPU del Kernel y 460 µs de los workers. Seis CPU permiten 500 µs por lectura a 12.000/s. Faltaría ahorrar unos 157 µs por lectura incluso antes de contar rechazos.

En la [prueba de tasa fija](http.tsv) se ofrecieron 12.000 llegadas/s con hasta 576 usuarios virtuales. Invertimos el orden en la segunda serie. Las omitidas no llegaron al servidor. El p95 se calcula solo con las respuestas correctas.

| Duración | Servicio | Lecturas/s | HTTP 503 | Errores de transporte | Omitidas | p95 de los 200, ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 30 s | Next.js | 885 | 0 | 285 | 330.968 | 1.329 |
| 30 s | Konae con cambio | 1.795 | 192.527 | 0 | 113.356 | 162 |
| 30 s | Konae base | 1.385 | 187.223 | 0 | 131.142 | 194 |
| 20 s | Konae base | 1.985 | 159.029 | 0 | 41.255 | 105 |
| 20 s | Konae con cambio | 2.266 | 164.471 | 0 | 30.164 | 91 |
| 20 s | Next.js | 3.259 | 0 | 0 | 174.464 | 457 |

Las seis mediciones de tasa fija tuvieron cero respuestas con filas incorrectas. En las cuatro de Konae, el conjunto de PID inicial coincidió con el final y los contadores de Usage cuadraron con k6 por app. No hubo HTTP 504 en los bloques medidos. La carga de otros procesos cambió durante los ensayos y el generador omitió peticiones en todas las variantes. No podemos atribuir las diferencias de caudal a la corrección ni concluir qué servicio es más rápido. Ninguno sostuvo el objetivo.
