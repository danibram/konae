# Cuánta CPU ahorra preparar el contexto en StarlingMonkey

En el worker aislado de Hono, la versión de `a6e34788` ejecutó 224 instrucciones menos de SpiderMonkey y usó un 3,8 % menos de CPU en la mediana de 60 rondas de 20 filas. Con 200 filas, cada versión ganó 14 de 28 rondas. El snapshot de Hono creció 27 KiB.

## Qué prepara el adaptador

Antes de evaluar el módulo de la app, el adaptador [crea el objeto de acciones y el actor anónimo](../../../../../kernel-rs/functions-runner-wasm/guest/dispatch.js) y congela ambos. La función de llamada solo captura el puente del runner y las funciones de JSON. El actor autenticado, los argumentos y el resultado pertenecen a la petición. El adaptador solo prepara clientes de módulos si el mensaje del host trae operaciones. Las autorizaciones del Kernel y el control de secuencia y capacidad siguen activos.

El [adaptador web](../../../../../kernel-rs/functions-runner-wasm/guest/web.js) ejecuta los constructores de Request y Response con datos de ejemplo antes de guardar el snapshot. La app aún no ha arrancado. Antes, una función asíncrona esperaba a otra para limpiar los temporizadores. Ahora la función que procesa la respuesta llama a la limpieza en su propio `finally`. Si no hay temporizadores, evita crear un iterador. El [runtime](../../../../../kernel-rs/functions-runner-wasm/guest/starling-runtime.js) captura el getter de tamaño de Map antes de que la app pueda cambiarlo.

Cada petición conserva su propio Store y una instancia nueva. La [prueba de aislamiento](../../../../../kernel-rs/functions-runner-wasm/tests/worker_isolation.rs) escribe una propiedad en la función de llamada, fuerza un error y alterna peticiones anónimas y autenticadas con permisos distintos en el mismo PID. Comprueba que la propiedad no reaparezca y que cada acción reciba el actor esperado.

## Pasos del intérprete

Usamos la [sonda del intérprete](../interpreter/README.md) para contar los pasos de la tabla de saltos de SpiderMonkey. Al recompilar la base sin cambios, el preparador conservó el mismo SHA-256. Las dos [trazas de referencia](steps.tsv) dieron 6.226 pasos. Las mediciones de CPU usan componentes sin sondas.

| Variante | Cambios respecto a la base | Pasos |
| --- | --- | ---: |
| cmpBase | PR en `754c8cd8` | 6.226 |
| cmpBound | Prepara acciones y actor anónimo, omite clientes sin operaciones | 6.103 |
| cmpReady | Añade la comprobación de temporizadores | 6.030 |
| cmpFlow | Añade la limpieza en la misma función asíncrona | 6.002 |
| cmpFold | Añade la preparación de Request y Response | 6.002 |

El [desglose](changes.tsv) incluye 29 Pop, 17 GetAliasedVar y 16 GetLocal menos. Cada paso puede ejecutar código nativo de distinto coste. Inicializar los constructores antes de atender tráfico cambió el tiempo de ejecución sin alterar el número de pasos. Los [segmentos activos](sizes.tsv) pasaron de 3.984.188 a 4.011.834 bytes en la mediana de tres imágenes.

## Comparación con tres snapshots por versión

El supervisor entregó una petición pública a la misma Function y simuló la acción con las filas esperadas. Comprobó la acción, el estado HTTP y el cuerpo completo en cada lectura. Medimos la CPU de los hilos del worker mediante `schedstat` en Linux. El tiempo incluye la ejecución del guest, la comunicación del worker con el supervisor y el reinicio de la instancia. El ensayo excluye HTTP y SQLite.

| Filas | Rondas | Lecturas por imagen y ronda | Base, µs | Cambio, µs | Variación por ronda | Rondas con menor coste |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 20 | 60 | 151 | 223,56 | 216,53 | −3,79 % | 51 |
| 200 | 28 | 81 | 379,31 | 384,34 | +0,13 % | 14 |

Rotamos e invertimos el orden de las seis imágenes y descartamos dos rondas de calentamiento. En cada [ronda](rounds.tsv) comparamos las medianas de las tres imágenes de cada versión. El [resumen](images.tsv) recoge las medianas de esos costes y de sus diferencias relativas. El [detalle por imagen](worker.tsv) también contiene las tres series exploratorias. En esas series cada fila usa una sola referencia, cmpBase. La comparación de varias imágenes reduce el efecto de elegir una imagen rápida por azar.

## Pruebas de aislamiento y carga

En Linux pasaron 44 pruebas del runner Wasm y 20 de Deno, incluido el contrato web compartido. Para esta ejecución ampliamos a 132 iteraciones la prueba de restauración de páginas tras un error. Alternamos escrituras dispersas y densas con cambios de actor. La suite de Wasm omitió dos sondas manuales de memoria y latencia. La de Deno omitió la prueba que requiere delegación estricta de cgroups.

En Docker Linux arm64, el servicio usó las CPU 0 a 5 y k6 2.4.0 las CPU 6 a 8. El equipo físico era compartido. Konae usó el mismo Kernel con mimalloc y el mismo ejecutable del runner en ambas versiones. Solo cambió el preparador. Cada una de las seis apps tenía dos workers, su propia base SQLite y 48 cuentas. Next.js 16.4.6 usó seis procesos de Node 26. Una de cada cinco lecturas llevaba sesión. k6 comprobó las 20 filas de cada HTTP 200 para la app y el usuario de la petición.

