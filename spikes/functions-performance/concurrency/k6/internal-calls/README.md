# Llamadas internas de SpiderMonkey en las lecturas de Functions

Konae no sostuvo las 12.000 lecturas correctas/s. Con seis apps y 24 clientes, la PR obtuvo una mediana de 7.085 lecturas/s y Next.js de 10.530. El worker consumió 515,98 µs de CPU por lectura en la mediana de las seis rondas. Su coste osciló entre 362,73 y 584,81 µs. Los 378 µs del [ensayo anterior](../read-budget/README.md) corresponden a otra tanda en el mismo equipo.

La expansión de funciones de hasta 64 nodos eliminó 271 llamadas locales por lectura, un 3,64 %. La sección de código creció un 27,3 %. El ahorro de CPU del worker aislado con 20 filas fue del 0,21 % en un orden y del 1,28 % en el otro. Dejamos la sonda en el banco de pruebas y mantuvimos el motor de la PR.

## Resultados de k6

Los [48 bloques de cinco segundos](blocks.tsv) incluyen seis rondas por servicio y carga. La tabla muestra las medianas de caudal y p95 de respuestas correctas, junto con los totales de las seis rondas. Las columnas de CPU son medianas de CPU por lectura correcta. A tasa fija incluyen el coste de los rechazos.

| Servicio | Carga | Correctas/s | p95 en ms | 503 | Omitidas | Kernel en µs | Worker en µs |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| PR | 24 clientes | 7.085 | 6,40 | 0 | 0 | 240,51 | 515,98 |
| 8 nodos | 24 clientes | 8.805 | 5,26 | 0 | 0 | 198,76 | 423,49 |
| 64 nodos | 24 clientes | 8.671 | 5,20 | 0 | 0 | 202,18 | 433,09 |
| Next.js | 24 clientes | 10.530 | 6,34 | 0 | 0 | N/A | N/A |
| PR | 12.000/s | 8.101 | 29,53 | 107.486 | 9.817 | 239,69 | 432,04 |
| 8 nodos | 12.000/s | 7.150 | 37,23 | 129.756 | 14.387 | 274,33 | 482,18 |
| 64 nodos | 12.000/s | 7.762 | 32,60 | 124.175 | 8.123 | 254,23 | 451,96 |
| Next.js | 12.000/s | 8.977 | 128,45 | 0 | 93.985 | N/A | N/A |

El [cambio por ronda](effects.tsv) compara cada variante con la base antes de tomar la mediana. Con 24 clientes la variante de 64 nodos ganó seis veces de seis, con un +21,88 % en lecturas/s. El coste del worker bajó un 15,72 % y el del Kernel un 15,94 % aunque el ejecutable del Kernel era el mismo. A 12.000/s la variante perdió cuatro de seis veces, con una variación del −7,54 % en lecturas correctas/s.

Repetimos [otras seis rondas](second.tsv) solo con esas dos versiones y con el orden de arranque invertido. La [variación por ronda](second-effects.tsv) fue del −2,80 % con 24 clientes y del −5,36 % a 12.000/s. El coste del worker cambió un 3,60 % y un 4,62 %, respectivamente.

## Prueba de 30 segundos por servicio

Entre las dos series alternas medimos la PR y Next.js [por separado](overview.tsv). Cada servicio pasó por cinco segundos de calentamiento antes de cada medida.

| Servicio | Carga | Correctas/s | p95 en ms | 503 | Omitidas |
| --- | --- | ---: | ---: | ---: | ---: |
| PR | 24 clientes | 5.661 | 8,32 | 0 | 0 |
| Next.js | 24 clientes | 8.944 | 7,42 | 0 | 0 |
| Next.js | 12.000/s | 8.840 | 127,04 | 0 | 94.086 |
| PR | 12.000/s | 6.658 | 37,38 | 150.571 | 9.652 |

## Qué comprobamos

k6 validó 3.678.422 cuerpos correctos en las tres series medidas. No hubo cuerpos equivocados. Los errores fueron rechazos HTTP 503. En cada bloque de Konae comprobamos los doce PID y los recuentos de Usage de las seis apps. Ningún bloque de 24 clientes tuvo rechazos ni iteraciones omitidas.

Las pruebas de aislamiento usaron un Store y una instancia nuevos por petición. Pasaron con la PR y con ambas variantes de k6. Cubren el contrato web, el cambio de actor tras mutar la petición y provocar un error, y 132 invocaciones con cambios de memoria dispersos y densos después de un error.

## Cuántas llamadas se eliminaron

Los [recuentos por componente](call-totals.tsv) corresponden a una misma lectura de 20 filas. El número de funciones ejecutadas cuenta índices distintos. Las entradas incluyen las llamadas repetidas.

| Límite | Funciones locales | Código en bytes | Funciones ejecutadas | Entradas |
| --- | ---: | ---: | ---: | ---: |
| Base | 12.667 | 9.226.022 | 437 | 7.441 |
| 8 nodos | 12.579 | 9.232.588 | 435 | 7.420 |
| 24 nodos | 12.382 | 9.535.155 | 431 | 7.407 |
| 64 nodos | 11.568 | 11.745.165 | 416 | 7.170 |

## Qué ejecutó SpiderMonkey

