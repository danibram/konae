# El planificador de 12 ms con tráfico sostenido en Linux

**Mantendría el planificador actual.** La ventana de 12 ms redujo los arranques cuando una sola app enviaba ráfagas sobre un conjunto de vecinas inactivas. Con dos apps ocupadas a la vez y otras dos enviando ráfagas, esa ventaja desapareció.

El cliente validó 1.019.125 respuestas correctas. Hubo 58 errores. Uso los 1.019.183 registros de Usage de las tres tandas completas. En los arranques de las apps sintéticas aparecieron avisos de cron por la tabla `installation_app_catalog`. Las apps de la prueba no tienen tareas programadas.

## Seis apps durante tres minutos por versión

| Tráfico | Planificador | GET correctos/s | p95, ms | p99, ms | Arranques en frío | Errores |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Continuo, A y B | Actual | 2.324 | 6,08 | 8,85 | 0 de 418.388 | 0 |
| Continuo, A y B | 12 ms | 1.957 | 7,69 | 12,25 | 2 de 352.237 | 0 |
| Ráfagas, C y D | Actual | 50 | 20,21 | 31,48 | 4.498 de 9.000 | 0 |
| Ráfagas, C y D | 12 ms | 50 | 27,46 | 45,90 | 4.498 de 9.000 | 0 |
| Periódico, E y F | Actual | 20 | 11,79 | 18,43 | 962 de 3.600 | 0 |
| Periódico, E y F | 12 ms | 20 | 16,77 | 26,87 | 1.009 de 3.600 | 0 |
| Total | Actual | 2.394 | 7,05 | 13,00 | 5.460 de 430.988 | 0 |
| Total | 12 ms | 2.027 | 9,35 | 17,15 | 5.509 de 364.837 | 0 |

El control y el parche repartieron las lecturas entre A y B con menos del 1 % de diferencia. El problema aparece en las demás apps. C y D recibieron las mismas 9.000 peticiones en ambas tandas y tuvieron exactamente los mismos arranques. En E y F la proporción de arranques pasó del 26,7 % al 28,0 %.

El caudal total medido cayó un 15,3 % y el p95 de las ráfagas subió un 35,9 %. No atribuiría toda esa diferencia al parche. La mediana de inicialización de los procesos de C y D también cambió, de 4,62 a 5,45 ms. El entorno varió durante las mediciones. La suma mediana del RSS de los workers fue de 220,7 MiB en ambas tandas.

| Minuto | GET/s actual | GET/s 12 ms | p95 de ráfagas actual, ms | p95 de ráfagas 12 ms, ms |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 2.284 | 2.082 | 21,45 | 21,90 |
| 2 | 2.584 | 2.243 | 15,92 | 22,82 |
| 3 | 2.315 | 1.755 | 22,41 | 35,09 |

El peor minuto del parche fue el tercero. Tanto el control como el parche completaron más lecturas en el segundo minuto que en el primero. La serie no permite concluir que el rendimiento decaiga de forma progresiva.

## Ocho apps con el parche durante tres minutos

Al añadir G y H, las cuatro apps de tráfico periódico sufrieron un arranque en el 99,67 % de sus peticiones. A y B solo lo sufrieron en el 0,37 %. El p95 global de 20,51 ms oculta la espera de las apps que reciben menos tráfico.

| Tráfico | GET correctos/s | p95, ms | p99, ms | Arranques | 503 | 504 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Continuo, A y B | 1.151 | 14,20 | 31,25 | 760 de 207.158 | 0 | 0 |
| Ráfagas, C y D | 49,68 | 91,55 | 230,41 | 4.659 de 9.000 | 52 | 5 |
| Periódico, E a H | 39,99 | 73,78 | 189,00 | 7.176 de 7.200 | 1 | 0 |
| Total | 1.241 | 20,51 | 57,59 | 12.595 de 223.358 | 53 | 5 |

Los 503 indican `queue_full` y los 504 corresponden a `deadline_exceeded`. El primer minuto terminó sin errores. Hubo 52 en el segundo y 6 en el tercero. De los 58 errores, 47 correspondieron a solicitudes enviadas entre los segundos 104 y 106, cuando consulté el progreso mediante `docker exec`. Los datos no permiten separar el coste de esa consulta de la contención del Kernel. En esas apps con ráfagas el retraso p99 del propio cliente fue de 9,59 ms.

### Por qué falta el control de ocho apps

