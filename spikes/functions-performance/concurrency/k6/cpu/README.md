# Coste de CPU de las lecturas con seis apps

Konae sirvió 5022 lecturas/s durante tres minutos, el 44 % del caudal de Next.js. No llegó al objetivo de 10.000. Ambas tandas terminaron sin errores HTTP, respuestas incorrectas ni iteraciones omitidas por k6.

| Servidor | Lecturas correctas | Lecturas/s | p50 ms | p95 ms | p99 ms | CPU del servidor | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 2.056.183 | 11.423 | 1,09 | 6,27 | 11,12 | 5,49 | 1909 |
| Konae con estado compartido | 903.985 | 5022 | 3,95 | 9,34 | 13,46 | 4,92 | 177 |

En los intervalos de 30 segundos, Konae osciló entre 3905 y 6212 lecturas/s. Next.js osciló entre 9142 y 15.696. La variación también se ve entre sesiones. En la prueba anterior Next.js sirvió 16.858 lecturas/s. Comparar solo las cifras de días o sesiones distintas puede ocultar un cambio de rendimiento. En esta sesión las seis apps de Konae sirvieron entre 832 y 846 lecturas/s cada una.

## Qué falta para 10.000 lecturas/s

El Kernel consumió 397 µs de CPU por lectura y los workers 583 µs. Los 980 µs en conjunto excluyen las esperas sin CPU. El coste de los workers incluye ejecutar JavaScript, inicializar y destruir la instancia, procesar mensajes y devolver la respuesta. Esta medición no separa esos costes.

Con seis CPU al 100 %, 10.000 lecturas/s dejan 600 µs de CPU por lectura. Haría falta reducir el coste conjunto al menos un 39 %. Con el uso observado de 4,92 CPU, el presupuesto sería de 492 µs. Incluso si el Kernel no consumiese tiempo, los workers por sí solos excederían ese segundo presupuesto. La siguiente medición útil es separar el coste de ejecutar el handler y el de restaurar memoria bajo carga concurrente.

## Qué cambió en el Kernel

En la ruta HTTP, seis capas de Axum recibían copias del estado de la instalación. Ahora comparten una referencia. Las comprobaciones de mantenimiento y cabeceras consultan el despliegue actual y extraen los campos que necesitan. Cuando una Function pasa al hilo de ejecución, el Kernel comparte con ese hilo la versión que acaba de comprobar bajo el bloqueo de publicación. Una petición nueva vuelve a resolver la app y a comprobar permisos. No hay caché de respuestas, filas ni sesiones.

Las pruebas cortas siguieron el orden original, compartida, trazas, trazas, compartida, original. Las tandas duraron 15 segundos cada una. La tercera variante también reservaba menos espacio inicial para las trazas y omitía la tarea de lectura de un cuerpo que ya había terminado.

| Variante | Lecturas/s, ida | Lecturas/s, vuelta | p95 ms, ida y vuelta | CPU del Kernel por lectura | CPU de los workers por lectura |
| --- | ---: | ---: | ---: | ---: | ---: |
| Original, `94dcb067` | 4650 | 4567 | 10,08 y 9,09 | 487 µs | 619 µs |
| Estado compartido | 5950 | 5693 | 7,46 y 8,04 | 360 µs | 523 µs |
| Estado compartido y trazas más pequeñas | 5025 | 6169 | 9,43 y 6,85 | 364 µs | 546 µs |

Con el estado compartido pasamos de 138.318 a 174.748 lecturas correctas en 30 segundos por versión. Es un 26,3 % más en esta serie. Los tiempos de CPU de la tabla suman ambas tandas por versión y dividen por las lecturas correctas. También bajó el consumo de los workers aunque el ejecutable era idéntico. Dos repeticiones por variante no permiten atribuir al código todo el aumento de caudal.

La tercera variante sirvió 167.946 lecturas en total. Su RSS fue de 169 y 170 MiB frente a 182 y 189 MiB con el estado compartido. Conservamos solo el cambio de estado compartido, que ganó las dos comparaciones con la versión original y obtuvo el mayor caudal agregado.

## Afinidad de CPU

En otras cuatro tandas de 15 segundos probamos el Kernel con estado compartido. En las dos tandas centrales fijamos los hilos de cada worker a una CPU distinta después del calentamiento. El Kernel conservó acceso a las seis CPU. Verificamos las afinidades desde el contenedor. Los límites de ejecución y la identidad de los procesos no cambiaron.

