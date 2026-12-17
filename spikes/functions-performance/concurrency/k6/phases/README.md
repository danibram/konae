# En qué gasta CPU una Function de lectura

En la repetición con 24 clientes, el worker consumió 457,93 µs de CPU por lectura. Los tramos anterior y posterior a la acción sumaron 310,30 µs, el 67,8 % del total. Mantener la entrada compartida y resolver el GET sin pasar por Hono fue el cambio más rentable entre los que medimos en esta app. Con el runner normal de la PR, el GET directo sostuvo 10.528 lecturas/s frente a 9.694 de Hono durante un minuto.

## Cómo se midió

Los [476,8 µs anteriores](../row-replies/sustained/cpu.tsv) salieron de dividir la CPU de doce workers entre las 736.557 lecturas correctas de una tanda. El servidor usaba el [prototipo combinado](../row-replies/README.md) que devuelve una referencia al Kernel cuando las filas no cambian. Linux registró además [483,7 µs de espera para ejecutar](../row-replies/sustained/linux.tsv) por lectura. Esa espera queda fuera de la cifra de CPU.

Esta sesión usa Docker Linux arm64, seis apps SQLite y dos workers por app. El servidor usa las CPU 0 a 5 y k6 2.4.0 las CPU 6 a 8. Cada cliente espera la respuesta antes de pedir otra lectura, salvo en la prueba de tasa fija. Cada GET devuelve 20 filas. Una petición de cada cinco usa una de las 48 cuentas de la app. El banco comprueba el rechazo HTTP 401 de las lecturas privadas sin sesión. k6 compara cada HTTP 200 con las filas exactas de la app y la cuenta.

La sonda lee el reloj de CPU del hilo en 15 puntos. Para incluir la limpieza en la cabecera de diagnóstico, destruye el Store y la instancia antes de enviar el mensaje. El runner normal lo hace después. En consecuencia, las tandas con sonda sirven para localizar costes. Las comparaciones finales usan el runner sin sonda. Todos los casos conservan una instancia y un Store nuevos por petición.

## Coste por lectura con Hono y entrada compartida

Con el prototipo combinado, k6 recogió un perfil completo de 416.178 respuestas con 24 clientes y 249.409 con seis. Todas usaron la referencia. Los tiempos son medias en µs de CPU ponderadas por lecturas en dos tandas por nivel, de 24 y 18 segundos respectivamente. Cada una tuvo cinco segundos de calentamiento. La columna de 24 clientes corresponde a la configuración que produjo los 477 µs anteriores.

| Tramo | 6 clientes | 24 clientes |
| --- | ---: | ---: |
| Leer el comando | 10,87 | 10,63 |
| Preparar el puente y localizar el componente | 1,08 | 1,19 |
| Crear el Store | 1,77 | 2,10 |
| Instanciar el componente | 12,02 | 14,92 |
| Preparar la entrada y localizar la función | 1,48 | 1,84 |
| Entrar en Wasm y llegar a la acción | 145,06 | 184,31 |
| Comprobar y enviar la operación | 6,24 | 6,46 |
| Recibir y decodificar la respuesta | 8,39 | 8,51 |
| Resolver la operación | 1,03 | 1,15 |
| Volver a Wasm y preparar el cuerpo | 103,35 | 125,99 |
| Terminar el manejador | 26,07 | 32,05 |
| Validar la salida y preparar el mensaje | 1,54 | 2,01 |
| Destruir la instancia y el Store | 44,05 | 60,91 |
| Resto del proceso fuera de las marcas | 5,80 | 5,88 |
| Total de los workers según Linux | 368,75 | 457,93 |

El incremento fue de 89,18 µs por lectura al subir de seis a 24 clientes. Los tramos anterior y posterior a la acción explican 61,89 µs de esa diferencia. Incluyen los enlaces del componente, StarlingMonkey, el código JavaScript y las conversiones entre el motor y Rust. La sonda no mide SQLite, que se ejecuta en el Kernel. Tampoco mide como CPU el tiempo bloqueado esperando la respuesta.

En otra tanda de 214.999 lecturas a 24 clientes, el mismo runner instrumentado con el preparador y el Kernel de la PR consumió 445,96 µs sin usar referencias. Una sola tanda no permite atribuir los 11,97 µs de diferencia al cambio de protocolo.

