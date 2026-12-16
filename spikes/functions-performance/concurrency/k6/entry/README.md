# Inicializar la vista de memoria y el decodificador antes de la primera petición

Konae pasó de 6945 a 7427 lecturas/s con seis apps, un 6,9 % más. El coste de los workers bajó de 450,4 a 410,1 µs de CPU por lectura. Las cuatro tandas sumaron 5.283.475 lecturas correctas. k6 no registró errores HTTP, respuestas con datos incorrectos ni iteraciones omitidas.

## Lecturas sostenidas frente a Next.js

| Servidor | Segundos | Correctas | Lecturas/s | p50 ms | p95 ms | p99 ms | CPU del servidor | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 180 | 2.696.193 | 14.978 | 0,88 | 4,74 | 8,07 | 5,57 | 1945,4 |
| Konae antes, primera tanda | 90 | 620.351 | 6892 | 3,02 | 6,37 | 9,15 | 5,14 | 177,0 |
| Konae con preparación | 180 | 1.336.982 | 7427 | 2,83 | 5,43 | 8,69 | 5,17 | 190,1 |
| Konae antes, segunda tanda | 90 | 629.949 | 6999 | 3,00 | 5,99 | 8,99 | 5,15 | 178,1 |

En los seis intervalos de 30 segundos, la versión nueva atendió entre 7328 y 7502 lecturas/s. El p95 fue de 5,39 ms en la ruta pública y 5,57 ms en la privada. Konae alcanzó el 49,6 % del caudal de Next.js con el 9,8 % de su RSS agregado. El RSS puede contar páginas compartidas varias veces.

Las lecturas de la versión nueva consumieron 410,1 µs de CPU en los workers y 286,5 µs en el Kernel. Con seis CPU al 100 %, 10.000 lecturas/s dejan 600 µs de CPU por lectura. Faltan 96,6 µs de ahorro, un 13,9 % del total actual. Si se mantiene la ocupación observada de 5,17 CPU, habría que ahorrar 179,6 µs.

## Cómo comparamos los servidores

Usamos Docker Linux arm64 sin red externa, k6 2.4.0, Hono 4.13.19 y Next.js 16.4.6. Reservamos las CPU 0 a 5 para el servidor y las 6 a 8 para k6. Los datos estaban en un sistema de archivos temporal en memoria. Cada tanda arrancó procesos nuevos y tuvo cinco segundos de calentamiento. Las seis apps usaron un Kernel con un worker por app en Konae y un proceso por app en Next.js.

Cada app tenía cuatro clientes que esperaban la respuesta para enviar otra petición. El 80 % de las lecturas eran públicas. El resto rotaba entre 48 cuentas de cada app. Antes de medir, comprobamos que la ruta privada de cada app devolvía 401 sin sesión. Durante la prueba k6 verificó las 20 filas de cada respuesta, incluidos los valores que identifican la app y la cuenta.

Medimos primero Next.js durante tres minutos. Luego ejecutamos la referencia de Konae durante 90 segundos, la candidata durante 180 y la referencia otros 90. Comparamos el caudal de la candidata con la media de las dos tasas de referencia. Para el coste de CPU usamos el tiempo acumulado de los procesos dividido por las lecturas correctas de cada versión. Los percentiles de cada tanda aparecen por separado.

## Tamaño de la imagen y memoria en uso

En el módulo de Hono, los segmentos activos de la imagen pasaron de 3.977.985 a 3.986.674 bytes. Son 8689 bytes más, un 0,22 %. El [contador de segmentos](../../../../../kernel-rs/functions-prepare/examples/snapshot-size.rs) mide los datos iniciales del Wasm. Esa cifra no equivale a los bytes que Wasmtime copia por petición cuando usa copia en escritura.

El [RSS agregado](memory.tsv) dio 190,1 MiB en la tanda de tres minutos, frente a 177,0 y 178,1 MiB con la referencia. La primera ejecución del nuevo preparador necesitó generar el componente antes de medir. En otra tanda de 25 segundos con ese componente ya compilado, el RSS dio 177,2 MiB y el caudal 7318 lecturas/s. En ambas tandas de la nueva versión los seis workers sumaron 108,6 MiB al terminar. La tanda corta no permite asegurar que el RSS se mantenga en 177,2 MiB durante tres minutos.

## Dónde se gastan los 200 µs antes de la acción

La [medición anterior](../worker/README.md) dio 200,2 µs de CPU desde la llamada a Wasmtime hasta que el worker pidió ejecutar la acción. En otra tanda añadimos marcas de tiempo al código que genera ComponentizeJS, al adaptador y a las clases web. Medimos el hilo de ejecución con `CLOCK_THREAD_CPUTIME_ID`. El reloj excluye las esperas sin CPU. El intervalo termina antes de ejecutar SQL.

| Tramo | Antes, µs de CPU | Con preparación, µs de CPU |
| --- | ---: | ---: |
| Desde la llamada de Rust hasta la primera marca de los bindings | 36,9 | 37,0 |
| Obtener el buffer, crear la vista y decodificar la entrada | 36,3 | 6,0 |
| Entrar en el adaptador | 7,1 | 6,9 |
| Despachar y leer el JSON | 10,7 | 10,9 |
| Iniciar Request y construir Body hasta las cabeceras | 10,2 | 10,7 |
| Construir Headers y terminar Body | 19,1 | 19,7 |
| Crear la URL | 8,7 | 8,9 |
| Terminar Request | 2,9 | 2,9 |
| Crear el contexto | 3,9 | 3,9 |
| Preparar los clientes de módulos | 4,8 | 4,8 |
| Ejecutar el handler de la app hasta llamar a la acción, incluido Hono | 59,6 | 60,3 |
| Serializar la llamada y entrar en el host | 9,1 | 9,1 |

