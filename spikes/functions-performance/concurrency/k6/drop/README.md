# Cuánto cuesta restaurar la memoria de una Function

En las dos tandas con 24 clientes, destruir la instancia y su Store costó 70 y 73 µs de CPU por lectura. Wasmtime dedicó entre 45 y 47 µs a recorrer y restaurar las regiones de memoria y entre 16 y 17 µs a localizarlas. El escaneo y la limpieza de tablas sumaron unos 2 µs. Con seis clientes, el total bajó a 52 y 53 µs.

La [sonda anterior](../phases/README.md) midió 61 µs con el prototipo que evita el viaje de vuelta de las filas. Estas [mediciones](phases.tsv) usan la ruta de la PR en `646e0503` y añaden relojes dentro de Wasmtime. Las dos sondas adelantan la destrucción al envío de la respuesta para devolver los tiempos en una cabecera. Los resultados incluyen ese cambio y el coste de medir.

## Por qué importa la petición anterior

Linux conserva las páginas privadas incluso después de que Wasmtime restaure en ellas los bytes de la imagen inicial. El siguiente escaneo vuelve a encontrarlas. El contenido vuelve al estado inicial, pero el trabajo necesario para restaurarlo depende de lo que hizo la app antes.

Ejecutamos una Function con Hono en un solo worker. El banco respondió a la acción `public.read` con 20 filas de 2.841 bytes en total. Intercaló una respuesta de una fila grande y volvió a pedir las mismas 20 filas. Comprobó cada cuerpo y el PID. La tabla muestra las medianas de cuatro ejecuciones. Cada valor posterior cubre las lecturas 417 a 816 tras la fila grande.

| Relleno de la fila | kB copiados antes | kB copiados después | Limpieza antes | Limpieza después |
| --- | ---: | ---: | ---: | ---: |
| 32 KiB | 836 | 1.053 | 33,5 µs | 38,1 µs |
| 128 KiB | 836 | 1.577 | 32,2 µs | 49,7 µs |
| 256 KiB | 836 | 2.232 | 33,7 µs | 65,3 µs |
| 640 KiB | 836 | 2.232 | 32,4 µs | 66,2 µs |

Los [resultados por variante](spikes.tsv) incluyen el control `cmpProbeReal`. En `cmpProbeLimit` redujimos de 10 a 1 MiB el presupuesto de páginas residentes. Tras la fila de 256 KiB, el worker gastó 304 µs de CPU por lectura frente a 257 µs con el control. Limitar los bytes copiados también obliga a descartar páginas que la siguiente lectura necesita.

En `cmpProbeTrim`, [descartamos las páginas privadas](shrink.patch) tras ocho ejecuciones con al menos 2 MiB menos de memoria accesible que el máximo del slot. El coste volvió a 34,6 µs tras la fila de 256 KiB. Al repetir el ensayo por HTTP con subidas, la copia siguió por encima de 2 MB. El tamaño de la región accesible no detectó ese caso.

## Cómo se midió en Linux

Usamos Docker Linux arm64, kernel 7.0.14, Wasmtime 48.0.11 y k6 2.4.0. Seis apps compartían las CPU 0 a 5 con dos workers por app. k6 usaba las CPU 6 a 8. Cada app tenía 48 cuentas. Una de cada cinco lecturas usaba sesión. El banco comprobó el rechazo de las lecturas privadas sin sesión y k6 comparó cada respuesta correcta con las filas esperadas para la app y la cuenta.

Para medir el control, aplica [profile.patch](profile.patch) al código de Wasmtime tras el parche de Linux de Konae y [header.patch](header.patch) desde `kernel-rs`. Compila con la copia local de Wasmtime y usa `WORKER_PHASES=drop` en [el cliente](../load.js). La cabecera de diagnóstico solo se usa en el banco. Los tiempos de [phases.tsv](phases.tsv) son medias del reloj de CPU del hilo. `linear_us` incluye el escaneo y la restauración. Los kB son decimales. Los contadores viajan multiplicados por mil porque el cliente divide toda la cabecera entre mil.

