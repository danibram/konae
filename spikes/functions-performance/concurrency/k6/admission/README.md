# Cuánto baja la espera al acortar la cola de cada app

Con dos workers por app, admitir cuatro solicitudes en vez de ocho redujo la mediana de cola de 3,98 a 0,97 ms y el p95 de cola de 8,16 a 3,04 ms. El p95 HTTP de las lecturas correctas bajó de 29,57 a 24,11 ms. Son medias de dos pasadas de 30 segundos por configuración. El caudal mejoró en una y empeoró en la otra. Konae no sostuvo las 12.000 lecturas/s.

## Dos pasadas a 12.000 llegadas/s

El límite de admisión incluye las peticiones en ejecución. Con dos workers y ocho admisiones, hasta seis peticiones más pueden ocupar plazas dentro de la app. Con cuatro, quedan dos. La petición que encuentra el cupo completo recibe HTTP 503. Reducir el límite acorta la espera de quienes entran y puede dejar fuera más lecturas durante una ráfaga.

| Admitidas por app y pasada | Correctas/s | Cola mediana, ms | Cola p95, ms | HTTP p95, ms | HTTP 503 | Rechazos, % | Sin iniciar |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 8 · A | 7.554,1 | 4,26 | 9,03 | 26,12 | 132.583 | 36,90 | 741 |
| Next.js | 11.747,9 | n/d | n/d | 37,51 | 0 | 0,00 | 7.551 |
| 4 · A | 7.123,6 | 0,95 | 3,05 | 25,17 | 143.816 | 40,22 | 2.427 |
| 4 · B | 7.356,5 | 0,98 | 3,04 | 23,04 | 138.021 | 38,46 | 1.162 |
| 8 · B | 6.588,8 | 3,70 | 7,29 | 33,02 | 150.332 | 43,19 | 11.909 |

La tabla sigue el orden de ejecución. k6 reservó 96 usuarios virtuales por app y programó 2.000 lecturas/s por app. Las iteraciones sin iniciar nunca llegaron al servidor. Calculamos los rechazos sobre las peticiones recibidas. El p95 HTTP incluye todas las lecturas correctas del bloque. El cliente mide hasta recibir el cuerpo completo.

Usage mide la cola desde que entra la petición en la Function HTTP hasta que el Kernel verifica el bundle. Incluye la autenticación, el permiso de ejecución y la espera hasta que Tokio inicia el trabajo bloqueante. Para cada app separamos los resultados de sus últimas 5.000 muestras. La tabla muestra la mediana entre apps de sus medianas y de sus p95 de cola para lecturas correctas. Estos percentiles no se pueden restar de los de k6 para obtener el coste de otra fase.

La [medición anterior](../guest/README.md) dio entre 1,93 y 2,41 ms de cola según la app. Con la misma base, en esta sesión las esperas fueron mayores. El equipo físico era compartido. La referencia de ocho admisiones varió de 7.554 a 6.589 lecturas/s. En la primera pareja, acortar la cola perdió 430 lecturas/s y subió el porcentaje de rechazos en 3,32 puntos. En la segunda ganó 768 lecturas/s y bajó los rechazos en 4,73 puntos.

### Cuánta CPU queda para el guest

A 12.000 lecturas/s, seis CPU permiten gastar 500 µs por lectura a plena ocupación. En las dos tandas con cuatro admisiones, los workers consumieron 501 µs de media por lectura correcta y el Kernel 259 µs. A tasa fija, esos costes incluyen el trabajo de atender los rechazos. La ejecución que mide Usage es tiempo transcurrido y no se suma a la CPU.

## Qué otras configuraciones probamos

Antes de las tandas largas probamos bloques de nueve y diez segundos. Los [resultados](overview.tsv) incluyen la CPU, la espera de los hilos en Linux y la memoria. El [desglose por app](apps.tsv) separa las tasas, los recuentos de Usage y la espera. Los primeros barridos guardaron la mediana de cola. Incorporamos su p95 antes de las tandas de 30 segundos.

- Con doce workers, admitir tres solicitudes por app bajó la cola a 0,40 ms. La proporción de rechazos aumentó frente a cuatro admisiones en ese barrido.
- Con ocho y nueve workers, la app más rápida completó un 59 % y un 70 % más lecturas que la más lenta. Algunas apps conservaron dos workers mientras otras solo tuvieron uno.
- Con seis workers, tres admisiones por app y dos hilos de Tokio, fijar un worker por CPU redujo la diferencia entre apps del 31 % al 1,5 %. El p95 HTTP fue de 15,53 ms sin afinidad y 15,77 ms con ella. El ensayo corto no mide cuánto costaría perder el segundo worker ante un reparto desigual.
- Con doce workers y cuatro admisiones, un hilo de Tokio dio 6.699 lecturas/s y dos dieron 7.487. Limitar a veinte las admisiones globales y a seis las de cada app dio 7.413 lecturas/s con dos hilos. Ninguna de estas variantes alcanzó el objetivo.

## Carga con 24 clientes