Las marcas tienen coste. En una prueba previa, dos llamadas consecutivas a `Date.now()` distaron 2,2 µs de CPU de media. No restamos esa cifra a los intervalos porque los dos primeros usan directamente el reloj del host. El ensayo solo admite una llamada a una acción y presupone que el handler de la app de prueba no consulta el reloj. El resumen falla si el número de marcas por petición cambia.

La tabla compara las medias de dos tandas de 30 segundos con 197.790 y 205.485 lecturas. Una primera tanda más corta con el cambio dio 7,6 µs de decodificación en 95.182 lecturas. En esa tanda de 18 segundos el resto de etapas se ralentizó y el total subió a 228,2 µs. Las mediciones por pares ayudan a distinguir la mejora de la variación entre tandas.

La mediana de la decodificación bajó de 26,5 a 4,4 µs. La suma de los intervalos bajó de 209,3 a 181,3 µs al comparar las dos tandas de igual duración. El tramo de la app hasta la acción siguió en 60,3 µs y construir Request consumió 42,3 µs. En una comprobación adicional de tres segundos con la [sonda anterior](../worker/README.md), que no añade marcas dentro de JavaScript, el tramo anterior a la acción dio 178,5 µs.

## Qué cambia en el preparador

El código generado por ComponentizeJS accede a la memoria de Wasm y decodifica el JSON antes de entrar en el adaptador de la Function. La primera llamada pagaba el coste de inicializar esa ruta en cada instancia. Ahora Wizer construye una vista de longitud cero y pide al decodificador que lea una sola letra ASCII de un array independiente. Ninguno de los dos pasos necesita datos de una petición.

El [generador](../../../../../kernel-rs/functions-prepare/vendor/spidermonkey-embedding-splicer/src/bindgen.rs) solo añade esas instrucciones cuando genera el decodificador UTF-8. Cada lectura sigue obteniendo el buffer vigente. El código no guarda una vista que pueda quedarse obsoleta al crecer la memoria. El cambio modifica la huella del preparador, así que la instalación volverá a preparar los componentes afectados.

La [prueba de regresión](../../../../../kernel-rs/functions-runner-wasm/tests/worker_isolation.rs) alterna cinco peticiones en el mismo proceso con identificadores de actor de uno a cuatro bytes por carácter. Cada petición reserva 8 MiB en JavaScript y después comprueba la respuesta de una acción con texto no ASCII. El supervisor comprueba que la acción reciba el actor esperado. Cada invocación usa un Store y una instancia nuevos.

## Tiempo del worker sin HTTP

Un cliente Rust envió la misma lectura de Hono a un proceso por variante. El cliente respondió a la acción con 20 filas fijas y comprobó el estado y el cuerpo completo. El tiempo incluye los mensajes entre procesos. Excluye la compilación, HTTP y SQLite. Tras descartar dos rondas, rotamos el orden de los procesos y lo invertimos en cada segunda ronda. Calculamos la mediana de cada bloque y comparamos cada variante con la referencia de la misma ronda.

| Variante | Mediana de los bloques en µs | Cambio mediano por pares | Rondas más rápidas |
| --- | ---: | ---: | ---: |
| Referencia | 293,0 | | |
| Crear la vista de memoria | 282,1 | −3,71 % | 39 de 42 |
| Decodificar una letra | 276,8 | −6,17 % | 42 de 42 |
| Vista y decodificación | 267,5 | −8,72 % | 42 de 42 |
| Añadir el codificador y DataView | 270,0 | −8,12 % | 41 de 42 |
| Preparar las acciones y omitir clientes sin operaciones | 292,3 | −0,88 % | 26 de 42 |
| Combinar el cambio de acciones con la vista y la decodificación | 264,1 | −9,82 % | 42 de 42 |

En la primera serie cada bloque tenía 101 lecturas. El cambio de acciones por separado solo ganó 26 rondas y modifica el contexto que recibe la app. Conservamos la vista y la decodificación. En la segunda serie usamos el binario definitivo y repetimos solo esas dos versiones con 151 lecturas por bloque. La mediana pasó de 295,2 a 277,8 µs. La candidata ganó 61 de 64 rondas y redujo el tiempo un 5,65 % por pares. Ambas series suman 49.022 lecturas medidas.

## Repetir las mediciones

Desde la raíz del repositorio, con nueve CPU disponibles para Docker, ejecuta las tandas por separado.

```sh
out=$(mktemp -d)
driver=spikes/functions-performance/concurrency/k6/docker.sh
bash "$driver" "$out/reads" --reads
bash "$driver" "$out/entry" --entry-phases
```

El primer comando mide Next.js y Konae durante tres minutos cada uno. El segundo construye una imagen de diagnóstico con [marcas en el preparador y el runner](entry.patch) y un [reloj de CPU por hilo](entry.rs). Si usas `BENCH_BINARIES`, prepara ambos binarios instrumentados para la segunda prueba. Para perfilar la referencia, usa el commit `c69df9a0`. La mejora del preparador está en `e12dc363`.

En esta sesión reutilizamos las seis bases ya pobladas y sustituimos solo el preparador entre las tandas de Konae. El Kernel y el runner de producción eran idénticos. Comprobamos los perfiles en una tanda aparte, sin incluir sus peticiones en las mediciones de caudal.

Consulta [las 12 etapas](entry.tsv), [las series por pares](paired.tsv), [los resultados HTTP](results.tsv), [los datos por app, acceso e intervalo](details.tsv), [el coste de CPU](cpu.tsv) y [las muestras de Usage](usage.tsv).
