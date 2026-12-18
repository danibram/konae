# Cuánto cuesta repartir el segundo worker

El Kernel actual deja que una app conserve su segundo worker mientras lo use al menos una vez cada 250 ms. Con seis apps ocupadas y ocho workers, las dos que consiguieron un segundo proceso al principio de la prueba mantuvieron la ventaja. El [parche experimental](../rotate.patch) redujo la diferencia, pero en la prueba a ritmo fijo aumentaron los errores 503. Mantendría el planificador actual.

## Las seis apps leen sin pausa

Cada app tuvo cuatro clientes que esperaban la respuesta para enviar la siguiente petición. La columna de diferencia compara la app más rápida con la más lenta dentro de cada tanda.

| Orden | Kernel | Lecturas/s | App más lenta | App más rápida | Diferencia | p95 ms | PID distintos observados |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | Actual | 5711 | 744 | 1363 | 83 % | 8,02 | 8 |
| 2 | Rotación | 5854 | 947 | 1036 | 9 % | 7,84 | 91 |
| 3 | Rotación | 4827 | 757 | 850 | 12 % | 10,28 | 99 |
| 4 | Actual | 6218 | 805 | 1494 | 86 % | 7,24 | 8 |

El Kernel actual sirvió 357.944 lecturas y la variante 320.474 en dos tandas de 30 segundos cada uno. La rotación ganó un 2,5 % en la primera pareja y perdió un 22,4 % en la segunda. En conjunto sirvió un 10,5 % menos. El reparto mejoró en ambas parejas, pero la app más lenta solo ganó caudal en la primera. No hubo errores en estas cuatro tandas.

El parche permite que una app con un solo worker ocupado tome un hueco de otra app que tiene al menos dos. La petición debe haber encontrado agotados los permisos de ejecución de su app antes de pedir uno. Cuando el planificador habitual no encuentra un candidato, el parche permite reasignar un hueco libre de uso reciente como máximo una vez cada 250 ms en todo el Kernel. No interrumpe peticiones. El Kernel cierra el proceso anterior antes de arrancar otro y mantiene el permiso durante el cambio.

Cada segundo registramos los PID de los hijos del Kernel. Podemos perder procesos breves entre muestras. Los 99 PID distintos de la tercera tanda nunca estuvieron activos a la vez. La prueba mide el efecto conjunto del cambio de reparto y de los reinicios, sin atribuirles por separado la pérdida de caudal.

## Dos apps saturadas y cuatro a 100 lecturas/s

Las dos primeras apps mantuvieron cuatro clientes cada una. k6 reservó 16 clientes por cada app ligera. Los percentiles de las apps ligeras muestran el mínimo y el máximo de los cuatro p95.

| Política | Lecturas/s de las dos saturadas | Lecturas/s de las cuatro ligeras | p95 ligeras, ms | 503 |
| --- | ---: | ---: | ---: | ---: |
| Actual | 5031 | 400 | 2,81 a 3,02 | 0 |
| Rotación | 5239 | 400 | 2,88 a 3,00 | 0 |
| Actual, máximo de un worker por app | 3480 | 400 | 1,84 a 2,00 | 9 |

Con un solo worker por app, las dos saturadas perdieron un 31 % de caudal. Las cuatro ligeras esperaron menos en el p95, pero recibieron los nueve errores. Con dos workers por app, el límite global de ocho permite dos para cada app saturada y uno para cada ligera. La variante registró diez PID distintos en esta tanda. La diferencia de caudal entre las dos primeras filas procede de una sola pareja de pruebas.

## Seis apps con el mismo tráfico y límites distintos

En la siguiente serie usamos el Kernel sin parche. Las seis apps mantuvieron cuatro clientes cada una. La suma de RSS incluye al Kernel y sus hijos. Puede contar páginas compartidas varias veces.

| Límite global | Máximo por app | Lecturas/s | App más lenta | App más rápida | p95 ms | RSS MiB |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 8 | 1 | 6021 | 971 | 1018 | 5,97 | 185 |
| 12 | 2 | 5813 | 960 | 1002 | 7,30 | 310 |
| 8 | 2 | 6094 | 791 | 1459 | 7,37 | 229 |

Con `KONAE_FUNCTIONS_APP_SLOTS=1` las seis apps usaron seis procesos. Con `KONAE_FUNCTIONS_INSTANCES=12` y dos por app usaron doce. En ambos extremos la diferencia entre las apps quedó por debajo del 5 %. Los seis procesos ocuparon 125 MiB menos y obtuvieron el mejor p95 de esta serie.

Los tiempos del Kernel ayudan a interpretar el resultado. Con doce procesos la mediana de la espera en cola bajó de 2,26 a 1,06 ms, mientras que la de ejecución subió de 0,71 a 1,26 ms. Son medianas de las seis medianas por app, tomadas al final de las tandas. Las doce instancias compartían las mismas seis CPU. Aumentar el número de procesos acortó la cola sin aumentar el caudal frente a seis.

Usaría un worker por app como punto de partida para instalaciones con muchas apps que leen sin pausa a ritmos parecidos. Para tráfico desigual mantendría dos como límite por app. Medimos una sola tanda por configuración en esta serie.

## Ritmo fijo de 3600 lecturas/s

Cada app recibió 600 lecturas/s con 64 clientes preasignados. Los percentiles incluyen las respuestas de error.

| Política | Lecturas correctas/s | 503 | Iteraciones omitidas | p95 ms |
| --- | ---: | ---: | ---: | ---: |
| Rotación, ocho workers | 3559 | 1235 | 0 | 8,47 |
| Actual, ocho workers | 3593 | 217 | 0 | 3,76 |
| Actual, doce workers | 3581 | 538 | 16 | 3,75 |

Ninguna de las tres tandas pasó el criterio de cero errores. Con doce workers k6 omitió también 16 peticiones antes de enviarlas. Probamos cada configuración una sola vez a ritmo fijo y las [mediciones anteriores](../README.md) variaron entre repeticiones. No usaría estas cifras para fijar una capacidad garantizada.

En las trece tandas k6 verificó 1.986.838 lecturas correctas. Ninguna respuesta con estado 200 contenía filas distintas de las esperadas. Las otras 1999 respuestas fueron errores 503. La prueba comprueba los datos devueltos en estas rutas. No cubre todas las formas de aislamiento del motor.

## Cómo se midió

Usamos Docker Linux arm64 sin red externa, las CPU 0 a 5 para el Kernel y sus procesos y las CPU 6 a 8 para k6. Cada tanda arrancó un Kernel nuevo con las mismas seis apps. Tras cinco segundos de calentamiento, k6 midió treinta segundos. El Kernel admitía hasta ocho peticiones por app y 64 en total. Solo cambiamos la política de reparto o los límites de workers. Una de cada cinco lecturas usó una de las 48 cuentas de su app. k6 comprobó las 20 filas de cada respuesta HTTP 200. El cliente también comprobó antes de cada tanda que la ruta privada rechazaba una petición sin sesión.

Las primeras nueve tandas usaron un controlador provisional y las cuatro últimas el controlador integrado con las mismas apps y binarios. La [orden de reproducción](../README.md#comparar-el-reparto-de-workers) usa el controlador integrado para las trece. Consulta los [totales](results.tsv), el [detalle de k6 por app y tipo de lectura](details.tsv) y las [muestras finales del Kernel](usage.tsv). Las muestras del Kernel contienen las últimas 5000 invocaciones por app. En las apps ligeras incluyen lecturas de tandas anteriores. Las tablas de este informe usan el cliente y los contadores de procesos.
