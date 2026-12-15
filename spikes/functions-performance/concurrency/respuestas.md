# Cuánto ahorra enviar el cuerpo de la respuesta en binario

Con 1.000 filas cortas, convertir la respuesta en Rust pasó de 125 a 7 µs. El caudal HTTP de Konae subió un 7,0 % en lecturas públicas y un 0,25 % con sesión. En las rondas emparejadas, Konae alcanzó el 122 % del caudal de Next.js con ese tamaño. La versión anterior con JSON ya superaba a Next.js en la mediana de estos pares.

La ventaja cambia con la consulta. Con 20 filas, Konae alcanzó el 54 % del caudal de Next.js. Con 200 filas largas llegó al 94 % en públicas y al 75 % con sesión. El p95 con sesión empeoró frente al formato JSON en los tres tamaños.

## Qué cambia en el protocolo

La Function sigue produciendo un cuerpo de texto. Antes el worker convertía ese texto en un campo de otro JSON. Escapaba comillas, barras inversas y caracteres de control. El supervisor deshacía el trabajo al leer el mensaje. La versión nueva envía el cuerpo como bytes UTF-8. El cliente HTTP recibe la misma respuesta.

El [protocolo privado](../../../kernel-rs/functions-executor/src/protocol.rs) usa el marcador `0xfe` para estas respuestas y conserva `0xff` para los fragmentos de archivos y de peticiones. El mensaje lleva un bloque JSON con la identidad de la petición, el estado, las cabeceras y la longitud del cuerpo. Si ese bloque ocupa más de 16 KiB, el worker conserva el formato JSON anterior. Así, una cabecera que supera el límite solo al escapar su valor conserva el comportamiento anterior.

El supervisor verifica las longitudes y el UTF-8, desplaza el cuerpo al principio del búfer y convierte ese mismo búfer en un `String`. Sigue habiendo copias al construir la trama, pasarla por la tubería y desplazar el cuerpo. El cambio evita convertir cada byte del cuerpo a una cadena JSON y volver a interpretarla.

La instalación debe actualizar el Kernel, el runner y el preparador juntos a `konae-functions-ipc/8`. Las apps mantienen `konae-functions/1` y el preparador mantiene `konae-functions-wasm/1`. Cada petición sigue recibiendo un Store y una instancia de Wasmtime nuevos.

## Conversión en memoria

Medí por separado la escritura y la lectura de la misma respuesta en un búfer de Rust. Cada bloque suma los dos tiempos medios. El [desglose](respuestas-formato.tsv) incluye el tamaño de la trama completa y los tiempos de cada dirección. Las cifras de las columnas de tiempo son medianas de 24 bloques. El cambio compara los tiempos totales dentro de cada par.

| Contenido | Cuerpo, B | Trama JSON, B | Trama binaria, B | JSON, µs | Binaria, µs | Cambio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Vacío | 0 | 286 | 268 | 0,98 | 0,52 | −47,55 % |
| Estado | 11 | 299 | 280 | 1,07 | 0,49 | −53,80 % |
| 20 filas | 2.841 | 3.287 | 3.112 | 4,52 | 0,83 | −81,81 % |
| 1.000 filas cortas | 62.001 | 70.287 | 62.273 | 124,85 | 7,12 | −94,31 % |
| 200 filas largas | 214.001 | 215.887 | 214.274 | 139,40 | 29,36 | −78,91 % |
| Texto sin escapes | 214.001 | 214.287 | 214.274 | 113,04 | 29,85 | −73,58 % |
| Texto con escapes | 198.000 | 374.286 | 198.273 | 941,48 | 138,03 | −85,09 % |

## Invocaciones con una acción

El [proceso de eco](respuestas-eco.tsv) pide las filas al supervisor y devuelve el resultado en Rust. Incluye tuberías, cambios de contexto, conversión y validación. El [worker de StarlingMonkey](respuestas-worker.tsv) ejecuta la Function con Hono en una instancia nueva. Los dos reciben filas fijas y comprueban todos los bytes de la respuesta. Ninguna de estas dos series incluye HTTP, SQLite ni autenticación.

