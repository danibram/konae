# Qué espera una lectura cuando la app tiene dos workers

A 12.000 lecturas/s, la espera por uno de los dos workers de la app ocupó el 90,6 % de la cola media en las respuestas correctas de la prueba instrumentada. La selección del proceso ocupó menos del 0,1 %. Corregimos el orden de devolución de los permisos y separamos las muestras de Usage por resultado.

## Comparación con Next.js

Con cuatro clientes por app, Konae sirvió 8.758 lecturas/s y Next.js 13.924. Cada cliente esperó la respuesta antes de pedir otra lectura. No hubo errores en estas dos tandas. En la prueba a ritmo fijo, k6 programó 2000 lecturas/s por app y preasignó 96 clientes a cada una.

| Servidor | Carga | Segundos | Correctas/s | HTTP 503 | Sin iniciar | p95 de las correctas en ms | p99 de las correctas en ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 24 clientes | 90 | 13.924,0 | 0 | 0 | 4,996 | 8,537 |
| Konae | 24 clientes | 90 | 8.758,2 | 0 | 0 | 5,003 | 6,728 |
| Next.js | 12.000/s | 30 | 11.416,3 | 0 | 17.462 | 53,355 | 101,121 |
| Konae | 12.000/s | 30 | 7.235,6 | 141.362 | 1.517 | 28,049 | 42,611 |

Los [resultados](full/results.tsv) separan los errores del servidor de las solicitudes que k6 no pudo iniciar. A ritmo fijo, Konae rechazó el 39,4 % de las solicitudes recibidas. Ninguna respuesta con estado 200 contenía filas incorrectas. El [detalle](full/details.tsv) agrupa las peticiones por app, ruta y ventana de 30 segundos.

En la [prueba con 24 clientes](full/costs.tsv), los workers consumieron 458,7 µs de CPU por lectura y el Kernel 186,7 µs. A plena ocupación, seis CPU permiten gastar 500 µs por lectura para sostener 12.000/s. La suma observada fue de 645,4 µs.

## Efecto del límite por app

El límite de admisión cuenta las solicitudes que ya han entrado en la app, incluidas las que se están ejecutando. Cada app conserva dos workers. Comparamos ocho, cuatro y seis solicitudes admitidas por app y repetimos en sentido inverso. Cada bloque duró doce segundos después de tres de calentamiento. Todos recibieron una tasa programada de 12.000/s entre las seis apps.

| Admitidas por app | Correctas/s en cada pasada | Rechazos en cada pasada | Cola de las correctas en ms | p95 de las correctas en ms |
| --- | ---: | ---: | ---: | ---: |
| 8 | 7.002 y 6.618 | 40,9 % y 44,0 % | 4,19 y 4,19 | 32,29 y 32,60 |
| 4 | 6.929 y 7.091 | 42,0 % y 40,6 % | 1,14 y 1,17 | 24,14 y 22,52 |
| 6 | 7.042 y 6.949 | 40,9 % y 41,4 % | 2,63 y 2,74 | 25,18 y 25,78 |

Cada valor de cola es la mediana de las seis medianas por app de las [muestras con resultado correcto](caps/usage-outcomes.tsv). Tomamos las últimas 5000 muestras por app y separamos los resultados dentro de esa ventana. El [resumen de k6](caps/results.tsv) cuenta las peticiones de toda la tanda. Los rechazos se calculan sobre las solicitudes recibidas, sin las iteraciones omitidas por k6.

Con cuatro solicitudes admitidas en vez de ocho, la espera de las lecturas correctas cayó alrededor del 72 % en las dos pasadas. El p95 de esas lecturas bajó entre 8 y 10 ms. El caudal y la proporción de rechazos mejoraron en una pasada y empeoraron en la otra. Conservamos los límites predeterminados.

En la [prueba de 30 segundos](full/usage-outcomes.tsv) con ocho solicitudes admitidas por app, la mediana de las medianas de cola fue de 3,96 ms para las lecturas correctas y de 2 µs para los rechazos. La ejecución de las correctas tardó 0,92 ms según el mismo cálculo. Al [mezclar ambos resultados](full/usage.tsv), las cifras bajan a 2,67 ms de cola y 0,51 ms de ejecución.

## Dónde esperó la petición

Instrumentamos el Kernel de `8f6b56a2` antes de cambiar el orden de los permisos. En la primera tanda, 24 clientes hicieron 176.912 lecturas correctas en 18 segundos. En la segunda, k6 programó 12.000 lecturas/s durante 24 segundos. Recibió 218.522 respuestas correctas y 69.157 errores HTTP 503. Omitió 327 iteraciones. Solo las lecturas correctas entran en el [perfil por etapas](phases.tsv). La sonda dio una muestra por cada una.

| Etapa | Media con 24 clientes en µs | Media a 12.000/s en µs | p95 a 12.000/s en µs |
| --- | ---: | ---: | ---: |
| Preparar la llamada, incluida la identidad | 73,40 | 86,75 | 396,08 |
| Esperar un permiso de worker de la app | 541,01 | 2797,02 | 5792,21 |
| Reservar el proceso y tomar su bloqueo | 2,57 | 2,84 | 4,67 |
| Preparar la entrega al hilo del Kernel | 2,95 | 3,92 | 9,71 |
| Esperar a que Tokio inicie el trabajo bloqueante | 137,44 | 187,90 | 894,04 |
| Comprobar el paquete publicado | 7,58 | 8,75 | 11,83 |
| Cola completa | 764,96 | 3087,18 | 6368,75 |

