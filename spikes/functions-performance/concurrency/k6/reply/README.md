# Coste de procesar la respuesta de una acción

Konae atendió 7175 lecturas/s durante tres minutos, un 4,2 % más que la media de las dos tandas de referencia y un 1,9 % más que la más rápida. Next.js atendió 14.989 lecturas/s. k6 verificó 5.229.409 respuestas entre las cuatro tandas. No hubo errores HTTP, datos incorrectos ni iteraciones omitidas.

## Lecturas sostenidas con seis apps

| Servidor | Segundos | Correctas | Lecturas/s | p50 ms | p95 ms | p99 ms | CPU del servidor | RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Next.js | 180 | 2.698.097 | 14.989 | 0,88 | 4,69 | 8,01 | 5,62 | 1945,5 |
| Konae antes, primera tanda | 90 | 633.949 | 7044 | 2,99 | 5,79 | 8,93 | 5,14 | 175,3 |
| Konae con el cambio | 180 | 1.291.565 | 7175 | 2,91 | 5,82 | 8,91 | 5,13 | 178,9 |
| Konae antes, segunda tanda | 90 | 605.798 | 6731 | 3,12 | 6,26 | 9,19 | 5,14 | 175,8 |

La candidata atendió entre 7020 y 7399 lecturas/s en las seis ventanas de 30 segundos. El p95 fue de 5,78 ms para las lecturas públicas y 5,96 ms para las privadas. El p95 global quedó entre los dos controles. El caudal alcanzó el 47,9 % del de Next.js.

El coste del worker pasó de 437,9 a 415,0 µs de CPU por lectura. El del Kernel pasó de 309,3 a 300,7 µs sin cambios en su código. Las dos referencias difieren entre sí en 313 lecturas/s, así que esta prueba no permite atribuir todo el aumento de caudal al cambio de JavaScript. La [sesión anterior](../entry/README.md) dio 7427 lecturas/s para la misma versión que usamos aquí de referencia.

Con seis CPU al 100 %, cada lectura dispone de 600 µs de CPU para llegar a 10.000 lecturas/s. El coste actual suma 715,7 µs. Faltan 115,7 µs de ahorro con ocupación plena o unos 203 µs si se mantiene la ocupación observada de 5,13 CPU.

## Dónde se gastan los 139 µs

Repetimos la [medición del ciclo del worker](../worker/README.md) con la misma sonda que mide desde el retorno de la acción hasta la entrega del primer bloque al host. En dos tandas de 30 segundos, la media pasó de 143,5 a 129,5 µs de CPU por lectura, un 9,8 % menos. La mediana pasó de 120,1 a 103,1 µs. Obtuvimos 192.960 muestras antes y 187.670 después. La nueva versión dedicó otros 182,8 µs a llegar a la acción y 59,0 µs a liberar la instancia.

Para localizar el ahorro dividimos ese intervalo en doce etapas. Usamos otras tres tandas de 30 segundos con 193.289, 178.007 y 164.990 lecturas. El perfil presupone una acción, una serialización de Hono y un bloque de respuesta. Las marcas usan `Date.now()` para cruzar al host, que registra tiempo de CPU del hilo. k6 exige una muestra completa por lectura correcta. La tabla muestra medias.

| Etapa | Antes, µs | Con el cambio, µs | Antes, segunda tanda, µs |
| --- | ---: | ---: | ---: |
| Pasar la respuesta del host a JavaScript | 18,9 | 21,3 | 22,2 |
| Analizar el JSON de la acción | 11,5 | 12,5 | 12,9 |
| Reanudar el handler hasta serializar | 24,5 | 27,8 | 28,9 |
| Serializar las filas | 8,3 | 9,0 | 9,7 |
| Llegar al constructor de Response en Hono | 8,8 | 9,7 | 10,2 |
| Construir la respuesta hasta asignar las cabeceras | 22,7 | 20,7 | 26,1 |
| Resolver el tipo del cuerpo | 4,0 | 4,2 | 4,6 |
| Codificar el cuerpo | 7,4 | 5,2 | 8,3 |
| Volver del handler | 12,4 | 13,6 | 14,4 |
| Recorrer y validar las cabeceras | 28,0 | 19,2 | 31,9 |
| Obtener el cuerpo en memoria | 6,2 | 6,6 | 6,9 |
| Entregar el primer bloque al host | 7,8 | 7,7 | 9,0 |

Construir y validar las cabeceras costó 50,6 y 58,0 µs en los controles frente a 39,8 µs con el cambio. Las doce etapas sumaron 160,5 y 185,1 µs en los controles y 157,4 µs en la candidata. Las marcas añaden trabajo y los controles variaron incluso en etapas sin cambios. Para estimar el ahorro total usamos la sonda del ciclo, que no introduce marcas dentro del intervalo. Ninguna de las dos sondas intervino en las pruebas de caudal.

## Qué cambia en StarlingMonkey