| Proceso | Filas | JSON, µs | Binaria, µs | Cambio | Rondas más rápidas |
| --- | ---: | ---: | ---: | ---: | ---: |
| Eco | 20 | 61,6 | 66,8 | −2,56 % | 14/24 |
| Eco | 1.000 | 419,0 | 262,0 | −33,92 % | 21/24 |
| Eco | 200 | 601,0 | 458,2 | −24,16 % | 20/24 |
| StarlingMonkey | 20 | 636,7 | 624,6 | −1,29 % | 14/24 |
| StarlingMonkey | 1.000 | 1.762,9 | 1.777,2 | +2,41 % | 10/24 |
| StarlingMonkey | 200 | 2.174,1 | 2.226,8 | +0,86 % | 9/24 |

Las conversiones en memoria mejoraron en los 24 bloques de cada caso. Con 1.000 filas cortas la trama pasó de 70.287 a 62.273 bytes y cupo en los 65.536 bytes de la tubería. Los cambios de contexto del supervisor con StarlingMonkey bajaron de 2,93 a 2,00 por invocación. Con 200 filas largas el tamaño solo bajó un 0,7 %, aunque la conversión en memoria tardó un 78,9 % menos.

## Dos formatos en un mismo proceso

Los resultados con procesos separados no reprodujeron el ahorro del eco en las respuestas grandes. Para evitar que cada formato coincidiera con procesos y momentos distintos, [alterné las respuestas](respuestas-alternadas.tsv) en un runner experimental. Cada ocho peticiones siguieron el orden JSON, binaria, binaria, JSON, binaria, JSON, JSON, binaria. Esta alternancia solo existe en la sonda.

Usé cuatro procesos sucesivos. Cada uno midió seis bloques por tamaño con el mismo componente de Hono y una instancia nueva por petición. En las 16 peticiones de calentamiento de cada bloque verifiqué los bytes escritos por el proceso para distinguir ambos formatos. Después medí 120 invocaciones por formato y bloque, 17.280 en total.

| Filas | JSON, µs | Binaria, µs | Cambio por bloque | Bloques más rápidos | p95 en µs, JSON → binaria |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 20 | 944,3 | 909,1 | −2,45 % | 19/24 | 2.412,9 → 2.526,5 |
| 1.000 | 2.900,4 | 2.664,4 | −6,94 % | 22/24 | 5.979,1 → 5.473,5 |
| 200 | 3.644,2 | 3.364,1 | −5,59 % | 23/24 | 6.661,5 → 6.432,5 |

## HTTP frente a Next.js

El cliente verificó 183.600 lecturas en [18 rondas por tamaño](respuestas.tsv). Cada ronda incluyó 1.200 lecturas por servidor y acceso con 20 filas, 200 con 1.000 filas y 300 con 200 filas. El cliente alternó entre acceso público y 48 sesiones sintéticas, comprobó el rechazo sin sesión y validó todas las filas. Los calentamientos quedan fuera del recuento.

| Filas | Acceso | JSON/s | Binaria/s | Next.js/s | p95 de Konae en ms, JSON → binaria | Cambio | Fracción de Next.js |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 20 | Público | 1.690 | 1.589 | 3.155 | 8,51 → 8,97 | −0,80 % | 53,5 % |
| 20 | Con sesión | 1.545 | 1.605 | 2.651 | 9,60 → 10,29 | −3,55 % | 54,4 % |
| 1.000 | Público | 783 | 847 | 777 | 15,64 → 14,68 | +7,03 % | 121,6 % |
| 1.000 | Con sesión | 771 | 771 | 629 | 18,66 → 19,74 | +0,25 % | 121,7 % |
| 200 | Público | 456 | 557 | 522 | 39,89 → 38,99 | +8,95 % | 94,4 % |
| 200 | Con sesión | 501 | 484 | 568 | 32,82 → 42,12 | +15,97 % | 75,3 % |

## Cómo interpretar las diferencias

El ensayo que alterna formatos dentro del mismo proceso es el que mejor aísla el cambio en el worker. El formato binario redujo el tiempo central en los cuatro procesos y en los tres tamaños, aunque el p95 de 20 filas subió de 2,41 a 2,53 ms. Por eso mantuve una sola ruta para los cuerpos que caben en la trama binaria. La prueba con arranques separados y la prueba HTTP incluyen más variación. La medición de HTTP es la que describe la espera del cliente.