Cada app recibió cuatro clientes que esperaban la respuesta antes de pedir la siguiente lectura. Los tres bloques de 30 segundos terminaron sin errores.

| Servicio | Correctas/s | Cola mediana, ms | Cola p95, ms | HTTP p95, ms | CPU Kernel, µs | CPU workers, µs | RSS, MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Konae, cuatro admisiones | 8.922,8 | 0,70 | 2,37 | 5,02 | 186,39 | 442,74 | 294,7 |
| Konae, ocho admisiones | 8.851,4 | 0,75 | 2,37 | 4,99 | 187,26 | 443,99 | 292,3 |
| Next.js | 15.568,0 | n/d | n/d | 4,51 | n/d | n/d | 1.933,9 |

Con cuatro clientes por app, la carga no necesita las plazas quinta a octava. El p95 de cola fue el mismo al redondear a centésimas de milisegundo. Sin rechazos, el Kernel y los workers consumieron 629,13 µs por lectura con cuatro admisiones. Para alcanzar el objetivo con seis CPU haría falta ahorrar al menos 129,13 µs por lectura frente a esa pasada, incluso si se pudieran ocupar las seis por completo.

## Dos apps con tráfico continuo y cuatro con tráfico ligero

Repetimos cuatro bloques de 12 segundos. En las dos apps con tráfico continuo, cuatro clientes por app pidieron otra lectura tras cada respuesta. Para las demás, k6 programó 100 lecturas/s por app. No hubo rechazos ni iteraciones omitidas.

| Límite por app | Dos apps continuas, lecturas/s | Cuatro ligeras, lecturas/s | Intervalo de p95 HTTP entre las ligeras, ms |
| --- | ---: | ---: | ---: |
| 8 | 6.170,8 | 400,2 | 3,64 a 3,81 |
| 4 | 7.141,1 | 400,2 | 1,90 a 2,23 |
| 4 | 7.237,4 | 400,2 | 2,11 a 2,22 |
| 8 | 7.507,7 | 400,1 | 1,87 a 2,01 |

La carga ligera mantuvo el caudal solicitado. La tasa de las dos apps con tráfico continuo aumentó en cada bloque aunque el límite volvió a ocho. No atribuimos ese crecimiento al cambio de admisión. Los cuatro clientes por app tampoco permiten evaluar ráfagas de más de cuatro solicitudes simultáneas en una sola app.

## Reproducción y aislamiento

Docker Linux arm64 aisló la red y asignó las CPU 0 a 5 al servicio y 6 a 8 a k6 2.4.0. El Kernel usó mimalloc. Next.js 16.4.6 arrancó seis procesos de Node 26. Cada app tenía SQLite y 48 cuentas. Una de cada cinco lecturas usó sesión. El cliente comparó todo el cuerpo de cada respuesta HTTP 200 con las 20 filas esperadas para la app y el usuario. Antes del calentamiento, el banco comprobó que la ruta de miembro sin sesión devolvía 401 en cada app.

Usamos los ejecutables de `b41e718b`. Al recompilar el Kernel en Docker, el binario conservó el mismo SHA-256. Las variantes mantuvieron la separación de UID entre Kernel y workers, los permisos del actor y el Store y la instancia de Wasmtime nuevos por petición. Comparamos los PID de los workers al inicio, durante la carga y al final. Verificamos el incremento de Usage de cada app contra la suma de correctas y rechazos que k6 envió. Las iteraciones omitidas quedan fuera de esa cuenta.

Ejecuta los dos límites en ambos órdenes. La [guía del banco](../README.md) explica cómo usar los mismos ejecutables y el mismo asignador. El comando guarda las métricas aunque k6 incumpla los umbrales de errores y de iteraciones omitidas. Revisa cada resultado antes de atribuir un fallo a saturación.

```sh
for limit in 8 4 4 8; do
  BENCH_USAGE_BARRIER=1 bash spikes/functions-performance/concurrency/k6/docker.sh \
    "$(mktemp -d)" --target-rps 12000 --target-slots 2 --target-instances 12 \
    --target-admissions "$limit"
done
```

El comando ejecuta Next.js antes de cada variante. En este ensayo medimos Next.js una vez a tasa fija y otra con 24 clientes. Para probar cuatro admisiones en una instalación de ensayo con dos workers por app, configura `KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION=4`. Compara el p95 de las respuestas correctas, el porcentaje de 503 y las iteraciones omitidas con la carga de esa instalación. Conservamos el límite predeterminado de ocho.

## Verificación

En 28 bloques, k6 validó 3.700.654 respuestas correctas, 2.881.115 de Konae. No detectó filas de otra app ni de otro usuario. Los demás resultados HTTP fueron rechazos 503. Los PID de cada grupo se mantuvieron estables en las muestras y Usage contó todas las solicitudes recibidas.

Pasaron siete pruebas del banco de k6, 56 del Kernel y cuatro con procesos reales. Las cuatro comprueban la cancelación durante la sustitución, el cambio de versión, la separación entre deployments y la reutilización tras un error. No ejecutamos la prueba del protocolo IPC v1 porque requiere el runner histórico.
