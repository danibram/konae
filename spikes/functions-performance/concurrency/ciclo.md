# Cuánto cuesta una instancia nueva de Wasmtime

En Docker sobre Linux arm64, Konae pasó de 601 a 470 µs por lectura dentro del worker. El cambio ahorró un 21,9 % en la mediana de 72 rondas emparejadas. A través de HTTP ganó un 10,6 % de caudal en la ruta pública y un 7,7 % con sesión. La latencia de las peticiones más lentas con sesión varió entre ensayos.

El [adaptador de StarlingMonkey](../../../kernel-rs/functions-runner-wasm/src/engine_config.rs) usa Wasmtime 48.0.11 y Rust 1.95.0. Cada petición sigue recibiendo un Store, una instancia y un estado JavaScript nuevos. El preparador mantiene su propia versión de Wasmtime. Hay que actualizar el Kernel y el runner juntos. La clave de la caché incluye la versión del motor, así que el Kernel recompila los componentes nativos de la versión anterior.

## Dónde se ahorra tiempo

La sonda ejecutó un handler Hono que pide 20 filas a un puente de Rust. Cada ronda descartó cinco invocaciones y midió 101. La tabla muestra la mediana de las medianas de 20 rondas en microsegundos. Cada columna se calcula por separado. El ciclo suma la creación del Store, la instanciación y la destrucción en cada muestra. El total incluye también la llamada al handler y el paso de datos por el puente.

| Motor y configuración | Store | Instanciar | Handler | Destruir | Ciclo | Total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 38.0.4 anterior | 0,46 | 124,75 | 343,00 | 52,08 | 179,08 | 526,79 |
| 48.0.11 sin escaneo | 0,29 | 111,27 | 197,15 | 47,00 | 159,77 | 357,81 |
| 48.0.11 con escaneo automático | 0,29 | 110,96 | 196,42 | 43,42 | 155,40 | 353,00 |
| 48.0.11 con copia en escritura sin escaneo | 0,50 | 6,19 | 192,83 | 197,06 | 203,85 | 398,52 |
| 48.0.11 con copia en escritura y escaneo, solo en la sonda | 0,29 | 4,54 | 180,69 | 27,88 | 32,85 | 214,52 |

El Store cuesta menos de un microsegundo. En 48.0.11, activar el escaneo recortó un 2,54 % del ciclo y un 1,39 % del total frente a la misma versión sin escaneo. Ganó 19 de 20 rondas. La mayor diferencia entre versiones aparece durante la llamada al handler. Las sondas de 38 y 48 se ejecutaron por separado y cambiamos también de Rust 1.91.1 a 1.95.0. Para comparar las dos versiones intercalamos procesos en la [prueba del worker](ciclo-worker.tsv) con el mismo componente portátil y 21.744 invocaciones medidas. La versión nueva ganó las 72 rondas.

En los [datos por fase](ciclo-etapas.tsv), `first` corresponde a 38, `modern` a 48 y `modern/scan` a la configuración elegida. `modern/final` y `modern/file` miden dos variantes experimentales de copia en escritura. En los demás ficheros, `ref` identifica el worker anterior y `final` el nuevo sin copia en escritura.

## Aislamiento