| Afinidad | Lecturas/s, ida | Lecturas/s, vuelta | p95 ms, ida y vuelta |
| --- | ---: | ---: | ---: |
| Linux elige entre seis CPU | 6239 | 6484 | 7,20 y 6,41 |
| Una CPU por worker | 6542 | 6530 | 5,99 y 5,89 |

La afinidad fija pasó de 190.914 a 196.141 lecturas en los mismos 30 segundos, un 2,7 % más. El p95 bajó en ambas parejas. No probamos esta configuración durante tres minutos ni con tráfico desigual. La variación entre tandas con afinidad libre fue mayor que la ganancia conjunta. El Kernel conserva el reparto de CPU de Linux.

## Aislamiento

El Kernel final pasó 127 pruebas de rutas, mantenimiento, seguridad, trazas y ejecución. El caso nuevo reasigna un dominio sin reiniciar el servidor y comprueba que la petición siguiente ve el nombre de la app que ahora ocupa el dominio. Ejecutamos además dos de las nueve pruebas opcionales con procesos reales. Una comprueba autenticación, transacciones, publicación, plazos y Usage por HTTP. La otra comprueba que al reasignar una plaza entre apps cambia el proceso.

El binario de StarlingMonkey pasó los 34 casos funcionales de `worker_isolation`. Verifican, entre otras cosas, el estado global, las capacidades, la cancelación y la restauración de memoria tras escrituras dispersas y densas seguidas de un error. En la primera ejecución pasaron 33 casos. El de firmas no encontró las claves desde el directorio temporal de compilación y pasó al repetirlo desde la carpeta del runner. Las dos sondas de rendimiento de esa suite quedaron fuera. El cambio no toca el motor ni la creación de un Store y una instancia nuevos en cada petición.

## Carga y límites

Usamos Docker Linux arm64 sin red externa. El servidor tenía las CPU 0 a 5 y k6 las CPU 6 a 8. Next.js arrancó un proceso por app en modo producción. Konae usó un Kernel con seis workers, uno por app. El Kernel corría como UID 10001 y los workers como UID 10002. Todas las versiones usaron el mismo preparador y el mismo runner. Antes de medir cada servidor comprobamos que una petición sin sesión a la ruta privada devolvía 401.

Cada app tenía cuatro clientes que esperaban la respuesta para enviar otra petición. Una lectura de cada cinco usaba sesión y rotaba entre 48 cuentas de esa app. k6 comprobó los 20 identificadores y valores de cada respuesta. El conjunto de datos y el código de las apps son los de la [comparativa anterior](../README.md). Cada tanda empezó con un servidor nuevo y cinco segundos de calentamiento. Las dos tandas largas duraron 180 segundos cada una. Medimos primero Next.js y después Konae. No repetimos las tandas largas en orden inverso.

Los contadores de Linux proceden de los campos de tiempo en modo usuario y en modo sistema de `/proc/PID/stat`. Tomamos una lectura antes de lanzar k6 y otra tras esperar tres segundos al terminar, para incluir el trabajo pendiente de Usage. Separamos el Kernel de los seis procesos hijos. No sumamos los tiempos de hijos al tiempo del padre. Para cada grupo dividimos el tiempo de CPU acumulado por todas las lecturas correctas. Estos tiempos incluyen el trabajo de fondo de los procesos y excluyen el tiempo en cola sin CPU. El p95 de HTTP procede de k6. La memoria es la mediana de la suma de RSS del servidor y sus hijos, que puede contar varias veces las páginas compartidas.

## Repetir la comparación

Desde la raíz del repositorio ejecuta lo siguiente con las [dependencias de la prueba de k6](../README.md#repetir-la-prueba).

```sh
out=$(mktemp -d)
bash spikes/functions-performance/concurrency/k6/docker.sh "$out" --reads
cat "$out/results.tsv" "$out/cpu.tsv"
```

El modo `--reads` ejecuta las dos tandas de 180 segundos con los binarios actuales. Para las mediciones de este informe usamos el mismo cliente con un controlador temporal que también alternaba los binarios de las pruebas cortas. El binario compartido se compiló antes de ajustar la sangría y añadir el caso de prueba sobre la reasignación de un dominio.

Las tablas contienen los [totales](results.tsv), el [detalle por app, ruta e intervalo](details.tsv), el [coste de CPU por lectura](cpu.tsv) y las [últimas 5000 invocaciones por app](usage.tsv). Las filas de CPU separan el proceso principal del conjunto de seis workers. La columna `correct` repite el denominador de cada tanda en ambas filas. Si cambia un PID entre las dos muestras, el análisis rechaza el cálculo de CPU.