## Qué cambia después de subir archivos

El [prototipo de descarte periódico](budget.patch) cuenta cuántas veces seguidas el escaneo de un slot restaura más de 1 MiB. Tras 64, pide a Wasmtime que descarte las páginas privadas en la siguiente limpieza. Usa el mecanismo habitual de Wasmtime para recuperar el contenido de la imagen o ceros. Cada petición sigue recibiendo una instancia y un Store nuevos. El parche solo se aplica en el banco.

Enviamos ocho POST de 256 KiB a `/api/ingress/public` por app, en cuatro tandas de dos por app. Verificamos el tamaño y el SHA-256 de las 48 respuestas. Después medimos solo los GET. En la tanda con sonda, la media de bytes copiados por GET bajó de 2.090 a 858 kB y la limpieza de 139,7 a 72,6 µs.

Para medir el caudal quitamos las sondas. Cada variante tuvo sus propios procesos, una copia de las mismas bases y cinco segundos de calentamiento. Alternamos el orden de los servidores en ocho rondas de cuatro segundos por variante. Todos los bloques usaron 24 clientes. Las subidas se hicieron una sola vez por servidor antes de la primera ronda.

| Carga | Runner | Lecturas/s | p95 | CPU del worker por lectura | Cambio por ronda |
| --- | --- | ---: | ---: | ---: | ---: |
| [Lecturas](reads.tsv) | Control | 8.186 | 5,63 ms | 467 µs | |
| Lecturas | Búfer de 128 regiones | 8.249 | 5,48 ms | 471 µs | +8,33 %, ganó 5 de 8 |
| Lecturas | Descarte periódico | 7.714 | 5,79 ms | 501 µs | +0,17 %, ganó 4 de 8 |
| [Tras las subidas](uploads.tsv) | Control | 6.605 | 6,69 ms | 600 µs | |
| Tras las subidas | Descarte periódico | 8.320 | 5,37 ms | 471 µs | +27,22 %, ganó 8 de 8 |

Cada columna muestra la mediana de ocho valores. La última calcula el cambio de caudal frente al control de la misma ronda antes de tomar la mediana. En las lecturas normales el control osciló entre 4.987 y 8.981 lecturas/s. La variación impide atribuir una mejora estable al cambio de búfer. Esa variante solo cambia `MAX_REGIONS` de 64 a 128 en `src/runtime/vm/sys/unix/pagemap.rs` para que quepan las 98 regiones habituales en una llamada.

Las 1.220.661 lecturas de estos bloques devolvieron las filas esperadas. Los datos miden el coste que persiste después de las subidas. Excluyen el tiempo de subir los archivos.

## Objetivo de 12.000 lecturas/s

En la [prueba de tasa fija](fixed.tsv), k6 intentó iniciar 2.000 lecturas/s por app durante 30 segundos, con hasta 96 clientes por app. Arrancamos servidores nuevos sin subidas previas. Ninguno completó las 12.000 lecturas/s. Next.js 16.4.6 respondió correctamente a todas las peticiones que recibió. k6 agotó los clientes disponibles y omitió parte de las iteraciones. En Konae, el Kernel rechazó peticiones cuando se llenó la cola.

| Servidor | Correctas/s | HTTP 503 | Sin iniciar | p95 de los aciertos |
| --- | ---: | ---: | ---: | ---: |
| Konae | 7.671 | 126.709 | 3.133 | 28,77 ms |
| Konae con descarte periódico | 7.648 | 128.357 | 2.170 | 28,52 ms |
| Next.js | 10.824 | 0 | 34.514 | 76,93 ms |

Los rechazos y las iteraciones sin iniciar son totales de los 30 segundos. El p95 de los aciertos deja fuera ambos grupos, así que hay que leerlo junto con el caudal.

