# Reparto de workers entre apps en Linux

Con seis apps y ocho workers el nuevo reparto redujo los arranques de 5.571 a 2. Con ocho apps y el mismo límite los redujo de 11.873 a 10, pero el caudal cayó un 19 %. Para esa carga, diez workers recuperaron el caudal a cambio de 55 MiB adicionales de RSS y más CPU.

Dos peticiones de una misma app podían retirar dos procesos ajenos antes de que la primera publicase su reserva. El [Kernel](../../../kernel-rs/kernel/src/functions/runtime.rs) ahora registra la reserva mientras mantiene el bloqueo del pool. Suelta el bloqueo antes de cerrar el proceso anterior. Mantiene el permiso de capacidad hasta que termina el cierre, incluso si el cliente cancela la petición. El nuevo worker arranca con el código de su propia app.

Cuando hay capacidad libre, la petición puede usarla de inmediato. Con el pool lleno, el Kernel distingue dos casos.

- Si falta un worker compatible, prefiere retirar uno de una app con varios. Si esos workers están ocupados, concede hasta 5 ms para que se libere alguno antes de retirar el último de otra app. Si la propia app ha alcanzado su límite, solo puede sustituir un proceso suyo.
- Si ya hay un worker compatible ocupado, la app reutiliza el primero que quede libre. Para crecer a costa de otra app, el proceso ajeno debe llevar al menos 250 ms sin uso. El plazo original de la petición sigue vigente.

Elegí 5 ms por el coste de inicialización observado, y 250 ms para cubrir los ciclos de 100 y 160 ms de esta prueba. Son parámetros del experimento. La [ventana anterior de 12 ms](soak.md) caducaba bajo demanda continua.

## Carga sostenida

Docker sobre Linux arm64, nueve CPU virtuales, Rust 1.91.1 en release y Wasm de producción. Cada tanda duró 180 segundos tras el calentamiento. Dos workers como máximo por app y ocho admisiones por app. El Kernel usó UID 10001 y los workers UID 10002. Cada app tenía su propio SQLite en WAL con 12.544 filas. El cliente comprobó las 20 filas de cada respuesta y el identificador de la app.

A y B mantuvieron cuatro clientes cada una. C y D recibieron cuatro peticiones cada 160 ms, con 80 ms de desfase. Las demás recibieron una cada 100 ms con 25 ms de desfase. El caudal de A y B depende del tiempo de respuesta. En los otros grupos el cliente mantuvo el ritmo de envío.

| Apps | Workers | Política | GET/s | p95, ms | p99, ms | Arranques en frío | 503 | RSS de workers, MiB |
| ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 6 | 8 | Control | 1.967 | 10,74 | 21,16 | 5.571 | 2 | 220,7 |
| 6 | 8 | Reparto | 2.399 | 5,70 | 8,64 | 2 | 0 | 221,0 |
| 8 | 8 | Control | 2.054 | 9,84 | 17,49 | 11.873 | 14 | 220,4 |
| 8 | 8 | Reparto | 1.660 | 8,74 | 17,31 | 10 | 0 | 220,9 |
| 8 | 10 | Reparto | 2.489 | 5,47 | 8,43 | 2 | 0 | 276,2 |

| Apps y workers | Política | A y B, GET/s | A y B p95, ms | Ráfagas p95, ms | Periódicas p95, ms | Arranques en periódicas |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 6 y 8 | Control | 1.897 | 8,73 | 38,11 | 21,19 | 1.033 de 3.600 |
| 6 y 8 | Reparto | 2.329 | 5,45 | 11,71 | 5,04 | 0 de 3.600 |
| 8 y 8 | Control | 1.964 | 7,69 | 28,88 | 21,46 | 7.193 de 7.200 |
| 8 y 8 | Reparto | 1.570 | 8,63 | 13,81 | 6,75 | 4 de 7.200 |
| 8 y 10 | Reparto | 2.399 | 5,22 | 11,44 | 4,76 | 0 de 7.200 |

**Con ocho apps y ocho workers el nuevo reparto sacrifica un 19 % del caudal total.** Cuando las ocho conservan su proceso, A y B tienen uno cada una. Con seis apps pueden usar dos cada una. Si se espera el patrón de ocho apps de esta prueba y hay margen de CPU y memoria, probaría `KONAE_FUNCTIONS_INSTANCES=10` con `KONAE_FUNCTIONS_APP_SLOTS=2`. El valor predeterminado sigue siendo ocho. No medí el control con diez.

La suma mediana del RSS de los workers subió 55,3 MiB al pasar de ocho a diez con el nuevo reparto. Puede contar páginas compartidas varias veces. El contenedor completo, incluido el cliente, pasó de consumir el equivalente de 3,01 a 5,17 núcleos. Cada dos segundos conté los procesos hijos con el UID de los workers. Al terminar comprobé también su GID. Ninguna muestra superó el límite. El [resumen de recursos](resources.tsv) separa el RSS del Kernel.

