# Concurrencia en las Functions de Konae sobre Linux

La [comparación con k6](k6/README.md) mide seis apps durante tres minutos en Docker Linux. Separa el caudal con 24 clientes de las respuestas fallidas y las iteraciones omitidas a 3600 lecturas por segundo.

La [prueba de entrada de invocaciones](entrada.md) separa la limpieza de la instancia anterior del tiempo que tarda el hilo de Wasmtime en recibir una petición. Compara 406.656 lecturas HTTP y prueba 440 cancelaciones con la versión integrada.

La [prueba del canal de respuestas](canales.md) mide la entrega directa a StarlingMonkey. Compara 332.928 lecturas HTTP y comprueba la cancelación con respuestas parciales en 12 posiciones.

La [prueba del umbral de 2 KiB](umbral.md) mide cuánto cuesta entregar 20 filas a StarlingMonkey. Compara 332.928 lecturas HTTP y muestra qué pasa cuando un decimal obliga a repetir la decodificación.

La [prueba de filas mixtas](mixtas.md) compara 471.456 lecturas HTTP con identificadores de texto y enteros. Mide cuánto tarda el worker en validar los datos de las acciones y pasarlos a JavaScript.

La [prueba de copia en escritura](cow.md) compara el worker con el descriptor de solo lectura y la copia anterior. Incluye dos tandas frente a Next.js, una prueba sin escaneo de páginas y tres minutos con seis apps.

La [prueba del ciclo de Wasmtime](ciclo.md) separa la creación del Store, la instanciación y la limpieza. Compara 203.328 lecturas HTTP y comprueba el aislamiento tras errores con y sin escaneo de páginas.

La [prueba de cabeceras y contexto](contexto.md) separa el coste de construir Request, Response y el contexto de la acción. Compara 406.656 lecturas HTTP y muestra por qué el ahorro dentro del worker no bastó para cambiar el adaptador.

La [comparación de respuestas binarias y JSON](respuestas.md) mide el coste de devolver el cuerpo al Kernel. Incluye 183.600 lecturas HTTP frente a Next.js y 17.280 invocaciones que alternan los formatos en el mismo proceso.

La [lectura directa de las respuestas del worker](tuberias.md) compara los cambios de contexto y el tiempo de una acción con y sin JavaScript. Incluye 334.800 lecturas HTTP frente a Next.js.

La [prueba de filas de SQLite](filas.md) mide cuánto cuesta pasar el JSON del Kernel a StarlingMonkey. Compara 352.000 lecturas HTTP y aísla el tiempo del worker con el mismo componente compilado.

La [prueba de cabeceras](cabeceras.md) compara cómo StarlingMonkey valida y copia los valores de una respuesta. Mide 409.600 lecturas con y sin cuatro campos adicionales.

La [comparación de routers de Hono](hono.md) mide cuándo conviene preparar las rutas al cargar el módulo. En `run.py`, `--hono-router trie` conserva la referencia. Usa `lazy` para el router predeterminado de Hono y `ready` para ejecutar la primera búsqueda al registrar la última ruta. El resultado guarda la opción en `honoRouter`.

La [prueba del supervisor y del puente con JavaScript](ipc.md) mide cuánto cuesta consultar la memoria del worker en cada intercambio y compara los ajustes de Spin y fn0 sobre la misma Function.

El [experimento con el heap de SpiderMonkey](spidermonkey.md) mide nueve políticas de inicialización dentro del motor y compara dos recompilaciones con el motor publicado y Next.js.

La [medición del estado inicial](estado-inicial.md) cuenta los bytes que Wasmtime copia por petición y compara los mismos procesos en caliente con Next.js.

La [prueba de restauración de JavaScript](restauracion.md) compara el coste de crear y destruir una instancia por petición y mide las lecturas frente a Next.js con dos, cuatro y ocho workers.

La [comparación de lecturas con Next.js](lecturas.md) mide cuánto cuesta devolver 20 y 200 filas, con dos y cuatro workers por app.

La [prueba del nuevo reparto de workers](reparto.md) mide tres minutos por configuración y compara las peticiones HTTP con Next.js, Spin y fn0. Las cifras siguientes corresponden al estudio previo.

