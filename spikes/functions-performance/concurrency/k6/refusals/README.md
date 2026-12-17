# Cuánto cuesta una lectura y cuánto cuesta rechazarla

En el primer ensayo con una oferta de 12.000 peticiones/s, la versión nueva completó 6.785 lecturas/s y Next.js completó 9.706. Ninguno sostuvo el objetivo. Para alcanzarlo con seis CPU disponemos de 500 µs de CPU por lectura, contando el trabajo de los rechazos. Solo los workers usaron 526 µs por lectura en esa tanda de Konae. El Kernel añadió 277 µs por lectura correcta, incluidos los rechazos.

## Oferta de 12.000 peticiones/s

Cada tanda dura 30 segundos y usa hasta 576 usuarios virtuales. La columna de omitidas incluye llegadas que k6 no pudo iniciar. No llegan al servidor. El p95 corresponde a las respuestas correctas. Los [resultados HTTP](http.tsv) separan los costes por respuesta y por lectura correcta. El tiempo de CPU obtenido con los contadores de proceso se reparte entre todas las lecturas correctas, incluso cuando el Kernel también procesa rechazos.

| Tanda | Servicio | Lecturas/s | HTTP 503 | Omitidas | p95 de los 200, ms |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | Next.js | 9.706 | 0 | 68.647 | 111,71 |
| 1 | Konae con cambios | 6.785 | 151.904 | 4.499 | 30,67 |
| 1 | Konae base | 4.657 | 200.418 | 19.805 | 52,93 |

En dos intentos de repetir los 30 segundos en orden inverso, la base terminó con uno y cero workers de los doce esperados. El banco detuvo ambas series antes de medir las otras variantes. En el primer intento hubo 193 lecturas correctas, 6.437 errores 503 y 726 errores 504. k6 omitió 333.701 llegadas. En el segundo hubo 25.778 lecturas correctas, 171.505 errores 503, 272 errores 504 y 162.436 llegadas omitidas. Los dos intentos quedan fuera de la comparación porque cambió el conjunto de procesos. Los resúmenes originales figuran en el archivo de resultados. La carga del equipo varió durante ambas pruebas. No hemos aislado la causa de la pérdida de workers.

En la primera tanda con los cambios, la latencia media de los 200 fue de 10,12 ms y la de los 503 de 5,67 ms. Obtuvimos esta última restando la suma de tiempos de los 200 de la suma total y dividiendo por el número de 503, después de comprobar que todos los errores eran 503. Los contadores completos de Usage coincidieron con las 355.503 respuestas del Kernel.

Para que un fallo en un servicio no impidiera medir los demás, repetimos en bloques independientes de diez segundos en orden inverso. La base completó 117 lecturas/s con 32.004 errores 503 y 10 errores 504. La versión nueva completó 1.259 lecturas/s con 71.378 errores 503. Next.js completó 1.928 lecturas/s y una solicitud agotó el plazo de k6. El generador omitió 86.780, 35.983 y 100.309 llegadas respectivamente. La carga no fue comparable con la de la primera tanda. No calculamos una ganancia entre esas series. En las cargas que terminaron no hubo ninguna respuesta 200 con filas incorrectas.

## Carga de lectura

Docker Linux arm64, seis CPU para el servicio y tres para k6 2.4.0. Cada una de las seis apps tenía su propia base SQLite y 48 cuentas sintéticas. Cuatro de cada cinco peticiones eran públicas. La quinta rotaba entre sesiones de la app. Cada lectura debía devolver exactamente las 20 filas esperadas para la app y la cuenta. Konae usó Hono, dos workers Wasm por app y mimalloc en el Kernel. Next.js 16.4.6 usó seis procesos de Node 26.0.0. Ambos accedieron desde k6 por loopback.

Comparamos la base `c97655fc` y la versión `32e85b73` con los mismos ejecutables de StarlingMonkey y del runner. Los dos binarios de producción se compilaron en release con Rust 1.95.0 y sin los controles del ensayo de rechazos.

Con 24 clientes, tras cinco segundos de calentamiento y 30 de medida, la base completó 4.178 lecturas/s, la versión nueva 5.166 y Next.js 10.687. No hubo errores. El p95 fue de 14,27, 9,59 y 6,44 ms respectivamente.

El equipo compartía CPU con otros procesos. El coste del mismo worker bajó de 758 a 674 µs entre esas dos ejecuciones. En [ocho parejas de bloques de cuatro segundos](paired.tsv), la versión nueva ganó cinco veces en caudal y seis en CPU del Kernel. La mediana del cambio por pareja fue +7,64 % en lecturas/s, −5,13 % en CPU del Kernel y −3,38 % en CPU del worker. La variación entre bloques impide atribuir todo el cambio al código. La prueba usa dos copias independientes de las apps y alterna cuál se mide primero.

## Cómo separar los rechazos

Una compilación de diagnóstico pone a cero la admisión por app. Las peticiones pasan por HTTP y el control real de permisos. No arrancan workers. k6 comprueba en cada respuesta el estado 503, el código `queue_full` y la forma de `traceparent`. El control sin captura omite el envío del evento de rechazo a Usage. Solo existe en la copia de laboratorio.

Medimos el tiempo de CPU del proceso con `/proc/PID/stat` y el del hilo `konae-usage` con `schedstat`. La cifra del Kernel incluye la del hilo. El escritor también registra otros eventos cuando los hay. El coste de crear y encolar el evento ocurre fuera de ese hilo. Por eso el tiempo del escritor no equivale al ahorro de omitir la captura.

