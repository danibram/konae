# Cuánta CPU consume el worker en cada lectura

Konae atendió 6811 lecturas/s durante tres minutos, el 42,2 % del caudal de Next.js. Para atender 10.000 con las mismas seis CPU, el coste conjunto del Kernel y sus workers tendría que bajar de 756 a 600 µs de CPU por lectura. Eso supone un ahorro del 20,6 % si el servidor ocupa las seis CPU. Con la ocupación observada de 5,14 CPU, el presupuesto baja a 514 µs.

## Tres minutos con seis apps

| Servidor | Lecturas correctas | Lecturas/s | p50 ms | p95 ms | p99 ms | CPU del servidor | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 2.905.921 | 16.144 | 0,83 | 4,42 | 7,74 | 5,62 | 1939,5 |
| Konae | 1.226.069 | 6811 | 3,07 | 6,38 | 9,22 | 5,14 | 176,8 |

Ejecutamos primero Next.js 16.4.6 y luego Konae con el código de `fd2249b2`, sin sondas. Usamos k6 2.4.0 en Docker Linux arm64, sin red externa, con cinco segundos de calentamiento por servidor. Next.js ejecutó un proceso por app. Konae usó un Kernel con un worker por app. Ninguna de las dos tandas tuvo errores HTTP, respuestas incorrectas ni iteraciones omitidas. El RSS agregado puede contar páginas compartidas varias veces.

En los seis intervalos de 30 segundos, Konae sirvió entre 6692 y 6958 lecturas/s. El p95 fue de 6,33 ms en la ruta pública y 6,54 ms en la privada. Cada app atendió entre 1065 y 1162 lecturas/s.

Los contadores de Linux dieron 300 µs de CPU del Kernel y 456 µs de los workers por lectura. En la [sesión anterior](../declarations/README.md) dieron 280 y 421 µs respectivamente. En esta sesión bajó también el caudal de Next.js, de 18.216 a 16.144 lecturas/s. Una tanda por servidor en sesiones distintas no permite atribuir el cambio al código.

## Dónde se va la CPU del worker

En una tanda aparte de 30 segundos, k6 recogió un perfil completo de cada una de las 192.556 lecturas. El hilo de ejecución consumió 471,6 µs de media entre el inicio de la lectura del comando y el final de la limpieza. Los contadores del proceso dieron 477,4 µs por lectura en esa misma tanda.

| Tramo | CPU media en µs |
| --- | ---: |
| Leer el comando | 12,3 |
| Preparar el puente y buscar el componente | 1,2 |
| Crear el Store | 1,9 |
| Instanciar el componente | 15,1 |
| Serializar la entrada y buscar el export | 1,9 |
| Entrar en `handle` y llegar a la acción | 200,2 |
| Procesar los argumentos e intercambiar mensajes con el Kernel | 16,0 |
| Volver de la acción y llegar al bloque de respuesta | 138,6 |
| Recibir el bloque y terminar `handle` | 27,5 |
| Validar la salida y preparar el mensaje | 1,8 |
| Destruir la instancia y el Store | 55,2 |

Los tres tramos dentro de `handle` que rodean el intercambio con el Kernel suman 366,2 µs, el 77,7 % del tiempo medido. Incluyen los adaptadores del componente, StarlingMonkey, Hono, el código de la app y el paso de datos entre Rust y Wasm. La sonda no distingue cuánto consume cada uno. Tampoco mide el coste de SQLite en el Kernel.

Crear el Store, instanciar el componente y destruir ambos suma 72,3 µs. Incluso eliminar todo ese trabajo ahorraría menos de la mitad de los 156 µs que faltan para alcanzar el objetivo con seis CPU ocupadas. El siguiente experimento útil es separar los 200 µs anteriores a la acción entre la entrada al componente, la construcción de Request y el enrutamiento de Hono.

## Qué sucede si separamos las CPU

Probamos cuatro repartos sin variar el límite de seis CPU del servidor. Después del calentamiento, fijamos la afinidad de los hilos del Kernel y de los seis workers. En la variante con solapamiento, ambos grupos podían usar la CPU 2. Comprobamos la afinidad de los hilos al terminar. k6 mantuvo sus tres CPU en todas las tandas.

Cada tanda duró 15 segundos. Probamos los repartos en el orden de la tabla y repetimos en sentido inverso. En cada pareja aparecen primero los resultados de la ida.