## Estudio inicial

El 14 de diciembre de 2026 probé el Kernel y tres cambios del planificador en Docker sobre Linux arm64. La comparación con Spin, Ilúvatar y fn0 es de diseño. Todas las cifras de rendimiento corresponden a Konae. Ese estudio dejó intacto el código de producción.

Mantendría `KONAE_FUNCTIONS_APP_SLOTS=2` con ocho workers globales en instalaciones con muchas apps activas. Si predomina una app, probaría `KONAE_FUNCTIONS_APP_SLOTS=4`. Con ocho clientes, el p95 de la mezcla de lecturas y escrituras bajó de 18,85 a 8,38 ms. Con ocho workers por app la mezcla apenas mejoró y subió el coste para las vecinas. El ajuste afecta a todos los Deployments de la instalación.

La primera mejora que probaría en el Kernel es [aplazar la expulsión durante una ráfaga corta](busy.patch). En seis sesiones por variante, las apps vecinas pasaron de 840 arranques de proceso a 44 en 840 lecturas tras las ráfagas. La app que genera las ráfagas pagó parte del coste. Su p95 mediano para completar una ráfaga subió de 13,49 a 15,45 ms.

Las 53 sesiones sumaron 58.425 peticiones con los calentamientos incluidos. El cliente validó 55.582 respuestas correctas y contó 2.843 rechazos por `queue_full`, todos en la [prueba de sobrecarga](#ráfagas-de-24-peticiones). El banco de pruebas verificó las 3.900 escrituras en SQLite. El [TSV](results.tsv) incluye los percentiles, el caudal y los rechazos por sesión.

## Una app con ocho clientes

Cada cifra de latencia corresponde a la mediana de los p95 de tres sesiones. Las tasas son medianas de operaciones completadas por segundo. En cada sesión se verificaron las respuestas y las escrituras. No hubo rechazos en estas tandas.

| Workers por app | GET p95, ms | GET/s | POST p95, ms | POST/s | Mezcla p95, ms | Mezcla, ops/s |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2 | 10,64 | 1.012 | 24,44 | 482 | 18,85 | 999 |
| 4 | 9,96 | 1.489 | 12,50 | 980 | 8,38 | 1.352 |
| 8 | 6,83 | 1.670 | 16,24 | 822 | 8,22 | 1.395 |

Con cuatro workers la mezcla completó un 35 % más de operaciones por segundo que con dos. Pasar de cuatro a ocho añadió un 3 % en la mezcla y un 12 % en lecturas. El p95 de escritura empeoró. El límite de turnos para POST con Actions cambia junto con los workers, de uno a dos y después a cuatro. La prueba combina ambos efectos.

| Workers | Última respuesta de la primera ráfaga, ms | GET en serie p95, ms | Suma de RSS al terminar, MiB |
| ---: | ---: | ---: | ---: |
| 2 | 29,72 | 3,77 | 55,3 |
| 4 | 28,40 | 3,89 | 111,0 |
| 8 | 56,41 | 5,46 | 221,9 |

El RSS suma la memoria residente de los workers vivos en cada sesión. Puede contar páginas compartidas varias veces. La primera ráfaga parte de un Kernel listo y una app preparada, sin procesos de Functions activos.

### Tiempos internos

Usé una sesión adicional por configuración con trazas. Los p95 están en ms. El handler incluye llamadas a las Actions y el IPC.

| Workers | GET espera worker | GET espera hilo | GET espera permiso SQL | GET handler | POST espera turno | POST espera bloqueo de datos |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2 | 6,964 | 0,116 | 0,003 | 2,601 | 12,001 | 0,005 |
| 4 | 1,511 | 0,114 | 0,003 | 2,145 | 19,543 | 0,283 |
| 8 | 0,060 | 0,759 | 0,533 | 5,540 | 3,630 | 2,080 |

La espera de un worker cae al aumentar el límite. A ocho workers crecen la espera de permisos SQL en lecturas y la del bloqueo exclusivo en escrituras. La cola de POST varió entre sesiones. Para atribuirle una mejora conviene variar por separado los turnos de escritura y el número de workers.

## Dos apps por turnos

| Límite por app | Ráfaga de A completa p95, ms | Primera lectura de B p95, ms | Segunda lectura de B p95, ms | Arranques en B tras A |
| ---: | ---: | ---: | ---: | ---: |
| 2 | 20,20 | 4,94 | 8,81 | 0 de 20 |
| 4 | 29,83 | 4,04 | 5,59 | 0 de 20 |
| 8 | 15,93 | 13,49 | 3,68 | 20 de 20 |

Cuando A pudo ocupar toda la instalación, la primera lectura posterior de B siempre arrancó un proceso. A solo arrancó cinco veces tras el calentamiento. La reserva permite que A retire el proceso de B y termine reutilizando uno propio. El span de inicio identifica cada arranque, pero no registra el motivo de la expulsión. Las 20 ráfagas por configuración bastan para observar el patrón. El p95 de cada una de estas series depende de una sola observación, la segunda más lenta.

## Tres políticas de ampliación con ocho apps

Las tres variantes cambian la decisión de retirar un worker inactivo de otra app cuando la instalación está llena y ya hay un worker compatible ocupado. Si queda un hueco libre, el Kernel puede usarlo sin esperar. Si la app carece de workers compatibles puede seguir pidiendo su primer proceso. Los parches mantienen los límites de admisión, los plazos, los permisos SQL y el aislamiento de cada invocación.

- [Espera fija](grace.patch) da hasta 3 ms a cada reserva para que quede libre un worker propio.
- [Antigüedad](recent.patch) suprime esa espera si existe un proceso que lleve al menos 50 ms libre.
- [Actividad continua](busy.patch) usa una sola ventana de 12 ms por periodo de actividad del Deployment. El reloj comienza con la primera admisión y se reinicia cuando ya no quedan solicitudes admitidas ni reservas de ese periodo. Con solicitudes solapadas, la ventana caduca y el Kernel puede ampliar aunque cada petición sea corta. Este reloj aproxima la duración de la demanda. No mide directamente cuánto tiempo lleva la cola sin vaciarse.

Los tres intervalos son hipótesis experimentales. El temporizador y la planificación de Linux pueden retrasar la reanudación. Los parches solo se aplicaron en copias para la prueba.

### Qué ocurrió al llenar los ocho huecos

Cada fila resume sesiones del mismo binario y la misma serie. Los tiempos son medianas de los p95 por sesión. La columna de arranques cuenta las primeras lecturas de las siete vecinas tras cada ráfaga de A. Cada parche tiene su propio control porque la velocidad del entorno varió entre series.

| Serie | Kernel | Sesiones | Arranques en vecinas | p95 vecinas, ms | p95 hasta completar ráfaga de A, ms | GET/s sostenidos en A |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Espera fija | Control | 2 | 280/280 | 12,74 | 16,86 | 2.045 |
| Espera fija | 3 ms | 2 | 7/280 | 3,05 | 8,84 | 1.287 |
| Antigüedad | Control | 2 | 280/280 | 6,71 | 10,57 | 1.652 |
| Antigüedad | 50 ms | 2 | 14/280 | 3,61 | 12,09 | 1.375 |
| Actividad continua | Control | 6 | 840/840 | 9,77 | 13,49 | 1.414 |
| Actividad continua | 12 ms | 6 | 44/840 | 4,32 | 15,45 | 1.723 |

La espera fija se renueva con cada reserva. Un único proceso puede quedar libre antes de que venza cada espera aunque la cola lleve tiempo llena. La app activa perdió un 37 % de caudal sostenido. Las vecinas conservaron sus procesos incluso después de las 320 lecturas de A. Con el umbral de antigüedad, A amplió durante la carga sostenida pero perdió un 17 % de caudal frente a su control.

Con la ventana de actividad continua, A pudo ampliar durante la tanda sostenida en las seis sesiones. Después de esa tanda las vecinas arrancaron 42 veces en 42 lecturas, igual que con el control. El beneficio se concentra en las ráfagas breves. En el patrón fijo de esta prueba, retirar un proceso puede provocar que cada vecina retire el de la siguiente. Los 840 arranques del control no implican 840 expulsiones directas por parte de A.

Repetí dos veces la serie de actividad continua porque las dos primeras sesiones del parche dieron resultados dispares. Las seis registraron 28, 0, 8, 0, 1 y 7 arranques en las vecinas por cada 140 primeras lecturas. El p95 de las ráfagas de A llegó a 30,66 ms en la peor sesión. Los 320 GET sostenidos duran una fracción de segundo. Los datos justifican seguir probando la política, pero no permiten prometer una mejora sostenida del 22 %.

### Qué probaría antes de integrarlo

1. Instrumentar [la reserva](../../../kernel-rs/kernel/src/functions/runtime.rs#L358) para distinguir la reutilización, la retirada de un proceso ajeno y la retirada que termina sin crear otro proceso. Medir el tiempo hasta que queda libre un worker compatible y el coste de arrancar otro. Hoy las trazas solo permiten contar los arranques.
2. Comparar la ventana de 12 ms con una decisión basada en la espera real de la petición más antigua y el tiempo de servicio reciente. Si ya hay capacidad libre, usarla. Si hay que retirar un proceso, esperar como máximo hasta la primera liberación prevista, siempre dentro del plazo de la petición. Comprobar cancelaciones y plazos con el mismo contrato de Functions.
3. Repetir con llegadas a ritmo fijo, orden aleatorio de las vecinas, distintas duraciones de Function y minutos de carga sostenida. Medir p99, rechazos y operaciones completadas por app. Descartaría una variante que protege a las vecinas a costa de bloquear el crecimiento de una cola persistente.

## Ráfagas de 24 peticiones

El límite de admisión decide cuántas peticiones pueden estar dentro del Deployment, incluidas las que esperan. El límite de workers decide cuántas pueden ejecutar una Function a la vez. Aumentar solo los workers dejó fuera casi dos tercios de las solicitudes en estas ráfagas.

| Admisión | Workers | Éxitos de 1.440 | 503 de 1.440 | p95 de éxitos, ms | GET correctos/s |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 8 | 2 | 485 | 955 | 9,85 | 1.169 |
| 8 | 4 | 485 | 955 | 9,07 | 1.673 |
| 8 | 8 | 507 | 933 | 6,22 | 1.818 |
| 24 | 2 | 1.440 | 0 | 23,56 | 1.133 |
| 24 | 4 | 1.440 | 0 | 24,93 | 1.380 |
| 24 | 8 | 1.440 | 0 | 16,07 | 1.709 |

Cada ráfaga empieza al terminar la anterior, sin reintentos. Un rechazo rápido adelanta la siguiente ráfaga. Por eso los GET correctos por segundo pueden subir mientras cae la fracción de peticiones atendidas. Algunas solicitudes terminan antes de que el Kernel reciba la última de la ráfaga y liberan una plaza.

Con cuatro workers, subir `KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION` de 8 a 24 permitió atender las 1.440 lecturas con un p99 mediano de 35,23 ms. Aceptaría ese intercambio para ráfagas aisladas si el presupuesto de latencia lo permite. Tres apps con 24 solicitudes simultáneas cada una ya superarían el límite global de 64. Esta prueba no mide ese caso.

### Dos apps con tráfico simultáneo

A mantiene ocho clientes y B encadena consultas de una en una. Cada celda resume tres sesiones. B completó 480 lecturas en cada configuración. Ambas apps terminaron sin rechazos.

| Admisión | Workers por app | GET/s de A | p95 de A, ms | p95 de B, ms | p99 de B, ms |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 8 | 2 | 1.437 | 7,99 | 2,71 | 3,30 |
| 8 | 4 | 2.314 | 5,16 | 3,39 | 4,66 |
| 8 | 8 | 1.968 | 7,15 | 10,96 | 14,80 |
| 24 | 2 | 882 | 15,10 | 4,94 | 10,48 |
| 24 | 4 | 1.346 | 10,78 | 6,11 | 24,34 |
| 24 | 8 | 1.103 | 16,47 | 25,84 | 44,72 |

Dentro de cada serie, cuatro workers dieron el máximo de lecturas por segundo en A. Con ocho, el p95 de B se multiplicó por más de tres frente a cuatro. La diferencia entre las dos series muestra la variación del entorno. En esta fase A solo tiene ocho clientes y B uno, así que ninguna necesita una admisión superior a ocho. Las series se ejecutaron en momentos distintos y después de ráfagas con distinta cantidad de trabajo. No se puede atribuir la diferencia de tiempos entre series al límite de admisión.

## Qué aprovechar de cada proyecto

### Ilúvatar calcula el coste de esperar

El [planificador de CPU](https://github.com/COS-IN/iluvatar-faas/blob/34e7f39c631274e91d6773470b021c76a3aaa0bf/src/Il%C3%BAvatar/iluvatar_worker_library/src/services/invocation/cpu_q_invoke.rs#L380-L429) estima el tiempo de cola según el trabajo pendiente y los núcleos. Luego añade el coste histórico de ejecutar la función en un contenedor caliente, precalentado o frío. Permite cambiar la política de cola. Su [vía rápida](https://github.com/COS-IN/iluvatar-faas/blob/34e7f39c631274e91d6773470b021c76a3aaa0bf/src/Il%C3%BAvatar/iluvatar_worker_library/src/services/invocation/cpu_q_invoke.rs#L298-L332) para funciones breves requiere un contenedor disponible de inmediato. El [artículo de HPDC](https://afuerst.github.io/assets/Il%C3%BAvatar.pdf#page=7) explica el coste de imponer una cola a trabajos cortos.

En Konae una petición puede terminar antes de que arranque el proceso que se le asignaría. Cuando ya hay un worker compatible ocupado y la instalación está llena, conviene comparar la espera hasta la siguiente liberación con el coste de expulsar un proceso y arrancar otro. La primera prueba usa un margen fijo para aislar esa decisión. Mantiene los permisos de admisión, los turnos de escritura y el plazo original. Una vía rápida que saltara esos límites permitiría que una app agotase el presupuesto de las demás.

### Spin distingue la memoria reutilizable del estado de una petición

Spin [dimensiona por separado](https://github.com/spinframework/spin/blob/096e1e8015c04a966eb3403dc5880eb07e4cab6a/crates/core/src/lib.rs#L92-L150) los límites de instancias, memorias, tablas y pilas. En [WASI P2](https://github.com/spinframework/spin/blob/096e1e8015c04a966eb3403dc5880eb07e4cab6a/crates/trigger-http/src/wasi.rs#L65-L102) crea una instancia por petición. En [WASI P3](https://spinframework.dev/v4/http-trigger) puede solapar peticiones sobre la misma instancia. Distingue [llena por ahora y agotada para siempre](https://github.com/spinframework/spin/blob/096e1e8015c04a966eb3403dc5880eb07e4cab6a/crates/trigger-http/src/server.rs#L774-L807) con límites de concurrencia y uso acumulado.

Konae ya conserva [componentes enlazados](../../../kernel-rs/functions-runner-wasm/src/starling.rs#L258) y [recicla las asignaciones de Wasmtime](../../../kernel-rs/functions-runner-wasm/src/engine_config.rs#L35). Cada proceso admite una instancia de componente a la vez. Aumentar ese contador por sí solo no paraleliza el protocolo. Una prueba posterior podría comparar dos procesos con un proceso que aloje dos Stores independientes para la misma versión. Haría falta separar los mensajes por invocación, las cancelaciones, los plazos, los contadores de memoria y los fallos. Hoy [el supervisor puede matar el grupo entero](../../../kernel-rs/functions-executor/src/supervisor.rs#L751). Compartirlo cambiaría el efecto de un timeout sobre la petición vecina. Antes de asumir ese coste, mediría la memoria física por proceso y el tiempo de IPC bajo carga.

### fn0 mantiene afinidad por proyecto y limita la espera

El [pool de fn0](https://github.com/NamseEnt/fn0/blob/ef59f7b0528b8777dc5f53018a468c1fadbd6048/fn0/worker/src/worker_pool.rs#L93-L220) reserva capacidad por proyecto, elige un hilo por hash y entrega el trabajo a una cola acotada. Admite hasta 32 ejecuciones activas y 128 en espera por proyecto en esta revisión. Separa la señal de inicio del resultado. Su [bucle Wasm](https://github.com/NamseEnt/fn0/blob/ef59f7b0528b8777dc5f53018a468c1fadbd6048/fn0/fn0/src/execute.rs#L412-L510) solapa futuros en un Store. [El ejecutor JS](https://github.com/NamseEnt/fn0/blob/ef59f7b0528b8777dc5f53018a468c1fadbd6048/fn0/fn0/src/lib.rs#L828-L889) conserva un isolate por proyecto y lo sustituye cuando queda inutilizable.

En Konae usaría la afinidad para elegir entre workers libres de la misma versión. Si una app alterna muchos componentes, conviene medir cuántas veces el runner vuelve a enlazar un componente y preferir un proceso que ya lo tenga. Con una entrada compartida como la de esta prueba, esa preferencia aporta poco. Fijar toda la app a un solo hilo penalizaría las Functions que consumen CPU. Compartir globales entre peticiones incumple el [contrato de aislamiento](../../../docs/adr/0017-typescript-functions-and-wasm-runner.md). Sí copiaría la separación de tiempos de cola y ejecución, manteniendo un único plazo total.

## Dónde espera Konae

1. [La admisión](../../../kernel-rs/kernel/src/functions/runtime.rs#L261) acepta por defecto 64 solicitudes por instalación y 8 por Deployment. El exceso recibe 503 con `queue_full`. Ampliar la admisión puede cambiar rechazos por espera.
2. [Un POST con Actions](../../../kernel-rs/kernel/src/functions/http.rs#L872) pide turno antes de reservar un worker. El [tope](../../../kernel-rs/kernel/src/server/throttle.rs#L222) es la mitad de los slots, entre 1 y 4. Al pasar de 2 a 4 slots también se pasa de 1 a 2 turnos. Las mediciones de escritura combinan ambos efectos.
3. [La reserva](../../../kernel-rs/kernel/src/functions/runtime.rs#L358) intenta reutilizar un proceso del mismo Deployment, versión y digest. Si queda capacidad lo crea. Si falta, puede retirar el proceso inactivo más antiguo de otra app. Al terminar la retirada vuelve a buscar. Para entonces podría haberse liberado un proceso propio.
4. [El Kernel](../../../kernel-rs/kernel/src/functions/http.rs#L947) pasa al pool de hilos bloqueantes, comprueba los artefactos e invoca al runner. La primera Action pide el [bloqueo de datos](../../../kernel-rs/kernel/src/actions/lock.rs#L22) y un permiso SQL. Hay cuatro permisos por app. El bloqueo de escritura sigue siendo exclusivo. [El worker se libera](../../../kernel-rs/kernel/src/functions/http.rs#L1125) antes de terminar la transacción.

## Cómo se midió

Docker Desktop ejecutó Linux 7.0.14-linuxkit arm64 con nueve CPU y 7,75 GiB de RAM. El cliente Node 26.0.0, el Kernel, los procesos Wasm y SQLite compartieron el mismo contenedor, con red externa desactivada. Cada perfil usó su propio contenedor. Los datos se escribieron en el sistema de archivos de Linux. Los tiempos se tomaron desde el cliente HTTP por loopback. La compilación de la app y el arranque del Kernel quedan fuera de la medida.

Compilé el Kernel, StarlingMonkey y el preparador con Rust 1.91.1 en release a partir de una copia local basada en `2d89a12d` con cambios sin confirmar. Reutilicé dependencias de compilación de la imagen local `konae-functions-verify`. Para estas mediciones usé la opción `BENCH_BINARIES` con esos binarios compilados en Docker. Buildx validó el Dockerfile. Queda sin probar la compilación completa desde cero con el script. La política Wasm fue la de producción, con `KONAE_FUNCTIONS_DEVELOPMENT=0`. El banco de pruebas comprobó en `/proc` el UID y GID 10002 de los workers vivos al terminar cada sesión. El Kernel usó 10001. La captura de trazas locales activa el modo de prueba del Kernel, que mantiene la política de aislamiento Wasm.

La app del [fixture de referencia](https://github.com/danibram/konae/tree/a72833edb0f769dd1946e7cf0af97038896f532d/spikes/functions-next) usa Hono 4.13.13 con una entrada compartida. El cliente valida las 20 filas que devuelve cada GET sobre 12.544 filas iniciales. Cada POST usa una clave de idempotencia distinta y el banco de pruebas relee cada escritura en SQLite. Las apps vecinas ejecutan el mismo código sobre tablas vacías. Las peticiones usan direcciones sintéticas distintas para separar los límites de concurrencia del límite por cliente.

### Perfiles

| Serie en [results.tsv](results.tsv) | Carga |
| --- | --- |
| `single` | Tres rondas con 2, 4 y 8 slots en orden rotatorio. Cada sesión empieza con 8 lecturas simultáneas y 32 de calentamiento. Las siguientes tandas tienen 320 peticiones cada una. La mezcla contiene tres GET por POST. Hay una ronda adicional de 80 peticiones por tanda con trazas. |
| `pair` | Una ronda con dos apps. Tras calentar ambas, se repiten 20 ciclos con ocho lecturas simultáneas en A y después dos lecturas seguidas en B. |
| `grace`, `recent`, `busy` | Ocho apps con dos slots por app y ocho globales. Se alterna control, parche, parche, control. Cada sesión calienta A y sus siete vecinas. Cada uno de los 20 ciclos envía ocho GET simultáneos a A y luego dos a cada vecina en orden fijo. Se añaden 320 lecturas sostenidas en A con ocho clientes y una última lectura en cada vecina. |
| `pressure8`, `pressure24` | Tres rondas por límite de admisión con 2, 4 y 8 slots. Primero se lanzan 20 ráfagas de 24 GET esperando a que termine cada ráfaga. Luego se ejecutan ocho clientes en A mientras B encadena 160 lecturas de una en una. |

En las pruebas sin trazas, las tablas muestran la mediana de los percentiles de cada sesión. En las comparaciones de parches se agrupan las sesiones de la misma política con su propio control. Las series `busy2` y `busy3` repiten `busy` después de las pruebas de presión. `p95_ms` mide las respuestas correctas. `burst_p95_ms` mide el tiempo hasta la última respuesta de una ráfaga de A. Cada arranque se identifica por el span `konae.function.init`. Las fases se solapan y cada percentil puede corresponder a una petición distinta. Las columnas de fases usan microsegundos. Los 503 por `queue_full` cuentan como rechazos. Cualquier otro estado inesperado detiene la prueba.

En un reinicio de prueba, el Kernel avisó de que faltaba la tabla `installation_app_catalog` al consultar la siguiente ejecución de cron. Las apps sintéticas no tienen cron. Las comprobaciones cubren las peticiones HTTP y sus datos.

Estos resultados describen esta máquina virtual y este patrón de acceso. El orden fijo facilita las expulsiones en cadena. Las sesiones de carga sostenida usan clientes que esperan la respuesta para enviar otra petición. Quedan fuera las llegadas a ritmo fijo, los usuarios autenticados, S3, fallos de procesos, Linux amd64 y servidores físicos.

## Repetir en Docker

Se necesitan Docker con Buildx, Python 3, Git con el commit del fixture y acceso a los registros de dependencias durante la compilación. Desde la raíz del proyecto se puede ejecutar lo siguiente.

```sh
out=$(mktemp -d)
bash spikes/functions-performance/concurrency/docker.sh "$out"
python3 spikes/functions-performance/concurrency/summarize.py "$out/single.json"
```

El [script](docker.sh) construye una imagen de Linux, ejecuta cada perfil sin red externa y guarda los JSON con muestras y hashes, junto con el TSV. Si ya hay binarios Linux compilados, `BENCH_BINARIES` acepta la ruta de un directorio con `base`, `grace`, `recent`, `busy`, `fair`, `konae-functions-runner-wasm` y `konae-functions-prepare`. Cada parche se aplica por separado sobre el mismo código del Kernel.