Durante la tanda de control de ocho apps, la máquina que aloja Docker se saturó. Entre los segundos 50 y 60 el generador solo pudo iniciar siete peticiones y llegó a enviar trabajo con casi 15 segundos de retraso. El muestreo siguió activo a los 225 segundos pese a que la carga programada duraba 180. Detuve el contenedor. No usé sus datos en los cálculos. La saturación persistió con los contenedores de prueba parados e impidió repetir esas dos tandas en condiciones comparables.

Las cifras de ocho apps describen lo que ocurrió con el parche. Sin un control válido, no sabemos qué proporción de las esperas, los arranques y los errores habría ocurrido con el planificador actual. Las comparaciones directas entre versiones corresponden a seis apps.

## Por qué los 12 ms apenas protegen a las apps con ráfagas

En la [prueba anterior](README.md#qué-ocurrió-al-llenar-los-ocho-huecos), una app pedía más capacidad mientras las vecinas estaban inactivas. Aquí A y B mantienen cuatro clientes cada una. Si ambas conservan dos workers, quedan cuatro para las demás. Con seis apps es posible guardar un worker por vecina. Con ocho harían falta diez workers para guardar uno por vecina sin reducir el uso de A y B.

El [parche](busy.patch) usa el tiempo desde la primera admisión de cada periodo de actividad. La ventana caduca a los 12 ms aunque sigan llegando peticiones. Solo retrasa una expulsión si la app solicitante tiene un worker compatible ocupado y el pool global está lleno. Una app sin proceso compatible puede pedir el primero de inmediato. Si hay un hueco libre, el Kernel también lo usa de inmediato.

Con seis apps, C y D enviaron 2.250 ráfagas de cuatro lecturas. Comprobé que en cada app terminaba una ráfaga antes de empezar la siguiente y que los registros de Usage estaban completos. Tanto en el control como en el parche, **2.249 ráfagas arrancaron dos workers cada una**. Con el parche, en 2.214 de esas ráfagas ambas peticiones frías tuvieron una espera de cola inferior a 12 ms. La [medida de cola](../../../kernel-rs/kernel/src/functions/http.rs#L980) llega hasta el comienzo de la ejecución y excluye la inicialización del proceso. Cada petición tiene su propio reloj. La métrica no informa de si el planificador activó la espera.

Una explicación compatible con estos datos está en [la reserva](../../../kernel-rs/kernel/src/functions/runtime.rs#L358). Cuando una app no tiene worker y el pool está lleno, una petición retira un proceso inactivo y espera fuera del bloqueo antes de volver a buscar. Otra petición de la misma ráfaga puede entrar durante ese intervalo, encontrar que la app sigue sin worker y retirar otro proceso. El contador de arranques no registra qué solicitud decidió cada retirada. Haría falta instrumentar esa decisión para confirmarlo.

### Qué probaría después

1. Registrar cuántas reservas de la misma versión están en curso, cuántas veces actúa la espera de 12 ms y cuántas retiradas acaban sin que se cree un proceso nuevo.
2. Coordinar la primera reserva por Deployment, versión y digest cuando el pool está lleno. Mientras una petición consigue el primer proceso, las demás podrían esperar la misma señal hasta el plazo original. Una cancelación debe liberar la reserva y despertar a las demás.
3. Medir por separado la decisión de retirar el último worker de una app cuando otra conserva dos. Con ocho apps, proteger a todas exige repartir la capacidad de otra forma o aumentar el número de procesos. Compararía la latencia de las apps ligeras y el caudal de A y B juntos antes de cambiar el valor por defecto.

## Cómo se midió

El 14 de diciembre de 2026 medí tres tandas completas de 180 segundos. Cada tanda arrancó en su propio contenedor con red externa desactivada. Primero probé seis apps con el control y después con el parche. Con ocho apps completé la tanda del parche. Los nueve minutos medidos excluyen la preparación de las apps, una consulta de comprobación por app, cinco segundos de calentamiento y tres segundos para vaciar la cola de Usage. Las peticiones que seguían en curso al cumplir los 180 segundos pudieron terminar.

| Apps | Tráfico en cada app | Qué mide |
| --- | --- | --- |
| A y B | Cuatro clientes por app. Cada uno envía otro GET en cuanto recibe una respuesta | Caudal y reparto de capacidad entre las dos apps con demanda sostenida |
| C y D | Cuatro GET cada 160 ms, con 80 ms de desfase entre apps | Qué pasa cuando una app pide un segundo worker durante una ráfaga corta |
| E y F | Un GET cada 100 ms por app | Latencia de una app con poco tráfico mientras las demás trabajan |
| G y H | Mismo patrón que E y F. Solo participan en la prueba de ocho apps | Coste de superar el número de workers disponibles |

El cliente programa las peticiones de C a H a ritmo fijo aunque las anteriores sigan en curso. Cada app de ráfagas recibe 4.500 peticiones y cada app ligera 1.800. Las apps ligeras empiezan con 25 ms de separación entre ellas. A y B operan en bucle cerrado, así que las dos variantes pueden recibir distinto número de peticiones. El caudal muestra respuestas correctas por segundo. El p95 y el p99 miden desde el envío hasta que el cliente lee el último byte de cada respuesta correcta. El [TSV](soak.tsv) separa los errores y el retraso del generador respecto al envío programado. La columna `minute` agrupa por momento de envío.

Las apps usan la misma Function Hono y bases SQLite independientes en WAL con 12.544 filas por app. El cliente compara las 20 filas de cada respuesta con valores distintos por app. Usa 1.024 direcciones sintéticas rotatorias por app para que la cuota por dirección no limite las lecturas. El cliente no reintenta los errores.

### Entorno y comprobaciones

Docker ejecutó Linux 7.0.14-linuxkit arm64 con nueve CPU y 7,75 GiB. Node 26, el Kernel, los workers Wasm y SQLite compartieron el contenedor. Usé ocho workers globales, dos por Deployment, ocho admisiones por Deployment y 64 globales. El Kernel usó el UID 10001 y comprobé el UID y GID 10002 de los workers vivos al final de cada tanda. La política Wasm fue la de producción con `KONAE_FUNCTIONS_DEVELOPMENT=0`. No activé las trazas de prueba.

Compilé en Docker con Rust 1.91.1 en release sobre una copia de la versión local basada en `2d89a12d` con cambios sin confirmar. El control, el runner y el preparador tienen los mismos hashes que en la [prueba corta](README.md). El binario del planificador recompilado tiene otro hash. Verifiqué que el [parche](busy.patch) coincide byte a byte con el anterior y que el archivo compilado coincide con aplicarlo al control. Los JSON incluyen los hashes de los binarios.

El banco de pruebas lee [function_latency](../../../kernel-rs/kernel/src/usage/function_latency.rs#L77) de cada app cada dos segundos. Guarda solo las entradas nuevas según su identificador, porque la tabla conserva hasta 10.000 muestras. El campo `cold` indica que el Kernel tuvo que iniciar un worker para esa invocación. No identifica qué app provocó una expulsión. Los datos de Usage y del cliente se comparan por app, sin asociar una fila SQL a una petición concreta. La CPU incluye todos los procesos del contenedor. La suma de RSS de los workers puede contar varias veces las páginas compartidas.

Cada cifra corresponde a una tanda. La cantidad de peticiones permite observar la distribución dentro de cada tanda. La variación entre ejecuciones requiere más repeticiones. La prueba cubre lecturas públicas, con un único tipo de función, sin escrituras, servicios remotos ni tráfico autenticado.

## Repetir la prueba

Desde la raíz del proyecto, con Docker Buildx y acceso al commit del [fixture](https://github.com/danibram/konae/tree/a72833edb0f769dd1946e7cf0af97038896f532d/spikes/functions-next), se puede ejecutar lo siguiente.

```sh
out=$(mktemp -d)
SOAK_SECONDS=180 SOAK_POLICY=busy bash spikes/functions-performance/concurrency/docker.sh "$out"
```

Para las mediciones usé `BENCH_BINARIES` con una carpeta de binarios Linux compilados en Docker que contenía `base`, `busy`, `konae-functions-prepare` y `konae-functions-runner-wasm`. La compilación desde cero del Dockerfile queda sin verificar. Para recalcular el TSV a partir de la carpeta de muestras se puede usar `python3 spikes/functions-performance/concurrency/soak_report.py "$out"`.

En el archivo descargable, `samples/` contiene las tres series completas. Para regenerar la tabla a partir de esas muestras, usa `python3 spikes/functions-performance/concurrency/soak_report.py samples base6 busy6 busy8`. El comando Docker programa las cuatro series, incluido el control de ocho apps.