[Intervalos por tanda](phases.tsv) · [Medias ponderadas](weighted.tsv) · [CPU por proceso](profile/cpu.tsv) · [Espera del planificador](profile/linux.tsv) · [Resultados de k6](profile/results.tsv)

## Qué cambia al variar la ruta de la app

El banco exportó cuatro variantes con las mismas acciones, montajes y permisos. Las copias usaron los mismos datos, cuentas y sesiones. La entrada compartida selecciona el manejador por la ruta de la URL. Con entradas separadas, cada Function tiene su propio módulo de entrada. En ambos casos comparamos Hono 4.13.19 con [un GET directo](direct.mjs) que comprueba el método y la ruta, llama a la misma acción y usa `Response.json`. El resto de peticiones sigue pasando por Hono. La prueba solo mide GET y no comprueba equivalencia de middleware, manejo de errores o cabeceras para otras apps.

Los cuatro servidores permanecieron activos. k6 envió tráfico a uno cada vez en bloques de cuatro segundos con 24 clientes. El banco rotó e invirtió el orden tras calentar cinco segundos cada variante. Para los tiempos de CPU tomamos la mediana de las medias de cada bloque. Para el cambio de caudal calculamos primero la diferencia porcentual frente a Hono compartido dentro de cada ronda y luego su mediana.

### Cuatro rondas con sonda y referencias

| Entrada y GET | Instanciar en µs | Llegar a la acción en µs | Preparar el cuerpo en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: |
| Compartida con Hono | 16,61 | 198,14 | 133,10 | 488,30 |
| Compartida con GET directo | 15,33 | 133,50 | 120,78 | 402,23 |
| Separada con Hono | 54,37 | 312,56 | 161,33 | 675,22 |
| Separada con GET directo | 55,02 | 244,40 | 158,16 | 601,42 |

Con la entrada compartida, el GET directo redujo el tramo previo a la acción en 64,64 µs. Separar las entradas elevó el coste de instanciación en las dos variantes. [Las cuatro rondas](cmpTrace.tsv) incluyen el resto de los intervalos.

### Ocho rondas con el runner normal de la PR

| Entrada y GET | Mediana de lecturas/s | Cambio por ronda | Rondas ganadas | CPU del worker en µs |
| --- | ---: | ---: | ---: | ---: |
| Compartida con Hono | 9.501,1 | Ref. | Ref. | 418,5 |
| Compartida con GET directo | 10.625,5 | 12,50 % | 8 de 8 | 354,0 |
| Separada con Hono | 6.840,8 | -28,34 % | 0 de 8 | 632,2 |
| Separada con GET directo | 7.621,5 | -18,52 % | 0 de 8 | 553,3 |

El GET directo con la misma entrada compartida ganó las [ocho rondas](cmpBase.tsv). La mediana de la CPU del worker bajó de 418,50 a 354,02 µs. El Kernel apenas cambió, de 174,31 a 174,11 µs. Este ahorro se obtuvo en el manejador de la app de prueba. El runtime de la PR no cambia.

## Qué cuesta cambiar de componente

Para distinguir el coste de alternar componentes del coste de un GET privado, [este ensayo](sequence.rs) usó Hono, un worker por configuración y una acción simulada, sin HTTP ni SQLite. Cada bloque hizo 160 lecturas públicas y 40 privadas. En una variante todas las privadas iban al final. En la otra, cada quinta lectura era privada. Ambas conservaron el mismo PID y comprobaron en cada petición la acción elegida, el estado, el cuerpo y el uso de la referencia. El runner creó una instancia nueva en cada petición.

El ensayo rotó el orden de los cuatro bloques durante 32 rondas tras dos de calentamiento. Las columnas de CPU muestran la mediana de las medias por bloque. La diferencia es la mediana de las diferencias dentro de cada ronda.

| Entrada | Agrupadas en µs | Intercaladas en µs | Diferencia en µs | Rondas en que intercalar costó más |
| --- | ---: | ---: | ---: | ---: |
| Compartida | 205,33 | 203,19 | -1,87 | 12 de 32 |
| Separada | 258,96 | 403,94 | +146,48 | 32 de 32 |