### Ocho parejas de cuatro segundos

Arrancamos dos copias de las seis apps con UID distintos para sus workers. Tras cinco segundos de calentamiento por copia, k6 dirigió los 24 clientes a una sola copia en cada bloque. Alternamos cuál iba primero en cada [pareja](paired.tsv). Las 584.074 lecturas devolvieron los datos esperados.

| Mediana | Base | Cambio | Variación por pareja | Parejas con mejora |
| --- | ---: | ---: | ---: | ---: |
| CPU del worker, µs por lectura | 441,55 | 418,32 | −5,53 % | 7 |
| CPU del Kernel, µs por lectura | 180,34 | 179,39 | −1,04 % | 4 |
| Lecturas correctas/s | 8.865 | 9.296 | +5,02 % | 7 |
| p95, ms | 5,13 | 4,84 | −6,50 % | 6 |

La variación es la mediana de las ocho diferencias relativas. Los bloques cortos son sensibles a la carga del equipo. La versión nueva osciló entre 8.829 y 10.338 lecturas/s en esos bloques. Para comparar con Next.js usamos bloques de 30 segundos y un solo servicio en ejecución.

### Comparación con Next.js

Cada bloque empezó tras cinco segundos de calentamiento. El p95 solo incluye lecturas correctas. En la prueba a tasa fija k6 reservó 96 usuarios virtuales por app. Las iteraciones que k6 omitió no llegaron al servicio.

| Carga | Servicio | Correctas/s | p95, ms | HTTP 503 | Sin iniciar | RSS, MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 24 clientes | Konae base | 7.597,1 | 6,13 | 0 | 0 | 294,8 |
| 24 clientes | Konae con cambios | 10.373,1 | 4,38 | 0 | 0 | 302,4 |
| 24 clientes | Next.js | 19.462,0 | 3,64 | 0 | 0 | 1.974,0 |
| 12.000/s | Next.js | 11.953,9 | 16,09 | 0 | 1.282 | 2.005,6 |
| 12.000/s | Konae con cambios | 9.979,1 | 17,57 | 60.439 | 116 | 314,0 |
| 12.000/s | Konae base | 9.950,6 | 17,79 | 61.283 | 164 | 317,7 |
| 24 clientes, orden inverso | Konae con cambios | 10.974,8 | 4,04 | 0 | 0 | 294,5 |
| 24 clientes, orden inverso | Konae base | 10.932,3 | 3,97 | 0 | 0 | 295,5 |

En los [ocho bloques](http.tsv) no hubo HTTP 504, fallos de transporte ni respuestas con filas incorrectas. En Konae los contadores de Usage por app coincidieron con las peticiones que registró k6 y los doce workers conservaron sus PID entre las dos muestras de cada bloque. A tasa fija, la CPU por lectura correcta incluye también el trabajo de los rechazos.

### CPU por lectura sin rechazos

| Orden | Servicio | Kernel, µs | Worker, µs | Total, µs | Exceso sobre 500 µs |
| --- | --- | ---: | ---: | ---: | ---: |
| Inicial | Base | 210,36 | 509,87 | 720,23 | 220,23 |
| Inicial | Cambio | 157,92 | 383,30 | 541,22 | 41,22 |
| Inverso | Cambio | 151,51 | 367,25 | 518,76 | 18,76 |
| Inverso | Base | 150,43 | 371,78 | 522,21 | 22,21 |

Con 24 clientes la misma base pasó de 7.597 a 10.932 lecturas/s entre las dos pasadas. Al invertir el orden, la diferencia entre versiones se redujo a un 0,39 % de caudal y 4,53 µs de CPU del worker. El p95 de la nueva versión fue 0,07 ms mayor. El ensayo aislado permite atribuir menos trabajo al adaptador con 20 filas. Estas pasadas largas no demuestran una mejora sostenida del 5 % en HTTP.

Seis CPU repartidas entre 12.000 lecturas/s dejan 500 µs por lectura si el servicio puede ocuparlas por completo. En las ocho parejas cortas, la mediana de la suma del Kernel y los workers bajó de 621,88 a 597,70 µs. Todavía faltan 97,70 µs con ese reparto. El tiempo de espera del proceso en Linux no forma parte de esa CPU.

### Qué pasa cuando llegan 12.000 peticiones/s

El cambio entregó 28,5 lecturas correctas más por segundo que la base, un 0,29 %. Con una muestra por versión, la diferencia es demasiado pequeña para atribuirla al adaptador. El Kernel rechazó 60.439 de las 359.889 peticiones que recibió, un 16,79 %. Next.js completó las 358.722 que recibió. k6 omitió 1.282 iteraciones con Next.js y 116 con Konae.

En las [últimas 5.000 filas de Usage por app](fixed12-usage.tsv), las medianas de espera en cola de las lecturas correctas de la nueva versión fueron de 1,93 a 2,41 ms. Las medianas de ejecución fueron de 0,67 a 0,71 ms. En los rechazos, Usage registró medianas de 2 o 3 µs sin ejecutar el guest. k6 midió 4,81 ms de media por HTTP. Son intervalos y estadísticos distintos. Para medir qué parte de la latencia se puede evitar, conviene seguir cada petición desde la entrada HTTP hasta la admisión y la escritura de la respuesta, separando las lecturas de los rechazos.