Con 20 filas, el caudal cayó un 0,8 % en públicas y un 3,6 % con sesión. La versión binaria ganó en 8 de 18 rondas en ambos casos. Al separar las rondas pares de las impares, la mediana del cambio público pasó del −2,6 % al +3,7 % y la de sesión del −4,0 % al +1,7 %. La serie HTTP de respuestas pequeñas no muestra una mejora estable.

Con 200 filas, el formato binario ganó 12 de 18 rondas frente al JSON en cada tipo de acceso. La CPU del Kernel por lectura cayó un 12,9 % en públicas y un 11,7 % con sesión. La máquina varió mucho. Next.js osciló entre 316 y 1.364 lecturas públicas por segundo y Konae con el formato binario entre 160 y 836. Konae superó a Next.js en 9 de 18 rondas públicas y en 5 de 18 con sesión.

El p95 con sesión de 200 filas merece atención. Aunque la mediana del cambio por ronda fue del −16,6 %, el p95 de todas las peticiones juntas subió de 32,82 a 42,12 ms. El peor bloque binario llegó a 107,46 ms. El nuevo formato no garantiza una menor latencia en las peticiones lentas.

Con 1.000 filas, Konae superó el caudal de Next.js en 12 de 18 rondas públicas y en 14 con sesión. Frente al control con JSON, la versión binaria ganó en 13 de 18 rondas públicas y en 10 con sesión. El p95 público bajó de 15,64 a 14,68 ms y el de sesión subió de 18,66 a 19,74 ms. Las filas cortas contienen 16 caracteres de relleno, frente a los 1.024 de la prueba de 200 filas y los 96 de la prueba de 20.

## Condiciones de la prueba

Usé Linux arm64 en Docker, Rust 1.91.1 en release, Wasmtime 38.0.4, Hono 4.13.19 con TrieRouter, Node 26.0.0 y Next.js 16.4.6 con `next start`. El cliente abrió ocho conexiones contra una app. Cada Kernel contó con cuatro workers con UID 10002 y una copia de la base de datos en SQLite WAL. Con 20 y 200 filas por consulta había 12.544 filas en la base. Con 1.000 había 50.176.

El control usa el mismo protocolo privado 8 y el mismo Kernel que el candidato. La única diferencia del runner de control es que envía la respuesta por la ruta JSON de `702b5f13`. Verifiqué la misma huella SHA-256 del preparador y del Kernel en las tres series, y la misma del componente nativo entre los dos runners para cada tamaño.

El orden de los servidores rota y se invierte en rondas alternas. Cada columna de caudal es la mediana de las rondas de un servidor. El cambio y la fracción de Next.js son las medianas de las proporciones calculadas ronda a ronda. Dividir dos medianas independientes puede dar otro resultado. El p95 agrupa las peticiones del mismo tamaño y acceso.

Los bloques del worker descartan doce calentamientos por tamaño. Miden 260, 70 y 65 invocaciones para 20, 1.000 y 200 filas respectivamente. Los del eco miden 900, 130 y 110. Cada bloque toma el tiempo central superior de las invocaciones ordenadas. La tabla resume esos tiempos por su mediana y calcula el cambio por pares.

## Aislamiento y límites

En Docker pasaron 45 pruebas del ejecutor, 20 de deno_core y 16 seleccionadas de StarlingMonkey. Una prueba de deno_core exige delegación de cgroups y quedó sin ejecutar. Verifiqué también que los archivos generados del SDK coincidieran con el contrato.

Las pruebas de protocolo cubren el cuerpo vacío, Unicode, caracteres de control, cabeceras repetidas y el límite interno de 2 MiB. El lector rechaza longitudes incorrectas, cuerpos mayores que ese límite, UTF-8 inválido y metadatos incompletos o con campos adicionales. Cada aplicación sigue sujeta al límite de respuesta efectivo del Kernel.

Una sonda adicional interrumpió la transmisión en doce puntos, incluidos el prefijo, los metadatos y el último byte. En cada caso, el worker terminó la respuesta durante el periodo de gracia y atendió a otro usuario sin mezclar los cuerpos. El supervisor retiró al worker que no terminó de escribir. También rechazó un runner de la versión 7, un identificador de petición alterado, un estado inválido, una cabecera con saltos de línea y una respuesta de 4.097 bytes con un límite de 4.096.
