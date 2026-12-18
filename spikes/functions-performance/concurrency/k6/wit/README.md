# Registros WIT en StarlingMonkey

Con seis apps y 24 clientes, sustituir el JSON de los metadatos de entrada y salida por registros WIT bajó el caudal de 7.410 a 6.648 lecturas/s, un 10,3 %. El worker gastó 62,54 µs más de CPU por lectura. Next.js alcanzó 12.840 lecturas/s. Conservamos JSON en el runtime y dejamos los parches para reproducir el experimento.

En las [ocho rondas alternadas](paired.tsv), la variante con ambos registros perdió siete veces frente a JSON. La mediana del cambio por ronda fue del -11,28 %. El propio control osciló entre 5.469 y 8.146 lecturas/s, así que los porcentajes de esta sesión son orientativos.

## Seis apps contra Next.js

Docker Linux arm64 asignó las CPU 0 a 5 al servidor y las CPU 6 a 8 a k6 2.4.0. Konae usó dos workers por app, Wasmtime 48.0.11, Hono 4.13.19 y mimalloc en el Kernel. Next.js 16.4.6 usó seis procesos. Cada app tenía su propia base SQLite. Antes de medir comprobamos que la consulta privada sin sesión devolvía 401 y que las consultas pública y autenticada devolvían las filas previstas.

Una de cada cinco peticiones usó una sesión de las 48 cuentas de la app. k6 comparó cada respuesta HTTP 200 con las veinte filas exactas de esa app y esa cuenta. Cada servidor recibió cinco segundos de calentamiento. Las columnas de CPU suman el tiempo de usuario y de sistema por lectura correcta. Los percentiles solo incluyen peticiones correctas.

### Cuatro clientes por app

Durante 90 segundos, cada cliente esperó la respuesta antes de pedir la siguiente lectura. Las tandas se ejecutaron en el orden de la tabla. El equipo puede rendir distinto entre tandas.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Konae JSON](sustained/results.tsv) | 7.409,7 | 666.901 | 0 | 0 | 6,12 | 8,68 | 225,0 | 520,1 |
| [Konae WIT](sustained/results.tsv) | 6.648,3 | 598.374 | 0 | 0 | 6,83 | 9,93 | 233,2 | 582,7 |
| [Next.js](sustained/results.tsv) | 12.839,9 | 1.155.657 | 0 | 0 | 5,50 | 9,45 | N/A | N/A |

Con seis CPU de servidor, 12.000 lecturas/s dejan como máximo 500 µs de CPU por lectura entre todos los procesos del servidor. Según [los contadores de Linux](sustained/cpu.tsv), la referencia consumió 745,14 µs y la versión tipada 815,91 µs. Aun ocupando las seis CPU por completo, la referencia tendría que ahorrar al menos 245,14 µs por lectura, un 32,9 %. La [espera para obtener CPU](sustained/linux.tsv) queda fuera de esta suma.

### Objetivo de 12.000 lecturas/s

Durante 30 segundos, k6 programó 2.000 llegadas/s por app con 96 clientes reservados por app. Las iteraciones sin iniciar nunca llegaron al servidor. Los rechazos HTTP 503 sí consumieron CPU y su coste se incluye en las columnas de Konae.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Next.js](fixed/results.tsv) | 8.260,8 | 247.983 | 0 | 111.973 | 148,86 | 226,98 | N/A | N/A |
| [Konae WIT](fixed/results.tsv) | 4.988,5 | 149.718 | 192.321 | 17.963 | 48,59 | 78,56 | 392,8 | 708,4 |
| [Konae JSON](fixed/results.tsv) | 4.794,8 | 143.882 | 190.219 | 25.904 | 52,80 | 91,82 | 423,6 | 693,5 |

Repetimos las mismas cargas en orden inverso.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Konae JSON](repeat/results.tsv) | 4.822,1 | 144.687 | 195.948 | 19.377 | 49,19 | 85,48 | 409,7 | 663,8 |
| [Konae WIT](repeat/results.tsv) | 5.070,4 | 152.177 | 193.983 | 13.847 | 43,68 | 68,76 | 380,6 | 699,0 |
| [Next.js](repeat/results.tsv) | 8.062,0 | 242.298 | 0 | 117.746 | 153,44 | 233,95 | N/A | N/A |

WIT completó un 4,0 % y un 5,1 % más de lecturas que JSON en las dos tandas saturadas. En ambas, cada variante de Konae devolvió más de 190.000 respuestas HTTP 503. Los registros de k6 muestran rechazos `queue_full`. Ninguna variante de Konae sostuvo el objetivo. La ventaja en saturación no compensa la caída de caudal y el aumento de CPU cuando se atienden todas las peticiones.

No observamos respuestas HTTP 200 con filas inesperadas en las pruebas de k6. Los resultados de Next.js con llegadas programadas también dependen de cuántas iteraciones pudo iniciar k6 con los clientes disponibles.

## Comparación por rondas

Cada variante tuvo su propio Kernel, directorio de datos, caché y UID de workers. Todos los servidores permanecieron activos. Tras cinco segundos de calentamiento por variante, k6 dirigió los 24 clientes a una sola variante cada vez. Alternamos el orden en ocho rondas de cuatro segundos por variante. Comprobamos la identidad de los doce procesos, su ejecutable y los límites de cero bytes escritos en archivos y 64 tareas por usuario.

La tabla muestra medianas de los ocho bloques. El cambio de caudal compara cada bloque con el de JSON en la misma ronda. Las tandas cortas permiten comprobar la dirección del cambio y su variabilidad.

