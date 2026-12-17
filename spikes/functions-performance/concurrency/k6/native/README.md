# Conversiones UTF-8 en C++ dentro de StarlingMonkey

Con seis apps y 24 clientes, la PR sirvió 6.122 lecturas/s, la variante C++ 5.633 y Next.js 12.529. El prototipo no alcanzó las 12.000 lecturas/s. Los resultados sin HTTP ni SQLite tampoco muestran un ahorro estable. La diferencia mediana frente al worker de la PR fue de +0,04 µs por lectura en las 60 rondas de la prueba con una acción simulada.

## Seis apps contra Next.js

Docker Linux arm64 asignó las CPU 0 a 5 al servidor y las CPU 6 a 8 a k6 2.4.0. Konae usó dos workers por app, Wasmtime 48.0.11, Hono 4.13.19 y mimalloc en el Kernel. Next.js 16.4.6 usó seis procesos. Cada app tenía su propia base SQLite. Antes de medir, el banco comprobó la respuesta 401 sin sesión en la consulta privada y las filas de las consultas pública y autenticada.

Una de cada cinco peticiones usó una sesión de las 48 cuentas de la app. k6 comparó cada respuesta HTTP 200 con las veinte filas exactas de esa app y esa cuenta. Cada servidor recibió cinco segundos de calentamiento. Las columnas de CPU suman tiempo de usuario y de sistema por lectura correcta. Los percentiles solo incluyen peticiones correctas.

### Cuatro clientes por app

Cada cliente esperó la respuesta antes de pedir la siguiente lectura. Las tandas duraron 90 segundos y se ejecutaron en el orden de la tabla.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Konae PR](sustained/results.tsv) | 6.121,7 | 550.989 | 0 | 0 | 7,78 | 11,84 | 264,4 | 612,3 |
| [Konae C++](sustained/results.tsv) | 5.633,1 | 506.996 | 0 | 0 | 8,10 | 12,14 | 295,9 | 660,8 |
| [Next.js](sustained/results.tsv) | 12.528,7 | 1.127.623 | 0 | 0 | 5,64 | 10,49 | N/A | N/A |

Según [los contadores de proceso](sustained/cpu.tsv), la referencia consumió 876,69 µs de CPU y la variante C++ 956,73 µs por lectura entre Kernel y workers. Seis CPU permiten gastar como máximo 500 µs por lectura para servir 12.000/s. El coste del propio Kernel aumentó 31,49 µs sin cambiar de binario. Las tandas secuenciales muestran el rendimiento observado, pero no permiten atribuir toda la diferencia a las conversiones.

Los [tramos de 30 segundos](sustained/details.tsv) muestran la variación dentro de cada tanda. La PR pasó de 6.686 a 5.091 y después a 6.589 lecturas/s. La variante C++ pasó de 5.119 a 5.575 y después a 6.206. Next.js pasó de 8.387 a 14.724 y después a 14.476.

### Objetivo de 12.000 lecturas/s

Durante 30 segundos, k6 programó 2.000 llegadas/s por app con 96 clientes reservados por app. Las iteraciones sin iniciar nunca llegaron al servidor. Los rechazos HTTP 503 sí consumieron CPU y su coste se incluye en las columnas de Konae.

| Servidor | Correctas/s | Correctas | HTTP 503 | Sin iniciar | p95 en ms | p99 en ms | Kernel en µs | Worker en µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Next.js](fixed/results.tsv) | 10.204,2 | 306.246 | 0 | 53.753 | 93,04 | 165,55 | N/A | N/A |
| [Konae C++](fixed/results.tsv) | 6.310,7 | 189.681 | 157.882 | 12.429 | 37,18 | 65,05 | 313,4 | 556,2 |
| [Konae PR](fixed/results.tsv) | 6.712,9 | 201.450 | 152.341 | 6.213 | 33,74 | 52,56 | 289,6 | 539,4 |

La referencia completó 6.713 lecturas/s y el prototipo 6.311. Los registros de k6 muestran rechazos `queue_full` en Konae. Next.js completó 10.204 lecturas/s sin errores HTTP. El generador agotó los clientes disponibles y dejó solicitudes sin iniciar en los tres casos. Ninguna configuración sostuvo el objetivo. Los percentiles de las peticiones aceptadas por Konae excluyen más de 150.000 rechazos por tanda.

## Comparación por rondas

Los cuatro servidores permanecieron activos. Cada variante tuvo su propio Kernel, directorio de datos, caché y UID de workers. Tras cinco segundos de calentamiento por variante, k6 dirigió los 24 clientes a una sola variante durante cuatro segundos. Alternamos el orden en ocho rondas. El banco verificó los doce procesos, su ejecutable y los límites de cero bytes escritos en archivos y 64 tareas por usuario.