En otra [tanda de 30 segundos con 24 clientes](sustained.tsv), cada cliente esperaba la respuesta antes de pedir la siguiente lectura. Next.js completó 12.748 lecturas/s, Konae 6.510 y la variante de descarte 7.532. Las tres devolvieron siempre las filas correctas. Estos servidores empezaron sin subidas. La sonda situó las lecturas normales por debajo del umbral de descarte. Una sola tanda con binarios distintos no permite atribuir la diferencia a la política.

## Cómo separar la política de la compilación

En el [ensayo con dos binarios](mix.tsv), la versión con descarte consumió un 22,7 % más de CPU incluso cuando todas las lecturas eran pequeñas. Para aislar la política, compilamos [una variante de prueba](toggle.patch) y creamos dos enlaces al mismo ejecutable. El runner decide al crear el slot si activa el contador según la ruta de arranque. Ninguna app controla ese ajuste.

El [ensayo con un único binario](toggle.tsv) alterna dos workers con la misma Function y simula las respuestas de la acción. El periodo indica cada cuántas invocaciones llega una fila con 256 KiB de relleno. Con periodo 0 todas las respuestas son pequeñas. Cada serie descarta el primer bloque y compara seis rondas. Se comprueba cada respuesta y se mide la CPU de todos los hilos del worker en Linux.

En las [ocho rondas de k6 con el mismo ejecutable](same.tsv) repetimos las 48 subidas y las lecturas posteriores. El descarte ganó siete rondas en caudal y redujo la CPU del worker en las ocho. La mediana del cambio por ronda fue +11,84 % en lecturas/s y −14,21 % en CPU por lectura. Las medianas por servidor pasaron de 5.620 a 6.690 lecturas/s y de 688 a 562 µs de CPU. Las 409.545 lecturas devolvieron los datos esperados.

El coste de volver a cargar las páginas se concentró al principio. En el primer bloque Linux registró 3.197 fallos menores de página en los doce workers con descarte y 56 en el control. En los siete bloques restantes no hubo fallos menores en ninguno de los dos grupos.

## Cuándo compensa descartar páginas

Con el mismo ejecutable, el mismo componente y acceso a las CPU 0 a 5, aún medimos un 18,6 % de diferencia en CPU cuando todas las lecturas eran pequeñas. Repetimos el ensayo de un solo worker fijando los dos procesos y el cliente a la CPU 0. Invertimos el orden de arranque entre las dos series. La diferencia en lecturas pequeñas bajó a menos del 3 % en ambas. La prueba cambia la afinidad de los tres procesos, así que no identifica qué parte de la diferencia corresponde a cada uno.

| Frecuencia de respuestas grandes | Cambio de CPU al [arrancar el control primero](pinAB.tsv) | Cambio de CPU al [arrancar el prototipo primero](pinned.tsv) |
| --- | ---: | ---: |
| Ninguna | −0,70 % | −2,87 % |
| Una de cada 256 | −9,29 % | −10,89 % |
| Una de cada 64 | −4,15 % | −5,16 % |
| Una de cada 8 | −0,62 % | −5,34 % |
| Todas | −10,12 % | +2,08 % |

El ahorro más repetible aparece tras una respuesta grande ocasional. Con una cada 256, el descarte ahorró CPU en las doce rondas, pero la mediana del cambio del p99 subió un 7,17 % en una serie y un 21,19 % en la otra. Con respuestas grandes continuas, hasta el signo del cambio de CPU dependió de la serie. Mantenemos el parche en el banco. Antes de cambiar el runner conviene medir el coste de la primera petición tras cada descarte y probar otros intervalos.

Los dos prototipos sin sonda de la primera comparación, búfer ampliado y descarte periódico, pasaron nueve casos de aislamiento cada uno. La copia de la prueba de memoria en Docker repitió 132 invocaciones en el mismo PID, alternando actores, escrituras dispersas y densas y errores del handler. Los demás casos cubrieron el estado global, las capacidades, las filas de acciones, el crecimiento de memoria, los límites de respuesta, la cancelación y la interrupción de un bucle.