En Linux, Wasmtime puede consultar qué páginas debe limpiar antes de devolver memoria al pool. [Wasmtime 48.0.11](https://github.com/bytecodealliance/wasmtime/blob/v48.0.11/crates/wasmtime/src/runtime/vm/sys/unix/pagemap.rs#L270-L381) incluye páginas presentes y páginas enviadas a swap, y reanuda el recorrido por tandas de 64 regiones. Si Linux no ofrece `PAGEMAP_SCAN`, el modo automático conserva la limpieza convencional. El pool mantiene hasta 10 MiB de memoria lineal y 256 KiB de tabla residentes.

[La prueba de aislamiento](../../../kernel-rs/functions-runner-wasm/tests/worker_isolation.rs) comprueba tres posiciones de cada bloque de 4096 bytes en un array de 12 MiB. Alterna escrituras al final del bloque, errores después de escribir en uno de cada cinco bloques y errores después de sobrescribir todo el array. La siguiente petición verifica los ceros y los marcadores originales antes de tocar los datos. Comprueba también el error esperado y que el PID no cambie.

En Docker repetimos la secuencia 128 veces por modo con la política de producción `MemoryPolicy::Wasm`, UID 10002 y límite de escritura cero. Pasaron 768 invocaciones con escaneo obligatorio, 768 en automático y 768 sin escaneo. El sistema tenía swap, pero la prueba no verifica que Linux enviase esas páginas concretas a swap.

## Qué descartamos

- En [Wasmtime 38.0.4](https://github.com/bytecodealliance/wasmtime/blob/v38.0.4/crates/wasmtime/src/runtime/vm/sys/unix/pagemap.rs) el escaneo buscaba páginas presentes. Ampliar el buffer de 32 a 512 regiones redujo el total de 504 a 360 µs con copia en escritura en una compilación de diagnóstico. El cambio dejaba fuera de la consulta las páginas en swap. El runner anterior sigue con el escaneo desactivado.
- Reagrupar los segmentos de datos y alinearlos a 128 bytes ahorró un 1,46 % en 14 de 20 rondas frente a la disposición de referencia. Dejamos el preparador intacto.
- La copia en escritura con escaneo llegó a 215 µs en la sonda. El worker carga el componente desde un descriptor de solo lectura heredado. Con esa ruta, Wasmtime intentó escribir una imagen en un archivo de memoria y el worker falló con `RLIMIT_FSIZE=0`. La sonda sí podía abrir el archivo por nombre. Para repetirlo en producción haría falta que Wasmtime aceptase el descriptor abierto del componente como respaldo de la imagen. Se mantienen los permisos privados de la caché y el límite de escritura.

## Lecturas HTTP frente a Next.js

El 16 de diciembre de 2026 probamos una app en Docker sobre Linux 7.0.14 arm64 con nueve CPU visibles. Usamos cuatro workers, ocho conexiones, 48 cuentas, SQLite en WAL y lecturas de 20 filas con 96 caracteres de relleno. Next.js 16.4.6 corrió con `next start` en Node 26.0.0. Ambos lados usaron Hono 4.13.19 con TrieRouter. El cliente verificó el contenido de cada respuesta y el rechazo con 401 sin sesión en la ruta privada. Las pruebas miden procesos calientes.

En la [comparación de 129.600 peticiones](ciclo.tsv) rotamos el orden de los tres servidores durante 18 rondas de 1200 peticiones por ruta y servidor. El caudal es la mediana de las rondas. Los percentiles reúnen las 21.600 latencias de cada fila. Las columnas de cambio y porcentaje de Next.js usan la mediana de los cocientes por ronda, que puede diferir del cociente de las medianas.

| Ruta | Servidor | Lecturas/s | p95 ms | p99 ms | Cambio | % de Next.js |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Pública | Konae 38 | 2793 | 4,221 | 5,584 | | 52,0 % |
| Pública | Konae 48 | 3080 | 3,840 | 5,043 | +10,6 % | 59,3 % |
| Pública | Next.js | 5288 | 3,243 | 5,346 | | 100 % |
| Con sesión | Konae 38 | 2815 | 4,304 | 5,596 | | 60,2 % |
| Con sesión | Konae 48 | 3034 | 4,303 | 6,393 | +7,7 % | 63,3 % |
| Con sesión | Next.js | 4586 | 3,346 | 5,215 | | 100 % |

El RSS agregado de los cuatro workers pasó de 102,5 a 98,0 MiB. El componente nativo pasó de 29.459.696 a 24.978.536 bytes. Para aislar el runner, ambos usaron el mismo preparador y un Kernel de prueba que aceptaba las dos versiones. El Kernel de la PR exige 48.0.11. Los hashes confirmaron que cada runner cargó su propio componente nativo.

Repetimos la comparación entre los dos runners en [73.728 lecturas alternadas](ciclo-pares.tsv). Descartamos un primer intento al recibir un 429 y mantuvimos los límites. Cada una de las tres series usó una app nueva y 16 rondas por ruta. Alternamos el orden ABBA y BAAB con bloques de 192 peticiones y 16 de calentamiento. Cada pareja reúne los dos bloques de cada versión.

| Ruta | Cambio mediano de caudal | Cuartiles 25 y 75 | Rondas ganadas | CPU de workers por lectura |
| --- | ---: | ---: | ---: | ---: |
| Pública | +9,15 % | +4,03 % a +13,30 % | 40 de 48 | −13,34 % |
| Con sesión | +8,16 % | +3,90 % a +14,59 % | 40 de 48 | −13,70 % |

El orden influyó en la magnitud. En público la mejora fue del 12,49 % si empezaba 38 y del 4,50 % si empezaba 48. Con sesión fue del 9,26 % y del 5,33 %. Los [percentiles agrupados](ciclo-percentiles.tsv) con sesión también variaron. El p99 subió de 5,60 a 6,39 ms en la comparación con Next.js y bajó de 6,19 a 5,86 ms en la alternada. Estas pruebas respaldan una mejora de caudal para esta carga. No permiten asegurar una mejora del p99 ni extrapolar el resultado a varias apps simultáneas o a Linux amd64.