El adaptador recorre por índice los pares que devuelve `Object.entries` para una cabecera enviada como objeto. Si la app proporciona un iterable, lo consume con `for...of`. Cuando `Headers` contiene un solo nombre y un solo valor, el iterador devuelve un par nuevo sin ordenar las claves ni concatenar los valores. La preparación recorre una cabecera fija antes de cargar la app. Las cabeceras repetidas y las cookies mantienen el recorrido general. El límite sigue siendo de 128 pares y 16 KiB en UTF-8.

El codificador ya devuelve un búfer nuevo para una cadena. El adaptador lo conserva y sigue copiando los bytes que sean propiedad de la app. Si la respuesta cabe en un bloque de 64 KiB, lo envía directamente. Una cadena vacía no genera bloques. El límite total se comprueba antes del primer envío.

Cada petición conserva su propio Store y su propia instancia de Wasmtime. El proceso se reutiliza, pero el snapshot no contiene datos de peticiones anteriores. El Kernel, el runner, la consulta SQL y las comprobaciones de acceso fueron los mismos en las tres tandas de Konae.

## Cómo comparamos

Usamos Docker Linux arm64 sin red externa, Wasmtime 48.0.11, k6 2.4.0, Hono 4.13.19 y Next.js 16.4.6. Fijamos el servidor a las CPU 0 a 5 y k6 a las 6 a 8. Konae usó un Kernel con seis workers, uno por app. Next.js arrancó un proceso por app. Cada app atendió a cuatro clientes que esperaban la respuesta para enviar otra petición. El 80 % de las lecturas eran públicas. El resto rotó entre 48 cuentas de cada app.

Las bases de datos estaban en memoria sobre tmpfs. Preparamos los componentes de ambas versiones antes de medir. Cada tanda arrancó procesos nuevos y tuvo cinco segundos de calentamiento. Comprobamos que la ruta privada de cada app devolvía 401 sin sesión. k6 verificó las 20 filas de cada respuesta, incluidos los valores de la app y de la cuenta.

Medimos Next.js durante tres minutos. Luego ejecutamos la referencia de Konae durante 90 segundos, la candidata durante 180 y la referencia otros 90. Comparamos el caudal con la media de las dos tasas de referencia. Para el coste de CPU dividimos el tiempo de proceso acumulado entre las lecturas correctas. El RSS agregado puede contar páginas compartidas varias veces.

### Pruebas por pares

El supervisor invocó el mismo handler con una acción que devolvía 20 filas fijas, sin HTTP ni SQLite. Comprobamos el estado 200 y el cuerpo completo en cada lectura. Cada variante tuvo un worker con UID 10002 y límite de escritura en archivos de cero bytes. El supervisor usó el UID 10001. Alternamos el orden de los bloques y descartamos dos rondas de calentamiento.

En la primera serie, el prototipo que combinaba cuatro cambios ganó 41 de 42 rondas. Descartamos su atajo para calcular el tamaño de las cabeceras porque no respetaba los pares con iterador propio. En la segunda serie, preparar la iteración y mantener el cálculo exacto de bytes ganó 44 de 45 rondas. Los dos ensayos usaron bloques de 101 lecturas.

Repetimos la comparación con el binario definitivo y 151 lecturas por bloque. La mediana de las medianas pasó de 280,7 a 266,8 µs. La candidata ganó 62 de 64 rondas. La mediana del cambio calculado en cada par fue de −4,5 %. Estos tiempos incluyen la comunicación entre el supervisor y el worker.

El ejemplo `snapshot-size` midió 3.986.676 bytes en los segmentos activos de la referencia y 4.003.625 en la candidata. El cambio añade 16,6 KiB al estado inicial de este componente. La huella del preparador cambió y el hash del motor se mantuvo.

## Repetir las mediciones

Desde la raíz del repositorio, con nueve CPU disponibles para Docker, ejecuta las tandas por separado.

```sh
out=$(mktemp -d)
driver=spikes/functions-performance/concurrency/k6/docker.sh
bash "$driver" "$out/reads" --reads
bash "$driver" "$out/worker" --worker-phases
bash "$driver" "$out/reply" --reply-phases
```

El primer comando mide Next.js y Konae durante tres minutos cada uno. El segundo mide el ciclo del worker. El tercero añade [marcas al preparador y al runner](reply.patch) y usa el [reloj de CPU por hilo](../entry/entry.rs). Cada modo necesita los binarios de su propia imagen. Para repetir la referencia usa el commit `11c5f4ca`. En esta sesión reutilizamos las seis bases ya pobladas y sustituimos solo el preparador entre las tandas de caudal de Konae.

Consulta [las doce etapas de la respuesta](reply.tsv), [el ciclo del worker](cycle.tsv), [las series por pares](paired.tsv), [los resultados HTTP](results.tsv), [los datos por app, acceso e intervalo](details.tsv), [el coste de CPU](cpu.tsv) y [las muestras de Usage](usage.tsv).