| Variante | Correctas/s | Cambio | Rondas con más lecturas/s que JSON | CPU del worker en µs |
| --- | ---: | ---: | ---: | ---: |
| JSON | 7.091,5 | Referencia |  | 535,8 |
| Entrada | 5.350,3 | -24,79 % | 1 de 8 | 719,0 |
| Salida | 6.380,9 | -5,61 % | 3 de 8 | 597,5 |
| Ambos | 6.369,2 | -11,28 % | 1 de 8 | 603,7 |

## Qué cuesta cruzar la frontera

La referencia entrega una cadena JSON al componente y otra al volver. El adaptador de WIT elimina el análisis y la serialización de esos dos objetos. El código generado para la entrada ejecuta un `TextDecoder.decode` por URL, método y actor, dos por cabecera y uno por operación. Incluso con una sola cabecera y sin operaciones ejecuta cinco llamadas frente a una. También lee punteros y longitudes de la memoria Wasm para reconstruir las listas. En la salida reserva espacio para los pares y codifica el nombre y valor por separado. El ensayo mide el conjunto de estos cambios. Haría falta instrumentar cada llamada para atribuir el coste a una en concreto.

En la [prueba del worker](worker.tsv) una acción simulada devolvió siempre las mismas veinte filas. Cada proceso conservó su PID y creó un `Store` y una instancia nuevos por petición. Tras dos rondas de calentamiento alternamos 60 bloques de 151 invocaciones por variante. La tabla usa la serie `fixedworker`. El cambio es la mediana de las diferencias porcentuales de cada ronda frente al control de esa ronda.

| Metadatos tipados | CPU del worker en µs por lectura | Cambio | Rondas con menos CPU que JSON |
| --- | ---: | ---: | ---: |
| Ninguno | 250,38 | Referencia | |
| Entrada | 273,10 | +8,93 % | 3 de 60 |
| Salida | 255,18 | +2,96 % | 20 de 60 |
| Ambos | 273,53 | +7,63 % | 2 de 60 |

## Aislamiento y límites

En el primer intento, el decodificador retiró el carácter U+FEFF al principio del actor y de una cabecera. La cadena JSON original empezaba por una llave, así que los caracteres de cada valor quedaban intactos. Descartamos las entradas tipadas de esa serie, marcada como `worker`. En el adaptador corregido, `ignoreBOM: true` conserva el carácter como parte de cada cadena.

La [prueba de regresión](../../../../../kernel-rs/functions-runner-wasm/tests/worker_isolation.rs) alterna una cuenta con una petición anónima en el mismo proceso, comprueba el orden de dos cookies y rechaza el estado HTTP 65.736 antes de que su conversión a `u16` pueda producir 200. La variante con ambos registros pasó 13 pruebas seleccionadas, entre ellas restauración después de un error, cancelación, límites de respuesta, permisos por actor y crecimiento de memoria.

El Kernel original rechazó los tipos importados antes de iniciar la carga de k6. El validador del experimento rechazó también los componentes de prueba con un campo de actor cambiado o una interfaz de host desconocida. Los parches no resuelven la negociación de versión entre preparadores y runners de distintas generaciones. La comprobación de cabeceras en Rust ocurre después de que Wasmtime construya la lista. Para adoptar esta firma habría que acotar también ese paso y cubrir la transición de componentes ya preparados.

## Parches del experimento

Este experimento cambia la firma de `handle` entre el componente y el runner de StarlingMonkey. El preparador y el runner deben compilarse juntos. La versión publicada del contrato y el formato de la caché siguen intactos. Usa un directorio de datos nuevo para cada variante y descarta los componentes después de medir.

[El adaptador](typed.patch) pasa URL, método, pares de cabeceras, actor y operaciones en un registro. Otro registro devuelve el estado HTTP y los pares de cabeceras en orden. Los cuerpos cruzan por los canales de bytes habituales. Los argumentos de las acciones y sus resultados siguen en JSON porque su forma depende de la app.

[El validador para el banco](validator.patch) admite los tipos `request-meta` y `response-meta` solo si coinciden los nombres, el orden y los tipos de todos sus campos. Comprueba la firma de `handle` según los registros presentes. Mantiene la lista de interfaces de host permitidas. Las cuatro variantes usan el mismo Kernel experimental.

## Repetir la prueba

En una copia limpia de la rama, aplica el validador para medir la referencia JSON. Aplica también el adaptador para medir ambos registros. Ejecuta cada prueba en una salida vacía desde la raíz del repositorio. El banco necesita nueve CPU de Linux. Para usar mimalloc en el Kernel, sigue los [pasos de preparación](../README.md) y exporta `BENCH_MIMALLOC` con la ruta absoluta de la biblioteca.

```sh
k6=spikes/functions-performance/concurrency/k6
git apply "$k6/wit/validator.patch"
bash "$k6/docker.sh" /tmp/json-reads --worker-counts
bash "$k6/docker.sh" /tmp/json-rate --target-rps 12000 --target-slots 2
git apply "$k6/wit/typed.patch"
bash "$k6/docker.sh" /tmp/wit-reads --worker-counts
bash "$k6/docker.sh" /tmp/wit-rate --target-rps 12000 --target-slots 2
```

El banco estándar ejecuta las lecturas con varias configuraciones de workers durante 180 segundos cada una. Compara la fila de doce workers con mimalloc. La prueba a tasa fija dura 30 segundos y devuelve un código de error si hay rechazos, datos incorrectos o iteraciones sin iniciar.