La tabla muestra medianas de los [ocho bloques por versión](paired.tsv). El cambio de caudal compara cada bloque con el de la PR en la misma ronda.

| Variante | Correctas/s | Cambio | Rondas con más lecturas/s que la PR | CPU del worker en µs |
| --- | ---: | ---: | ---: | ---: |
| PR | 7.904,7 | Referencia |  | 495,8 |
| Recompilado | 7.868,9 | 0,38 % | 5 de 8 | 495,7 |
| Funciones instaladas | 7.673,6 | -0,73 % | 4 de 8 | 514,3 |
| Conversión en C++ | 8.122,1 | 0,57 % | 4 de 8 | 482,6 |

Frente a la PR, C++ ganó cuatro rondas y perdió cuatro. El cambio mediano fue de +0,57 %. Frente al mismo motor con las funciones instaladas sin usar, C++ ganó cinco rondas de ocho, con un cambio mediano de +3,59 %. La referencia varió entre 6.886 y 8.726 lecturas/s. Los resultados no muestran una mejora repetible frente al runtime actual. Mantuvimos el binario publicado y su comprobación de integridad.

## Coste de las conversiones sin HTTP ni SQLite

El worker ejecutó el mismo handler de Hono y una acción simulada devolvió siempre las mismas veinte filas. Comparamos el cuerpo completo en cada invocación. Tras dos rondas de calentamiento alternamos 60 rondas de 151 invocaciones por variante. Cada proceso conservó el PID y creó un `Store` y una instancia de Wasmtime por petición.

[Los tiempos de CPU](cost.tsv) se comparan por ronda. Las tres últimas filas usan el mismo motor que la tercera. Solo cambia qué funciones invoca el enlace generado. El cambio frente a ese control permite separar la conversión del efecto de recompilar el motor y cambiar su distribución en memoria.

| Variante | CPU mediana por lectura en µs | Diferencia frente al motor con ambas funciones sin usar en µs | Rondas con menos CPU |
| --- | ---: | ---: | ---: |
| PR original | 273,75 | -2,14 | 33 de 60 |
| Motor recompilado | 268,28 | -6,45 | 36 de 60 |
| Funciones instaladas sin usar | 267,21 | Referencia | |
| Solo bytes a cadena | 266,37 | +1,43 | 28 de 60 |
| Solo cadena a bytes | 266,19 | -2,56 | 32 de 60 |
| Ambos sentidos | 265,43 | -2,00 | 31 de 60 |

La diferencia de las medianas por separado puede dar una impresión equivocada. Frente a la PR original, la mediana de las diferencias entre bloques de la misma ronda fue de +0,04 µs. C++ gastó menos CPU en 30 rondas y más en las otras 30.

## Las mismas conversiones con registros WIT

En esta serie usamos el [validador experimental](../wit/validator.patch) para las cuatro variantes. Todas usan el mismo motor con las dos funciones instaladas. Probamos la entrada y salida JSON y los [registros WIT](../wit/typed.patch), cada formato con las conversiones de JavaScript y las de C++. Las acciones conservan su carga dinámica en JSON.

El [desglose por variante](wit-contrast.tsv) compara el coste de CPU en 60 rondas con una acción simulada y el caudal en [ocho rondas de k6](wit-paired.tsv). En esta segunda serie se compara cada formato con el mismo formato usando el otro adaptador.

Sin SQL, pasar los registros WIT a través de C++ redujo la CPU del worker en 50 de 60 rondas. La mediana del ahorro por ronda fue del 3,58 %. El worker consumió 263,53 µs con C++ y 273,12 µs con los enlaces JavaScript. Frente a JSON con C++ en la misma serie, los registros todavía costaron un 10,06 % más de CPU por ronda.

La variante de registros con C++ pasó nueve pruebas de aislamiento, incluido el caso de U+FEFF al principio del identificador del usuario. Para reconstruirla, aplica el validador WIT y los cambios de `starling.wit`, `dispatch.js` y `starling.rs` del parche de registros. Conserva el `bindgen.rs` de la variante C++. El control de registros con JavaScript usa el parche WIT completo y el mismo motor con las funciones C++ sin invocar.

| Formato de metadatos | Conversión UTF-8 | Mediana de lecturas/s | CPU mediana del worker en µs | Cambio de caudal frente a JavaScript con el mismo formato |
| --- | --- | ---: | ---: | ---: |
| JSON | JavaScript | 7.399 | 519,0 | Referencia |
| JSON | C++ | 7.712 | 502,9 | +2,23 % |
| Registros WIT | JavaScript | 6.673 | 588,6 | Referencia |
| Registros WIT | C++ | 6.904 | 556,9 | +10,67 % |