| CPU del Kernel | CPU de los workers | Lecturas/s | p95 ms | CPU por lectura en µs, workers | Espera de CPU en µs, workers |
| --- | --- | ---: | ---: | ---: | ---: |
| 0 a 5 | 0 a 5 | 6713 y 6425 | 6,65 y 7,39 | 468 y 483 | 161 y 170 |
| 0 y 1 | 2 a 5 | 5952 y 5810 | 8,56 y 8,62 | 476 y 484 | 131 y 133 |
| 0 a 2 | 3 a 5 | 6260 y 6136 | 7,00 y 7,35 | 420 y 429 | 281 y 287 |
| 0 a 2 | 2 a 5 | 5641 y 6032 | 8,62 y 8,26 | 508 y 474 | 178 y 165 |

La división a partes iguales ahorró unos 51 µs de CPU por lectura en los workers frente al reparto libre, pero la espera para volver a ejecutar aumentó unos 119 µs. El caudal medio bajó de 6569 a 6198 lecturas/s. Ninguno de los tres repartos restringidos superó al libre en ninguna de las dos pasadas.

La espera de CPU suma el segundo contador de `/proc/<pid>/task/<tid>/schedstat` de los hilos de los seis workers al final de cada tanda, resta el valor de partida y divide por las lecturas correctas. Cuenta el tiempo durante el que los hilos podían ejecutar pero Linux no les asignó una CPU. No mide la cola de admisión de la app ni la espera bloqueante por la acción. En la tanda larga de Konae dio 160 µs por lectura.

## Dos opciones de compilación

Compilamos dos veces el mismo componente portátil de Hono con cada nivel de optimización de Cranelift. `Speed` y `SpeedAndSize` produjeron archivos de 29.418.264 bytes con huellas de destino distintas. Al extraer la sección `.text` con `objcopy`, el SHA-256 coincidió en ambas versiones.

```text
b663416f016d26188628e1521ad8a9f450d2366c92b1c07a9ee796c40a6876f8
```

En cuatro tandas de 16 segundos, la referencia sirvió 6724 y 6053 lecturas/s y la alternativa 6975 y 6917. La variación de la propia referencia y la igualdad de las instrucciones impiden concluir que cambiar el nivel de optimización acelerase la ejecución.

Interrumpimos la compilación con `Inlining::Yes` al observar 6,39 GiB de RSS en el compilador y casi todo el espacio de intercambio ocupado. No medimos el caudal de esa variante. El runner conserva su configuración de compilación y crea un Store y una instancia nuevos en cada petición.

## Cómo medir el worker

Desde la raíz del repositorio, con nueve CPU disponibles en Docker, ejecuta las dos pruebas por separado.

```sh
out=$(mktemp -d)
driver=spikes/functions-performance/concurrency/k6/docker.sh
bash "$driver" "$out/reads" --reads
bash "$driver" "$out/trace" --worker-phases
```

El primer comando mide el servidor sin instrumentación. El segundo construye una imagen de diagnóstico que aplica [un parche](trace.patch) al runner y añade [un reloj de CPU](trace.rs). Si defines `BENCH_BINARIES`, tendrás que proporcionar el runner instrumentado para el segundo comando. El resumen rechaza una tanda si falta una muestra.

Cada petición del ensayo ejecuta una acción y devuelve un solo bloque. El runner toma 13 marcas con `CLOCK_THREAD_CPUTIME_ID`. Descarta la muestra si falta una etapa o si se repite. k6 recibe los 12 intervalos en nanosegundos en una cabecera y los convierte en microsegundos. Comprueba también el contenido de cada respuesta. El reloj excluye el tiempo durante el que Linux suspende el hilo, incluida la espera por SQLite.

El runner de diagnóstico destruye la instancia antes de enviar la respuesta para que cada muestra incluya su propia limpieza. El de producción envía la respuesta primero. Por eso usamos la sonda para repartir el coste y el binario de producción para medir caudal y latencia. El envío del mensaje al Kernel y la CPU de otros hilos quedan fuera de las 12 etapas. La CPU del proceso incluye ambos costes.

Las dos pruebas usan [la carga de seis apps](../README.md). Cada servidor dispone de las CPU 0 a 5 y k6 usa las CPU 6 a 8. Para cada app hay cuatro clientes, 48 cuentas y una base SQLite. Cuatro de cada cinco lecturas son públicas. La quinta usa una sesión que cambia en cada vuelta. Antes del calentamiento comprobamos que la ruta privada devuelve 401 sin sesión. Durante la prueba k6 compara los 20 identificadores y valores de cada lectura con los de su app y cuenta.

Los resultados incluyen [caudal y latencias HTTP](results.tsv), [CPU del Kernel y los workers](cpu.tsv), [desglose por app, acceso e intervalo](details.tsv), [muestras de Usage](usage.tsv) y [CPU por etapa](phases.tsv). Las tandas de afinidad y compilación usaron scripts experimentales con las mismas seis apps ya preparadas. El modo `--worker-phases` reproduce la medición por etapas.