El cliente validó 1.902.363 respuestas correctas y registró 16 rechazos `queue_full`. Los 1.902.379 registros de Usage coinciden con los intentos por app en las cinco tandas. Los percentiles miden éxitos. Los arranques cuentan procesos tras el calentamiento. Cada configuración se ejecutó una vez, en orden reparto de seis, control de seis, control de ocho, reparto de ocho y reparto de ocho con diez workers. La máquina compartida tuvo carga variable. La preparación del componente Rust de fn0 coincidió con parte del primer minuto del reparto de ocho. El [desglose por minuto](fair.tsv) permite ver esa variación. El control de ocho pasó de 2.221 a 1.505 GET/s en A y B entre el primer minuto y el tercero. El efecto más estable es la reducción de arranques en las vecinas.

El Kernel emitió avisos al consultar el próximo cron en las apps sintéticas. Estas apps no tienen tareas programadas. Las pruebas de carga cubren el tráfico HTTP.
## Konae y Next.js en la misma app

El [fixture de referencia](https://github.com/danibram/konae/tree/a72833edb0f769dd1946e7cf0af97038896f532d/spikes/functions-next) usa Hono 4.13.13, SQLite en WAL, 48 cuentas sintéticas y los mismos datos iniciales. Next.js 16.4.6 en producción sobre Node 26 conserva las sentencias preparadas en el proceso. Konae pasa por el Kernel, el worker Wasm y las Actions. El cliente alternó el orden de los servidores en cada caso y ronda. El caudal es la mediana de cinco rondas. El p95 agrupa las respuestas correctas de las cinco. Cada fila de lectura o escritura incluye 720 respuestas por servidor.

| Operación | Clientes | Konae, ops/s | Next.js, ops/s | Konae p95, ms | Next.js p95, ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Leer 20 filas públicas | 1 | 944 | 2.572 | 1,74 | 1,43 |
| Leer 20 filas públicas | 8 | 2.062 | 3.198 | 4,49 | 4,96 |
| Leer 20 filas con sesión | 8 | 2.091 | 3.329 | 4,49 | 4,12 |
| Escribir sin sesión | 8 | 973 | 1.278 | 9,26 | 17,14 |
| Escribir con sesión | 8 | 975 | 903 | 26,64 | 16,71 |
| Leer 20 filas públicas | 24 | 2.763 | 3.377 | 12,75 | 21,10 |
| Leer 20 filas con sesión | 24 | 2.805 | 3.959 | 10,58 | 16,38 |
| Escribir sin sesión | 24 | 1.558 | 475 | 21,76 | 71,40 |
| Escribir con sesión | 24 | 1.541 | 518 | 23,03 | 72,85 |

Las filas de 24 clientes usan cuatro workers y 32 admisiones por app. Las demás usan dos y ocho. En las cinco rondas con 24 clientes, Konae completó entre 1.345 y 1.621 escrituras autenticadas por segundo y Next.js entre 436 y 641. El ensayo cambia simultáneamente clientes, workers y admisiones. No permite atribuir la diferencia a un ajuste concreto ni al planificador multiapp.

Las Functions de la tabla comparten un componente con puntos de entrada distintos. Repetí el perfil de 1 y 8 clientes con cuatro componentes. El tiempo desde el inicio del Kernel hasta que respondió al control de salud pasó de 9,89 a 29,00 segundos, y la caché nativa de 28,25 a 112,84 MiB. Es una observación por diseño. En las dos tandas también cambió el caudal de Next.js. Compartir un componente reduce el trabajo de preparación en esta app. No juntaría código con permisos distintos para ahorrar tiempo.

El cliente validó las respuestas, las denegaciones sin sesión y los reintentos de escritura. Cada servidor guardó 2.893 filas nuevas y 361 archivos por diseño, y otras 1.453 filas en el perfil de 24 clientes. La verificación comparó identificadores, propietarios, valores, tamaños y SHA-256. No hubo rechazos por saturación. El [desglose](paired.tsv) incluye lecturas triples, cargas de archivos de hasta 2 MiB y el coste de recibir bytes sin almacenarlos.

## Spin y fn0 frente a Next.js

En una segunda prueba el mismo cliente de Node consultó cada servidor por separado en Linux. Reutilizó conexiones HTTP/1.1 y comprobó cada respuesta. Para la lectura pública, [Spin 4.3.1](https://spinframework.dev/v4/javascript-components), Konae y Next.js ejecutaron el mismo handler Hono contra una copia de las mismas filas. Para los POST calcularon el SHA-256 del cuerpo y devolvieron su tamaño y hash. Estas peticiones públicas excluyen almacenamiento de archivos y autenticación.

| Ocho clientes | Lecturas/s | 16 KiB, POST/s | 512 KiB, POST/s | p95 de lectura, ms | p95 de 512 KiB, ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Next.js | 3.632 | 3.851 | 1.449 | 5,48 | 19,41 |
| Konae | 2.043 | 1.714 | 636 | 4,82 | 16,91 |
| Spin | 1.678 | 2.818 | 361 | 6,15 | 51,71 |

Cada cifra de caudal cuenta operaciones por segundo. El [TSV](public.tsv) incluye cinco rondas con uno y ocho clientes, con 720 muestras por caso para las lecturas y los cuerpos de 16 KiB, y 160 para los de 512 KiB. Las rondas de esta tabla siguieron un orden fijo. Para comparar Konae con Next.js doy más peso a la tanda por parejas.

El [servidor local de fn0 0.1.24](https://github.com/NamseEnt/fn0/blob/release/fn0-cli-v0.1.24/fn0/cli/src/commands/local.rs) rechazó el componente Hono que generó su plantilla. Importaba `wasi:http/types@0.2.6` y el [enlazador](https://github.com/NamseEnt/fn0/blob/release/fn0-cli-v0.1.24/fn0/fn0/src/execute.rs) esperaba la interfaz P3. Probé el mismo contrato de SHA-256 en Rust con WASI HTTP 0.3. A ocho clientes completó 189 y 173 peticiones por segundo para 16 y 512 KiB. Con una conexión nueva por petición pasó a 6.036 y 622. El p95 de 16 KiB cayó de 44,08 a 2,29 ms. El cambio de transporte alteró el resultado y la comparación usa otro lenguaje. No extrapolaría estas cifras al servicio desplegado de fn0.

[Ilúvatar](https://github.com/COS-IN/iluvatar-faas#try-it-out) registra contenedores y los invoca mediante su propia interfaz. Su instalación de referencia arranca un worker con privilegios y depende de containerd. Revisé [cómo estima el coste de esperar y arrancar](https://github.com/COS-IN/iluvatar-faas/blob/34e7f39c631274e91d6773470b021c76a3aaa0bf/src/Il%C3%BAvatar/iluvatar_worker_library/src/services/invocation/cpu_q_invoke.rs#L380-L429). No ejecuté ese servicio ni le asigné una cifra HTTP.

## Qué aplicar

- De Ilúvatar tomé la distinción entre esperar y pagar un arranque. En el Kernel la espera de 5 ms solo se aplica al competir por el último worker ajeno. No hay un modelo de costes por app.
- El [pool de fn0](https://github.com/NamseEnt/fn0/blob/ef59f7b0528b8777dc5f53018a468c1fadbd6048/fn0/worker/src/worker_pool.rs#L93-L220) separa la admisión por proyecto y la ejecución. En Konae la reserva visible durante el cierre evita perder afinidad bajo presión y conserva la admisión limitada.
- [Spin](https://spinframework.dev/v4/http-trigger) permite separar la reutilización de recursos del ciclo de vida de la petición. Mantengo el proceso preparado y una instancia limpia por invocación. Compartir estado JavaScript entre peticiones rompería el aislamiento.
- Next.js sigue por delante en caudal de lectura. Para la siguiente prueba mediría por separado el coste de serializar las 20 filas y el tiempo de ejecutar la Action. Reutilizar resultados entre usuarios alteraría el control de acceso.

## Repetir la prueba multiapp

Se necesitan Docker Buildx, Git con el commit del fixture y Python 3. El [script](docker.sh) revierte el [cambio del planificador](fair.patch) en la imagen de compilación para generar el control. Después compila cada variante por separado. El contenedor de carga se ejecuta sin red externa.

```sh
out=$(mktemp -d)
SOAK_SECONDS=180 bash spikes/functions-performance/concurrency/docker.sh "$out/eight"
SOAK_SECONDS=180 SOAK_INSTANCES=10 bash spikes/functions-performance/concurrency/docker.sh "$out/ten"
```

Para repetir la prueba anterior de 12 ms, usa `SOAK_POLICY=busy` junto a `SOAK_SECONDS=180`. El archivo de resultados incluye además los clientes, los adaptadores y los archivos de bloqueo de la comparación HTTP.

## Verificación en Linux

Pasaron 149 pruebas. El Kernel completó 106 pruebas ordinarias de Functions y diez más con procesos reales, incluida la exportación e importación con la identidad de la app. El runner Wasm pasó 33 pruebas de aislamiento y contrato. El control de carga usó la política de producción. Las pruebas funcionales con procesos reales usaron la política de desarrollo y el seguimiento de memoria por sondeo.

Dos pruebas de sustitución comprobaron que el proceso anterior había terminado y que cancelar una reserva durante el cierre no liberaba su permiso de capacidad antes de tiempo. También se comprobó que otra app respondía durante una subida lenta y que una petición sin longitud declarada podía enviar 100.000.000 bytes y recibía 413 al exceder el límite.

Quedaron fuera el caso del ejecutable antiguo IPC v1, dos sondas opcionales de latencia y RSS del runner y la ejecución con una jerarquía de cgroups delegada. El contrato web compartido se ejecutó en Wasm. Esta tanda no incluyó Deno.