En HTTP, C++ mejoró el caudal de los registros WIT en seis rondas de ocho. Los registros con C++ quedaron un 7,33 % por debajo de JSON con C++ en la mediana de las comparaciones por ronda. El mayor ahorro se dio en el formato que realiza una conversión por cada cadena. La mejora no bastó para compensar el coste de reconstruir los registros y las listas.

En las tablas de datos, `cmpBase` identifica la PR y `cmpStock` el control recompilado. `cmpHook` y `cmpBoth` usan JSON con los enlaces JavaScript y C++ respectivamente. `cmpWitJs` y `cmpWitCpp` corresponden a los registros. La serie `worker` de [tiempos](worker.tsv) corresponde al primer experimento y `wit` al segundo.

## Aislamiento

La [prueba del runner](../../../../../kernel-rs/functions-runner-wasm/tests/worker_isolation.rs) envía y recibe más de 64 KiB de texto con un carácter nulo, caracteres de distintos alfabetos y un emoji. Repite la operación con distintos usuarios en un mismo proceso después de reservar 8 MiB en el componente. Comprobamos también que la app no ve las funciones privadas en el objeto global.

Los dos casos modificados pasaron con el motor de la PR. Con las conversiones C++ en ambos sentidos pasaron 17 casos, incluidos el aislamiento de permisos y estado global, la restauración tras un error, los límites de respuesta, la cancelación, el reloj y la entropía. El experimento conserva un Store y una instancia nuevos por petición.

## Parches del experimento

El [parche de ComponentizeJS](codec.patch) añade dos funciones privadas al objeto de memoria del adaptador. `decodeUtf8` valida el intervalo y crea una cadena de SpiderMonkey a partir de los bytes de la instancia. `encodeUtf8` calcula la longitud en bytes, reserva el destino con `cabi_realloc` y escribe allí. Vuelve a obtener la cadena lineal después de reservar por si el recolector la ha movido. Una cadena vacía conserva el par de puntero 1 y longitud 0.

El [parche del generador de enlaces](bindings.patch) usa esas funciones para las cadenas de las llamadas síncronas del worker. Así se evita construir una vista de memoria en JavaScript al entrar y copiar desde un `Uint8Array` temporal al salir. Los metadatos de la petición, las acciones y la respuesta siguen en JSON. La firma de `handle`, la lista de importaciones y el canal de bytes de los cuerpos no cambian.

## Cómo reconstruir el prototipo

Usa copias desechables de los fuentes en Linux. El preparador normal exige el hash del motor publicado. Los parches solo se aplican al banco de pruebas.

1. Sigue las [instrucciones del experimento de heap](../../engine/README.md) para obtener ComponentizeJS 0.21.0 con el submódulo StarlingMonkey 0.3.0. Aplica solo `checkpoint.patch` y `streaming.patch`. El motor recompilado cambia la ubicación de las instrucciones del recolector. Los controles recompilados y los candidatos usan el mismo punto de recolección cada 32 operaciones.
2. En la raíz de ComponentizeJS aplica `git apply /ruta/a/native/codec.patch`. Para medir el control recompilado omite este paso y el parche del generador.
3. En la raíz de Konae aplica `git apply spikes/functions-performance/concurrency/k6/native/bindings.patch`. Para medir las funciones instaladas sin invocarlas, omite solo este paso.
4. Construye el motor en la raíz de ComponentizeJS con CMake 3.31.6. Reserva directorios de salida separados por variante.

```sh
mkdir -p lib
cmake -B build -DCMAKE_BUILD_TYPE=Release
cmake --build build --parallel 6 --target starlingmonkey_embedding
sha256sum lib/starlingmonkey_embedding.wasm
```

5. En la copia temporal de `kernel-rs/functions-prepare/build.rs` apunta `engine` al archivo generado y fija su SHA-256 en la comprobación correspondiente. Conserva el resto de comprobaciones. Compila el preparador con `cargo build --release --locked` en su directorio, con las dependencias de `KONAE_STARLING_TOOLS` del [Dockerfile](../../Dockerfile).
6. Coloca el preparador en un directorio con los mismos binarios Linux de `kernel` y `konae-functions-runner-wasm` para cada variante. Exporta la ruta como `BENCH_BINARIES`. Usa los [comandos de k6 con mimalloc](../README.md) para `--worker-counts` y `--target-rps 12000 --target-slots 2`. El banco estándar mide 180 segundos por configuración de workers y 30 segundos a tasa fija.

El prototipo pasa punteros de la memoria lineal solo entre funciones internas. El límite superior de la memoria no acredita por sí solo la procedencia de un puntero. Antes de distribuir el motor habría que revisar que la app nunca pueda invocar esas funciones con direcciones elegidas por ella, y fijar y verificar los binarios para cada plataforma.