Cada [serie de rechazos](refusals.tsv) alterna tres rondas por variante y tipo de acceso. k6 ofrece 6.000 peticiones/s, repartidas entre las seis apps. Los bloques duran cinco segundos en la primera serie y cuatro en la repetición. La cola vacía de permisos reproduce la ruta de rechazo. No reproduce la contención entre lecturas y rechazos de un servicio saturado.

| Acceso | Variante | CPU del Kernel, µs/503 | CPU del escritor, µs/503 |
| --- | --- | ---: | ---: |
| Público | Base | 107,5 | 21,0 |
| Público | Cambios | 100,0 | 18,6 |
| Público | Base sin captura | 68,4 | 0,0 |
| Con sesión | Base | 176,2 | 18,7 |
| Con sesión | Cambios | 193,3 | 19,9 |
| Con sesión | Base sin captura | 165,4 | 0,0 |

La tabla recoge las medianas de la repetición. En la primera serie la ruta pública cambió en sentido contrario, de 117 a 125 µs. No hay evidencia de una mejora general del 503. Las dos series sumaron 956.138 rechazos comprobados. Los contadores de las versiones con captura coincidieron con los 636.807 rechazos que recibieron.

La ruta con sesión autentica al usuario antes de rechazar la solicitud. La diferencia entre rutas también incluye el trabajo previo a la admisión. Conviene medir por separado la resolución de la app, los bloqueos y la consulta de sesión. Adelantar el 503 a la validación impediría distinguir las solicitudes sin sesión de las que tienen permiso.

## Qué cambió en el Kernel

En `9f7ca7bb`, el Kernel comprueba el estado HTTP, las cabeceras y los límites de bytes antes de decidir si necesita serializar la respuesta para medirla. Cada byte de entrada puede ocupar hasta seis bytes en JSON. La cota incluye el envoltorio y ocho bytes por pareja de cabeceras. Si la cota supera el presupuesto, el serializador decide como antes. La ruta de dominios también evita analizar Host cuando la instalación carece de dominio de rutas.

En Linux con una CPU, el validador aislado tardó 2.398 ns antes y 34 ns después con un cuerpo de 2.841 bytes y una cabecera. Con 200.000 bytes, ambas versiones tardaron unos 162 µs. Coincidieron en 720 comparaciones. Las pruebas del Kernel cubren el último byte permitido y el primer exceso con caracteres escapados.

En `32e85b73`, el escritor de Usage obtiene una sentencia por tipo de muestra y lote. Antes consultaba la caché de sentencias por fila. Conserva el orden, la transacción, las muestras y la poda. En SQLite en memoria con una CPU y 15 rondas alternas, los lotes de 512 peticiones pasaron de 809 a 694 ns por rechazo y de 1.560 a 1.327 ns por lectura con una acción. Las dos versiones escribieron las mismas 4.800 filas de comprobación. La medición solo cubre los INSERT. El escritor también agrupa eventos, abre transacciones y poda el historial.

## Qué descartamos

El prototipo de StarlingMonkey lee una cabecera simple sin pasar por el generador de Headers. Los 15 casos coincidieron. En una segunda serie sin compilación simultánea, el prototipo consumió menos CPU en 24 de 64 parejas de bloques de 100 lecturas. El cambio mediano fue +1,09 %. El prototipo también podría ejecutar dos veces un getter de Map.prototype.size al volver al iterador. El adaptador de la PR conserva el comportamiento anterior.

## Cómo verificar Usage

El commit `c353d2cc` añade `BENCH_USAGE_BARRIER=1` al banco de pruebas. Usa una instalación exclusiva para que los contadores solo incluyan el tráfico de la prueba. Antes del calentamiento, el banco lee el total diario acumulado de cada app. Suma las tres peticiones de comprobación y los HTTP de k6 y espera a que coincidan los seis contadores. Repite la comprobación al terminar la carga. Si faltan eventos tras ocho segundos o sobran eventos, falla la prueba. Las últimas 5.000 muestras por app describen el final de la carga. Los totales de HTTP proceden de k6.

Desde el directorio de k6 se puede repetir la comparación a tasa fija con una biblioteca Linux de mimalloc para la arquitectura del contenedor.

```sh
BENCH_USAGE_BARRIER=1 BENCH_MIMALLOC=/ruta/libmimalloc.so.2 \
  bash docker.sh "$(mktemp -d)" --target-rps 12000
```

## Aislamiento

Con la cola llena, la ruta de sesión devolvió 401 en las seis apps al omitir la cookie, malformarla o presentar una sesión de otra app. Las sesiones válidas recibieron 503. Con capacidad, ambos binarios devolvieron 200 con las filas del usuario correcto y 401 en los mismos tres casos. Las pruebas no modifican la autenticación, las cuotas ni el ciclo de vida de Wasmtime.

En el Kernel pasaron 70 pruebas de validación, admisión, trazas, rutas y Usage. Otras cuatro requieren procesos reales. Una superó el límite de preparación del componente en el primer intento. Las cuatro pasaron al repetir con caché y después al empezar con otra caché vacía. El entorno no tenía el runner histórico de IPC v1.

Pasaron los 11 casos seleccionados del runner Wasm. Cinco superaron el plazo de Wizer con dos pruebas en paralelo y pasaron al repetir en serie sin ampliar límites. La copia de prueba amplió a 132 invocaciones la restauración de páginas tras un error. También se verificaron los objetos globales, el contexto del actor, la cancelación, el acceso a filas y el crecimiento de memoria.
