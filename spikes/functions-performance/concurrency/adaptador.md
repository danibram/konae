# Lecturas de 20 filas en StarlingMonkey

Con dos workers y ocho clientes, el cambio de cabeceras subió el caudal de 1.690 a 1.732 lecturas públicas por segundo y de 1.666 a 1.752 con sesión en la segunda serie. El p95 público empeoró 0,31 ms. En la primera serie mejoró 0,86 ms. No hay una mejora estable del p95 público.

Conservé solo la comprobación de los dos nombres completos. La versión combinada ganó algo más en la prueba aislada, pero en la segunda serie HTTP quedó por detrás de la variante sencilla en ambos tipos de lectura. El cambio está en el adaptador de StarlingMonkey que se incorpora al preparar el componente. Las apps conservan el mismo contrato, los mismos permisos y los mismos límites.

## Qué probé

Tomé como referencia el Kernel con la [optimización de serialización](lecturas.md). En cada tanda ejecuté una sola app, con dos workers por app, ocho admisiones y ocho clientes concurrentes. El cliente alternó 48 cuentas sintéticas, comprobó el rechazo sin sesión y verificó las 20 filas de cada respuesta. Usé la misma app Hono y las mismas bases SQLite en WAL que en el estudio de lecturas.

El [Kernel](../../../kernel-rs/kernel/src/functions/http.rs) pasa `Accept` y `Content-Type` a la Function. El [adaptador](../../../kernel-rs/functions-runner-wasm/guest/web.js) normaliza el nombre de cada cabecera y comprueba carácter a carácter que sea válido. Hono vuelve a usar `Content-Type` al construir una respuesta JSON.

- `base` usa el adaptador de partida.
- `names` reconoce los dos nombres después de pasarlos a minúsculas. Solo omite el recorrido si coincide el nombre completo. Los valores conservan sus comprobaciones.
- `bytes` evita copiar el resultado del codificador de texto nativo y crear una vista adicional de los cuerpos que caben en un bloque. También omite la preparación de clientes de módulos cuando la Function no pide operaciones.
- `direct` combina ambos cambios.

## Cómo comparar las cifras

Docker sobre Linux arm64, Rust en release y el mismo binario del Kernel y del runner en todas las variantes. Cambió la huella del preparador. El proceso de cada servidor arrancó por separado y los workers usaron UID 10002. Descarté 48 lecturas de calentamiento por caso y alterné el orden de los servidores y los accesos. La velocidad de la referencia cambió entre series. Las comparaciones se hacen dentro de cada serie.

La primera serie usó cuatro tandas de 1.900 lecturas por variante y tipo de acceso. La segunda usó seis de 3.200 y recogió los tiempos de CPU del Kernel y sus procesos hijos en Linux. El [TSV](adaptador.tsv) recoge las dos series. La tabla muestra la segunda. El caudal y el tiempo de CPU son medianas de las tandas. El p95 agrupa las peticiones de cada caso.

| Versión | Públicas/s | p95 público | CPU workers por lectura pública | Con sesión/s | p95 sesión | CPU workers por lectura con sesión |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| base | 1.690 | 6,97 ms | 891 µs | 1.666 | 7,35 ms | 909 µs |
| names | 1.732 | 7,28 ms | 853 µs | 1.752 | 6,82 ms | 858 µs |
| direct | 1.713 | 6,99 ms | 855 µs | 1.736 | 6,71 ms | 847 µs |

## Cuánto gana el worker

En las 176.000 lecturas HTTP de las dos series, el cliente comprobó todas las respuestas. Para separar el trabajo del adaptador de la variación entre procesos, cargué los tres componentes de la segunda serie en un único worker. Cada invocación usó un estado JavaScript nuevo. El supervisor de prueba entregó las mismas 20 filas a la acción sin ejecutar SQLite. Medí el tiempo desde la invocación hasta comprobar la respuesta, incluido el intercambio entre procesos.

Primero alterné bloques de 180 peticiones. La variante de cabeceras ganó 16 de 30 rondas. Después alterné el componente en cada petición y roté los seis órdenes posibles. En cada una de las 36 rondas medí 180 lecturas por versión. Son 19.440 lecturas tras el calentamiento.

| Variante | Mediana de las 6.480 lecturas | p95 | Cambio mediano por ronda | Rondas con menor mediana que la referencia |
| --- | ---: | ---: | ---: | ---: |
| base | 981 µs | 1.756 µs | | |
| names | 957 µs | 1.745 µs | −2,88 % | 34 de 36 |
| direct | 947 µs | 1.717 µs | −3,24 % | 36 de 36 |

El cambio por ronda compara la mediana de cada variante con la de la referencia en esa misma ronda. La mediana del tiempo de CPU del hilo principal bajó un 0,61 % por ronda con el cambio de cabeceras. Los contadores HTTP de la tabla anterior suman todos los hilos de los dos workers.

La prueba de regresión cubre nombres en mayúsculas, repetidos, con espacios finales, con dos puntos, con saltos de línea y con caracteres no ASCII. También comprueba que la respuesta conserva el tipo de contenido indicado por la app.