La [sonda de entradas](../guest-allocations/README.md#contar-entradas-en-todas-las-funciones-locales) contó [7.441 llamadas a 437 funciones locales](entries.tsv) en una lectura pública de Hono con 20 filas. El supervisor contestó a `public.read` con las filas esperadas. Las 19 funciones identificadas en la sonda de tres fases dieron los mismos totales. El índice 6216 entró cinco veces, pero cada entrada puede ejecutar muchos pasos del intérprete. En un [perfil anterior de Linux](../worker-cpu/README.md#dónde-ejecuta-código-el-worker), ese índice reunió el 27,52 % de las muestras dentro de Wasm.

Otra sonda registró [275 llamadas indirectas](indirect.tsv), repartidas en 79 combinaciones de origen y posición en la tabla. El punto de llamada 3.120.363 de la función 6217 ejecutó 211 llamadas con 64 destinos. El más común recibió 27. Un atajo que compruebe un destino antes de consultar la tabla seguiría necesitando la ruta general en 184 de las 211 llamadas. No cambiamos el despacho indirecto.

## Comparación aislada

Usamos Binaryen 132 con `--inlining-optimizing` sobre el módulo principal del componente preparado. Igualamos los tres límites de expansión de funciones pequeñas a 8, 24 o 64 nodos. Cada variante parte de la misma sección de código. Comprobamos las firmas importadas y exportadas, las definiciones de tabla y memoria, las variables globales y los datos. El preparador de laboratorio conservó la sección de datos de cada app. Los índices locales pueden cambiar entre versiones.

En la [prueba del worker](worker.tsv) fijamos el supervisor y los workers a la CPU 3 y medimos la CPU de los hilos del worker con `schedstat`. Alternamos el orden después de dos rondas de calentamiento. Cada bloque validó la acción, el PID, el estado y todo el cuerpo. La tabla muestra la mediana de la variación por ronda respecto a la base. Un valor negativo indica menos CPU.

| Variante | 20 filas | Orden inverso | 200 filas |
| --- | ---: | ---: | ---: |
| Copia idéntica | −0,67 % | +0,24 % | −2,92 % |
| 8 nodos | −0,57 % | −1,46 % | +0,05 % |
| 24 nodos | −0,12 % | −0,95 % | +0,50 % |
| 64 nodos | −0,21 % | −1,28 % | −4,97 % |
| Funciones del adaptador preparadas de antemano | +1,11 % | +3,16 % | −4,25 % |

Cada columna de 20 filas usa 36 rondas de 113 peticiones. La de 200 filas usa 24 rondas de 81. La última variante se midió en otra serie con 50 rondas de 131 peticiones y 30 de 81, respectivamente. Adelantó la creación de dos cierres y eliminó una llamada JavaScript por fragmento de respuesta. Su control idéntico varió un +1,13 %, +2,86 % y +0,86 %. Ninguna variante superó el criterio previo de ahorrar más de un 3 % de CPU en ambos órdenes con 20 filas y confirmar el beneficio en k6.

## Carga de las seis apps

Compilamos el Kernel de `6b47426c` en modo release. Usamos el mismo runner y preparador de la [prueba anterior](../read-budget/README.md). Sus fuentes no cambiaron. En Docker Linux arm64 el servicio usó las CPU 0 a 5 y k6 2.4.0 las CPU 6 a 8 de una máquina compartida. Konae usó mimalloc, dos workers y ocho admisiones por app. Next.js 16.4.6 usó seis procesos Node 26. Cada app tenía SQLite y 48 cuentas. Una de cada cinco lecturas llevaba sesión. Antes de medir comprobamos que la ruta privada rechazaba peticiones anónimas.

Cada servicio tuvo cinco segundos de calentamiento. Las rondas de k6 rotaron el orden de arranque de la carga cada dos rondas y lo invirtieron en las rondas impares. Solo un servicio recibió tráfico a la vez. A tasa fija k6 intentó iniciar 2.000 peticiones/s por app con 96 usuarios virtuales por app. Cada respuesta HTTP 200 debía coincidir con las 20 filas de la app y de la cuenta. Las pruebas de caudal excluyen las sondas. Un HTTP 503 cuenta como rechazo del servidor. Una iteración omitida indica que k6 no pudo lanzar esa petición.

Las medianas de CPU de k6 en la primera serie estuvieron entre 1,58 y 2,26 de las tres CPU asignadas. La PR ocupó 5,39 CPU con 24 clientes y 5,26 CPU bajo saturación. Incluso con las seis CPU al máximo, 12.000 lecturas/s requieren un coste conjunto de 500 µs por lectura como máximo. La mediana de la suma por bloque fue de 756,67 µs con 24 clientes. Con el cambio más amplio el tamaño de la sección de código aumentó de 9,23 a 11,75 MB para eliminar 271 entradas. El recuento no dice cuánto trabajo realiza cada llamada.

El primer intento de ejecutar las pruebas de aislamiento con los preparadores experimentales se detuvo antes de invocar la Function. Las apps de prueba declaraban tamaños de memoria o cantidades de segmentos distintos de los de Hono. Para las pruebas conservamos las secciones de memoria, variables globales, datos y número de segmentos de cada app. Las tandas de k6 usaron las secciones de Hono y no necesitaron esa adaptación.