En las [entradas separadas](order.tsv), intercalar las lecturas añadió 27,60 µs al instanciar y 90,50 µs antes de la acción. La medición no distingue qué parte corresponde a la memoria de Wasmtime, al intérprete o a las cachés de CPU. La carga original de 477 µs ya usaba la entrada compartida. Los 146 µs representan el sobrecoste que observamos con otra distribución de componentes y no se pueden descontar de aquellos 477 µs.

## Prueba HTTP con el runner normal

Los tres servidores recibieron 24 clientes durante 60 segundos tras cinco segundos de calentamiento. Konae usó una entrada compartida, el Kernel de la PR con mimalloc y el runner sin la sonda ni las referencias experimentales. Next.js 16.4.6 usó seis procesos. La tabla sigue el orden de ejecución. Los percentiles de latencia incluyen solo las peticiones correctas. El coste de CPU divide el tiempo de proceso total entre las lecturas correctas.

| Servidor | Lecturas correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Konae con Hono | 9.694,3 | 581.738 | 0 | 0 | 4,61 | 6,45 | 171,7 | 410,9 |
| Konae con GET directo | 10.528,4 | 631.768 | 0 | 0 | 4,42 | 6,30 | 173,5 | 359,5 |
| Next.js | 17.236,2 | 1.034.210 | 0 | 0 | 4,14 | 7,47 | N/A | N/A |

[Medidas de k6](sustained/results.tsv) · [CPU por lectura](sustained/cpu.tsv) · [Espera del planificador](sustained/linux.tsv) · [Por app, sesión y tramo](sustained/details.tsv)

El GET directo aumentó el caudal un 8,6 % y redujo la CPU del worker de 410,94 a 359,51 µs. En tramos de 30 segundos pasó de 10.042 a 11.017 lecturas/s. Hono pasó de 9.604 a 9.787. Con el GET directo, el Kernel y los workers sumaron 533,04 µs. Con seis CPU, 12.000 lecturas/s requieren como máximo 500 µs por lectura, o unos 467 µs si el servidor sigue ocupando 5,60 CPU.

### 12.000 llegadas por segundo

Durante 30 segundos, k6 programó 2.000 llegadas/s por app con 96 usuarios virtuales reservados por app. Las iteraciones sin iniciar se quedaron en k6. Las peticiones que recibieron un HTTP 503 llegaron al servidor. El orden de ejecución se invirtió respecto a la prueba anterior.

| Servidor | Lecturas correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 9.728,7 | 291.877 | 0 | 68.126 | 109,55 | 191,01 | N/A | N/A |
| Konae con GET directo | 7.696,9 | 230.981 | 123.352 | 5.674 | 30,46 | 51,63 | 266,3 | 454,1 |
| Konae con Hono | 6.480,8 | 194.477 | 151.950 | 13.579 | 41,22 | 66,17 | 298,7 | 550,3 |

[Medidas de k6](fixed/results.tsv) · [CPU por lectura](fixed/cpu.tsv) · [Espera del planificador](fixed/linux.tsv) · [Por app, sesión y tramo](fixed/details.tsv)

El GET directo completó un 18,8 % más de lecturas correctas por segundo que Hono y devolvió 28.598 errores HTTP 503 menos. Las muestras de los errores indicaron `queue_full`. En el GET directo, el coste por lectura correcta subió de 533,04 a 720,40 µs de CPU al pasar de 24 clientes a la prueba a tasa fija. Esta cifra incluye el coste de los rechazos. Los percentiles de las peticiones correctas excluyen esos errores. Next.js completó 9.729 lecturas/s sin errores HTTP, aunque k6 dejó 68.126 iteraciones sin iniciar. Ninguno de los tres sostuvo las 12.000 lecturas/s en esta prueba.

k6 no detectó ningún HTTP 200 con un cuerpo inesperado. Esto comprueba las filas de cada app y sesión en este recorrido. La prueba no sustituye la batería de aislamiento del runner.

## Cómo aplicar la sonda

En la raíz de la PR en `cfcd535b`, aplica [reference.patch](../row-replies/reference.patch), [buffered.patch](../row-replies/buffered.patch) y [split.patch](split.patch) en ese orden. Recompila el Kernel, el preparador y el runner de Wasm y vuelve a preparar las Functions. El cliente de k6 usa `WORKER_PHASES=split`. La sonda añade tiempos internos a las cabeceras, por lo que su uso se limita al banco de pruebas.