La cola que registra Usage empieza al entrar en la función HTTP y acaba tras comprobar el paquete. A 12.000 lecturas/s, la espera por el permiso de la app representó el 90,6 % de ese tiempo. Antes de pedir el permiso, las peticiones públicas tardaron 15,8 µs de media y las privadas 371,6 µs. La diferencia incluye la autenticación y la espera para consultar la identidad.

Con 24 clientes, Linux registró [405 µs de CPU y 403 µs de espera para ejecutar](costs.tsv) por lectura en los hilos de los workers. Los tiempos de Linux se solapan con los intervalos del Kernel. Sumarlos a la tabla contaría parte del tiempo dos veces.

## Cuándo se devuelve el permiso global

La app puede usar dos workers y el Kernel doce en este ensayo. Cuando termina una invocación, el Kernel devuelve los permisos de la app y de ejecución global. Antes podía despertar al siguiente solicitante de la app mientras el permiso global seguía ocupado. Si el resto de los permisos también estaba en uso, el hilo podía dormir 5 ms antes de reintentar. Ahora el Kernel devuelve el permiso global antes de avisar de que el worker está disponible.

La prueba de regresión comprueba el estado del semáforo global en el instante en que Tokio despierta al solicitante. En otra prueba mínima, forzamos el intento de adquisición en ese mismo instante. Los 10.000 intentos encontraron el permiso ocupado con el orden anterior y libre con el nuevo. La prueba fuerza ese orden de ejecución y no mide la frecuencia con tráfico real.

En la tanda instrumentada a 12.000/s, solo [213 de 218.522 llamadas correctas](tails.tsv) tardaron al menos 5 ms desde que entraron en el runner hasta pedir la primera acción. Ese intervalo incluye el posible reintento y el trabajo de JavaScript. Por tanto, como máximo el 0,10 % de esas llamadas pudo sufrir esa pausa directamente. La espera del permiso de la app superó o igualó 5 ms en 20.019 llamadas.

## Qué descartamos

Limitamos las ejecuciones simultáneas a seis, ocho y diez con un semáforo adicional antes de enviar trabajo a Tokio. Los doce procesos siguieron disponibles. En [dos pasadas en orden inverso](sweep/costs.tsv), seis y ocho redujeron la espera por CPU en los workers y también el caudal. Con diez, una pasada mejoró y la otra empeoró. El propio control osciló entre 6328 y 8568 lecturas/s. Mantenemos los límites anteriores.

También probamos el cambio de orden junto con tres ajustes. Para las peticiones sin cuerpo evitamos crear el canal de entrada. En los GET conservamos la validación de cabeceras y omitimos la huella de idempotencia. Cuando la app ya tenía una entrada activa, evitamos recorrer el registro de permisos para retirar las entradas caducadas.

En [24 parejas](http.tsv) con 1.568.245 lecturas correctas, la combinación ganó nueve veces en caudal. El cambio mediano fue de −1,02 % en lecturas/s y +1,90 % en p95. Descartamos los tres ajustes. Esta prueba no aísla el efecto del orden de devolución de los permisos.

Cada Kernel arrancó con una copia independiente de las bases. Los grupos de workers usaron UID distintos para mantener el límite de 64 hilos por usuario. Tras cinco segundos de calentamiento por versión, alternamos bloques de cuatro segundos. Invertimos el orden de arranque y el UID de los grupos tras las primeras doce parejas. La columna `first` identifica el primer Kernel de cada serie.

## Cómo se midió

Usamos Docker Linux arm64 sin red externa, Wasmtime 48.0.11, k6 2.4.0, Hono 4.13.19 y Next.js 16.4.6. El servidor disponía de las CPU 0 a 5 y k6 de las CPU 6 a 8. Next.js arrancó un proceso por app. Konae usó un Kernel con mimalloc 2.0.9 y dos workers por app, con un Store y una instancia de Wasmtime nuevos por invocación. La instalación conserva su asignador y sus límites predeterminados.

Seis apps leyeron bases SQLite equivalentes en un sistema de archivos en memoria. Comprobamos que la ruta privada de cada app devolvía 401 sin sesión. Cuatro lecturas de cada cinco fueron públicas. La quinta rotó entre 48 cuentas de la app. k6 comprobó las 20 filas de cada respuesta con los valores esperados para esa app y esa cuenta.

La comparación final usó el Kernel de [5665a900](https://github.com/danibram/konae/commit/5665a9001ccd9fc2a50533ad4fa9cf3545eca205) sin sondas. Cada servidor tuvo cinco segundos de calentamiento. Las muestras de CPU por proceso de Konae incluyen tres segundos al final de cada bloque para que Usage guarde las últimas mediciones. k6 excluye esa espera del caudal. Pasaron 477 pruebas del Kernel y siete con procesos reales, incluidas las de cancelación, sustitución de workers y separación entre despliegues.
