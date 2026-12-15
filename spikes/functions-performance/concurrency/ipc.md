# Qué cuesta una lectura entre el Kernel y el worker

Consultar la memoria del worker pasó de 4,39 a 0,33 µs. Con el mismo componente compilado, el caudal HTTP subió un 1,0 % en lecturas públicas y un 1,4 % con sesión.

En Linux, el supervisor comprueba la memoria del worker antes de escribir en la tubería y antes de esperar una respuesta. Una lectura con una acción pasa por esos controles al enviar la petición, recibir la operación, enviar las filas y recibir la respuesta. Si tiene que reintentar, vuelve a comprobar la memoria.

El [cambio del supervisor](../../../kernel-rs/functions-executor/src/supervisor.rs) conserva abierto un descriptor de `/proc/<pid>/statm` por worker. En cada control lee desde el comienzo y convierte las páginas residentes a bytes con el tamaño de página del sistema. Si falla la lectura o la conversión, vuelve a consultar `VmRSS` en `status`. Cuando el worker requiere una medida y fallan ambas vías, el supervisor sigue rechazando la ejecución. Los plazos, los permisos y la creación de una instancia por petición siguen igual.

[Ilúvatar](https://github.com/COS-IN/iluvatar-faas/blob/34e7f39c631274e91d6773470b021c76a3aaa0bf/src/Il%C3%BAvatar/iluvatar_worker_library/src/services/containers/containerd/containerd.rs#L1190-L1218) lee el segundo campo de `statm` y calcula MiB con páginas de 4096 bytes. Konae necesita comparar bytes y funcionar también con otras páginas. [Linux documenta](https://man7.org/linux/man-pages/man5/proc_pid_statm.5.html) que este campo y `VmRSS` comparten la misma aproximación al RSS.

## Cuánto ahorra el descriptor

En Docker con Linux arm64 y páginas de 4096 bytes, un proceso reservó sucesivamente 0, 64 y 1 MiB. Ambas lecturas dieron 7.192.576, 74.305.536 y 8.245.248 bytes. Tras terminar el proceso, el descriptor dejó de dar una muestra. En 24 pares de bloques de 4.000 consultas, la mediana del coste medio por bloque bajó de 4,394 a 0,330 µs.

Medí después la invocación completa de un worker con Hono y una acción que devuelve 20 filas fijas. El supervisor comprobó el estado y los 2.841 bytes de cada respuesta. Esta prueba incluye la creación y destrucción del Store y la instancia, JavaScript, serialización, tuberías y cambios de hilo. Deja fuera HTTP, autenticación y SQLite.

| Supervisor | Mediana de las tandas, µs | p95 global, µs | Cambio por par frente al control | Tandas ganadas |
| --- | ---: | ---: | ---: | ---: |
| `status` | 656,6 | 764,2 | | |
| `statm` | 644,7 | 742,6 | −1,45 % | 18/24 |
| `statm` y `BufReader` para la salida del worker | 647,8 | 719,8 | −1,99 % | 21/24 |

Cada tanda usó un worker nuevo, 25 calentamientos y 500 lecturas medidas. Repetí cuatro veces los seis órdenes posibles. El cambio por par es la mediana de los cambios relativos entre tandas correspondientes. El búfer adicional solo superó a `statm` en 13 de 24 tandas. Lo descarté.

## Dónde se gasta el tiempo dentro del worker

En esta prueba un puente de Rust responde con las filas fijas dentro del mismo proceso. Cada llamada usa una instancia nueva. Verifiqué el cuerpo completo en cada caso. Las cifras excluyen los mensajes entre procesos. Las dos tablas siguientes corresponden a series independientes. En cada serie alterné 14 bloques por variante con cinco calentamientos y 100 mediciones por bloque. Para cada columna tomé la mediana de los valores centrales superiores de los bloques.

| Variante | Crear y destruir, µs | Ejecutar, µs | Ciclo completo, µs |
| --- | ---: | ---: | ---: |
| Hono y acción | 176,6 | 342,4 | 522,8 |
| Function directa y acción | 161,8 | 245,2 | 406,4 |
| Function directa con filas literales y `Response.json` | 163,0 | 223,8 | 389,0 |
| Function directa con el JSON ya preparado | 164,1 | 206,6 | 372,8 |
| Hono y acción con Portable Baseline | 185,9 | 651,3 | 839,3 |

La Function directa llama a la misma acción sin seleccionar una ruta ni entrar en Hono. La diferencia de 97,2 µs de ejecución incluye todo el código que desaparece al quitar esas capas. Al sustituir la llamada a la acción por un literal también cambia cómo JavaScript construye las filas. Estas diferencias orientan la investigación y no aíslan el coste de una sola función.

Activé `ENABLE_PBL=1` solo en un preparador experimental. [StarlingMonkey](https://github.com/bytecodealliance/StarlingMonkey/blob/9dda8ba7fcda2e17c6795d402f0478cf4c1f7f37/runtime/engine.cpp#L318-L325) activa así Portable Baseline desde la primera ejecución. El ciclo empeoró un 61 %.

## Qué ajustes de Spin y fn0 probé

Copié los tamaños de memoria y tabla residentes de [Spin](https://github.com/spinframework/spin/blob/18e482d7495acaade9bb3d2e5bf9af99965296c4/crates/core/src/lib.rs#L175-L182) y [fn0](https://github.com/NamseEnt/fn0/blob/ef59f7b0528b8777dc5f53018a468c1fadbd6048/fn0/wasmtime/src/lib.rs#L21-L45) en la sonda de Konae. Para fn0 también activé la selección automática de `PAGEMAP_SCAN`, disponible en este Linux. Probé por separado su nivel de optimización de Cranelift. Todos los casos ejecutan el mismo componente Hono en Wasmtime 38.0.4 dentro de Konae.

| Ajuste | Crear y destruir, µs | Ejecutar, µs | Ciclo completo, µs |
| --- | ---: | ---: | ---: |
| Konae, 10 MiB y 256 KiB | 161,3 | 320,5 | 482,3 |
| Spin, 2 MiB y 512 KiB | 204,2 | 327,7 | 532,7 |
| fn0, 16 MiB y 1 MiB con escaneo automático | 159,8 | 323,2 | 484,5 |
| Konae con Cranelift sin optimizar | 167,4 | 338,2 | 507,5 |
| Konae con Cranelift `SpeedAndSize` | 164,0 | 324,5 | 490,4 |

El ajuste de fn0 ahorró 1,5 µs en crear y destruir la instancia. El ciclo completo quedó a 2,2 µs del control. Conservé la configuración de Wasmtime de Konae.

## Lecturas HTTP frente a Next.js

Usé Linux arm64 en Docker, Rust 1.91.1 en release, Node 26.0.0, Next.js 16.4.6 y Hono 4.13.13. El control es `4a255722` y la variante con `statm` es `6bf24c7c`. Dentro de cada serie ambos Kernels ejecutaron los mismos binarios del preparador y del runner. Los servidores usaron copias separadas de los datos. Cada Kernel contó con cuatro workers con UID 10002. Después de cada ronda comprobé que el candidato conservaba cuatro descriptores de `statm` y el control ninguno.

El cliente de ocho conexiones consultó una app con 12.544 filas en SQLite WAL. Alternó 48 cuentas sintéticas, comprobó el rechazo sin sesión y validó las 20 filas de cada respuesta. Cada ronda rotó el orden de los tres servidores y alternó el orden de los accesos. Solo un servidor recibió carga a la vez. Tras 48 calentamientos por caso medí 1.800 consultas. El [TSV](ipc.tsv) incluye caudal por ronda y latencias. La tabla muestra medianas de caudal y p95 sobre las peticiones de cada caso.

| Serie | Servidor | Públicas/s | p95, ms | Con sesión/s | p95, ms |
| --- | --- | ---: | ---: | ---: | ---: |
| 18 rondas | Control | 2.971 | 4,20 | 2.938 | 3,91 |
| 18 rondas | statm | 3.117 | 3,80 | 3.075 | 4,01 |
| 18 rondas | Next.js | 5.329 | 3,05 | 4.784 | 3,67 |
| 12 rondas | Control | 2.929 | 3,83 | 2.776 | 4,19 |
| 12 rondas | statm | 2.959 | 3,59 | 2.815 | 3,90 |
| 12 rondas | Next.js | 5.616 | 3,03 | 4.863 | 3,12 |

En la primera serie, cada Kernel preparó la app en su propia caché. Los nombres de los ficheros compilados eran distintos. En la segunda invertí el orden de arranque y copié el componente y su alias a la segunda caché antes del calentamiento. Verifiqué el mismo SHA-256 del componente nativo en ambos servidores. El runner pasó de la compilación del control en la primera serie a la del candidato en la segunda. Las comparaciones entre Kernels corresponden a una misma serie.

Las 324.000 lecturas medidas pasaron las comprobaciones. En la primera serie el candidato ganó 11 de 18 rondas públicas y 12 de 18 con sesión. El p95 con sesión subió 0,10 ms. En la segunda ganó 7 de 12 públicas y 10 de 12 con sesión. El p95 bajó en ambos accesos.

Con el mismo componente nativo, el cociente de las medianas de caudal mejoró un 1,03 % en público y un 1,41 % con sesión. Al calcular primero el cambio por ronda, las medianas fueron +0,34 % y +4,12 %. La mitad central de los cambios públicos quedó entre −0,35 % y +1,65 %. El ahorro en cada consulta de memoria se distingue mejor que la ganancia en HTTP.

Konae alcanzó el 52,7 % del caudal público de Next.js y el 57,9 % con sesión en la segunda serie. El Kernel y sus workers consumieron en conjunto 1,46 y 1,57 ms de CPU por lectura frente a 0,23 y 0,26 ms en Next.js. Los servidores ejecutaron el mismo handler, pero Next.js accedió a SQLite dentro del proceso. Konae ejecutó cada petición en una instancia nueva y llamó a una acción a través del supervisor.
