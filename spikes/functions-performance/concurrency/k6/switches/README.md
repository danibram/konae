# Cuánta CPU cuesta despertar al worker

Con seis CPU, sostener 12.000 lecturas/s deja 500 µs de CPU por lectura si se ocupan las seis por completo. En el [ensayo de admisión](../admission/README.md), con cuatro clientes y cuatro admisiones por app, medimos 629,13 µs sin rechazos. Los 129,13 µs son la diferencia con ese presupuesto. Esa medición no atribuía la diferencia a los cambios de contexto.

El supervisor gastó 51,15 µs de CPU por lectura en los cuatro mensajes con el worker, incluidas las conversiones y las esperas. Fijar ambos extremos en la misma CPU abarató el intercambio en una prueba con dos procesos. Con seis apps y doce workers, las pruebas HTTP no demostraron un ahorro reproducible de 129 µs ni alcanzaron las 12.000 lecturas correctas/s en Konae. Mantenemos el planificador y el aislamiento de la PR.

## Konae y Next.js en Docker con k6

Los bloques de 30 segundos aparecen en orden de ejecución. El sufijo `24` indica 24 clientes concurrentes y `12` indica 12.000 llegadas/s. La segunda pasada lleva una `R` e invierte el orden dentro de cada pareja. `base` usa el Kernel de la PR y `next` usa Next.js. En `aff12` fijamos cada worker en una CPU y en `same12` también intentamos ejecutar su supervisor en esa CPU.

| Bloque | Correctas/s | p95 HTTP, ms | 503 | Omitidas | CPU Kernel, µs | CPU workers, µs | RSS, MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| base24 | 5.235,9 | 8,79 | 0 | 0 | 289,9 | 680,8 | 291,0 |
| next24 | 4.602,9 | 13,44 | 0 | 0 | n/d | n/d | 1.848,1 |
| next12 | 4.844,8 | 273,26 | 0 | 214.094 | n/d | n/d | 1.832,9 |
| base12 | 2.858,7 | 75,02 | 241.299 | 32.837 | 628,5 | 872,9 | 308,6 |
| aff12 | 1.794,5 | 119,16 | 245.394 | 60.651 | 990,3 | 1.062,2 | 309,6 |
| same12 | 3.021,0 | 91,34 | 215.135 | 54.087 | 630,0 | 908,5 | 309,2 |
| next24R | 12.394,2 | 5,67 | 0 | 0 | n/d | n/d | 1.940,0 |
| base24R | 8.746,4 | 5,13 | 0 | 0 | 190,7 | 448,1 | 288,7 |
| base12R | 7.034,7 | 36,22 | 141.493 | 7.391 | 271,0 | 514,9 | 311,0 |
| next12R | 11.604,6 | 45,15 | 0 | 11.575 | n/d | n/d | 2.000,7 |

La máquina compartida cambió de rendimiento entre pasadas. Con 24 clientes y sin rechazos, Konae subió de 5.236 a 8.746 lecturas/s y Next.js de 4.603 a 12.394. El primer bloque de Konae a tasa fija coincidió brevemente con una comprobación del programa de tuberías de 500 ciclos por modalidad en otro contenedor. La vuelta no tuvo ese solapamiento.

A tasa fija, `same12` superó a `aff12` en lecturas/s. Al pasar de `base12` a `same12`, la CPU por lectura correcta subió de 1.501 a 1.539 µs y el p95 HTTP pasó de 75 a 91 ms. La proporción de rechazos de la base pasó del 73,76 % al 40,13 % entre rondas sin cambiar el binario. Solo medimos una vez cada variante de afinidad a tasa fija.

En la segunda pasada, con 24 clientes, cada lectura de Konae consumió 638,78 µs. De los 448,12 µs de los workers, Linux atribuyó 422,59 µs a [código en espacio de usuario](cpu.tsv). El Kernel de Konae y los workers sumaron 84,21 µs de CPU de sistema. Cambiar de CPU puede afectar también a las cachés. Estos contadores no permiten asignar ese efecto a una fase del guest. La siguiente medición debería separar el intérprete de SpiderMonkey del resto del trabajo de Wasmtime dentro de esos 422,59 µs.

Con 12.000 llegadas/s en la vuelta, k6 inició 352.611 solicitudes a Konae y 348.430 a Next.js. El primero completó 211.118 y rechazó el resto. Next.js completó las 348.430. Ninguno sostuvo la tasa solicitada. El p95 de los éxitos de Konae deja fuera el 40,13 % de las peticiones recibidas.

## Cuánta CPU consume el supervisor al intercambiar mensajes

Durante una lectura normal, el supervisor envía la orden al worker, recibe la solicitud de la acción, llama al código del Kernel que ejecuta la acción sobre SQLite, devuelve las filas y recibe la respuesta HTTP del guest. La comunicación directa ya evita pasar los comandos y las respuestas por el hilo que atiende la cancelación.

En una compilación de diagnóstico medimos una de cada 32 invocaciones. Usamos el reloj de CPU y los contadores de cambios de contexto del hilo del supervisor. El [desglose](phases.tsv) recoge siete tramos consecutivos. La tabla muestra medias de 1.454 lecturas con Tokio y afinidad libre.

| Tramo | Tiempo transcurrido, µs | CPU del hilo, µs | Cambios voluntarios |
| --- | ---: | ---: | ---: |
| Enviar la orden | 35,74 | 10,24 | 0 |
| Recibir la solicitud de acción | 826,18 | 14,83 | 0,96 |
| Validar la operación | 1,91 | 1,64 | 0 |
| Ejecutar la acción en el Kernel | 92,45 | 63,46 | 0,07 |
| Preparar la respuesta | 1,02 | 1,14 | 0 |
| Enviar las filas | 44,45 | 10,08 | 0 |
| Recibir el resultado del guest | 680,80 | 15,99 | 0,94 |

Las dos recepciones ocuparon 1.507 µs de reloj y consumieron 30,83 µs de CPU en el supervisor. Mientras ese hilo espera, el worker interpreta JavaScript, trabaja con Wasmtime y espera su turno de CPU. Sumarle la ejecución del guest a esos 1.507 µs contaría dos veces parte del trabajo. El tiempo de la acción incluye validaciones y conversión de datos además de SQLite.

Enviar y recibir los cuatro mensajes costó 51,15 µs de CPU en el supervisor. Incluye la codificación, las verificaciones, la lectura de mensajes y el coste de la sonda. Los relojes se leen en instantes distintos, por lo que un tramo de alrededor de un microsegundo puede mostrar un valor de CPU ligeramente mayor que el de reloj. El total de 117,38 µs del supervisor cubre solo el intercambio y la acción. El Kernel también atiende HTTP, comprueba los permisos, administra la cola y registra Usage.

Con el supervisor y el worker en la misma CPU, los cuatro tramos de comunicación sumaron 40,61 µs en 1.734 muestras. Con CPU distintas sumaron 64,49 µs en 1.177. Estas diferencias entre bloques incluyen el efecto de la carga del equipo. No se pueden sumar al ahorro de la prueba de tuberías, que mide parte del mismo trabajo.

## Dos tuberías sin JavaScript ni SQLite

El [programa de Linux](pipes.c) hace dos viajes de ida y vuelta por lectura con mensajes sintéticos de 360, 180, 2.752 y 2.816 bytes. La referencia ejecuta los dos extremos en el mismo proceso y mantiene las mismas llamadas a `poll`, `read` y `write`. El resto usa dos procesos. Ninguna modalidad ejecuta código de una app.

Cada ronda cambia el orden de las cuatro modalidades y rota la CPU de referencia. Se descartan 500 ciclos por bloque y se miden 16.000. Cada proceso mide su propio tiempo de CPU. Sumamos los dos tiempos y restamos la referencia de la misma ronda antes de calcular la mediana de las doce diferencias. La diferencia incluye el coste de dormir y despertar, la comunicación entre CPU y el cambio de proceso. El ensayo no mide el coste de restaurar el heap ni el de pasar argumentos entre Rust y Wasm.

| Distribución | CPU extra por lectura, µs | Repetición, µs |
| --- | ---: | ---: |
| Un proceso | 0,0 | 0,0 |
| Dos en la misma CPU | 2,039 | 1,732 |
| Dos en CPU distintas | 20,98 | 21,931 |
| Dos con afinidad libre | 21,138 | 22,103 |

Al pasar de afinidad libre a compartir una CPU, el sobrecoste bajó de 21,14 a 2,04 µs en la primera serie y de 22,10 a 1,73 µs en la segunda. En esta prueba solo hay dos procesos que se turnan. Con carga HTTP, el supervisor compite por la CPU con otros hilos y workers.

Los datos de la [primera serie](pipes.tsv) y la [repetición](confirm.tsv) incluyen la CPU y los cambios voluntarios de ambos procesos. Las tablas de [medianas iniciales](pipe-cost.tsv) y [confirmación](confirm-cost.tsv) separan el tiempo transcurrido de la CPU. El siguiente comando repite el ensayo desde la raíz del repositorio en Linux. Requiere las CPU 0 a 5 disponibles, GCC y `taskset`.

```sh
bash spikes/functions-performance/concurrency/k6/switches/pipes.sh
```

## Cómo se probaron los cambios de planificación

La base es `4f6eb5f1`. Recompilamos el Kernel y verificamos que su SHA-256 coincidía con el binario de la tanda anterior. Cada petición mantiene un Store y una instancia de Wasmtime propios. El runner, el preparador y las comprobaciones de capacidades y de secuencia son los mismos en todos los ensayos de Konae.

1. `stock` usa el Kernel de la PR. `plain` usa la compilación experimental con Tokio y el mismo canal de finalización que las demás variantes del prototipo.
2. `reuse` intenta entregar la invocación a un hilo que espera trabajo para ese PID. Si el hilo aún no espera trabajo o está ocupado, Tokio la ejecuta en su grupo de hilos bloqueantes.
3. `aff` mantiene Tokio y fija dos workers por CPU. `same` fija también el hilo de cada worker en la misma CPU que el proceso. `far` desplaza ese hilo tres posiciones entre las seis CPU disponibles. Esta distribución no presupone una distancia física concreta entre núcleos.

Los bloques cortos duraron diez segundos con cinco de calentamiento. La segunda serie invirtió el orden. El sufijo `B` identifica la vuelta. `stock2` y `stockC` son controles adicionales. Separamos los bloques de diagnóstico con la sonda activa del resto de mediciones. El prototipo mantiene un hilo por PID hasta que acaba el proceso de prueba. En producción habría que limitar su vida incluso al reemplazar workers o retirar una versión.

El [recuento de cambios de contexto](switches.tsv) compara el ID y la hora de inicio de cada hilo. La tabla de abajo usa los hilos presentes en ambos extremos. El archivo separa los contadores de los hilos nuevos y cuenta los que terminaron antes del cierre. Los que nacen y mueren entre las dos muestras son invisibles. En `base12`, 27 hilos nuevos del Kernel sumaron 1,65 cambios voluntarios y 0,43 involuntarios por lectura correcta. Los contadores del Kernel incluyen también la atención HTTP, los temporizadores y las escrituras de Usage. Un cambio voluntario del proceso puede deberse a otra tarea. La [tabla por bloque](overview.tsv) recoge la espera del planificador de Linux en los workers y la cola que mide Usage por separado.

| Bloque | Correctas/s | CPU total, µs | Kernel vol. | Kernel invol. | Workers vol. | Workers invol. | Espera CPU workers, µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| stock | 7.581 | 729,3 | 4,54 | 1,37 | 1,30 | 1,26 | 523,2 |
| plain | 6.514 | 836,2 | 4,68 | 1,47 | 1,33 | 1,26 | 587,2 |
| reuse | 6.251 | 843,9 | 4,54 | 0,66 | 1,12 | 1,63 | 592,9 |
| aff | 5.851 | 856,6 | 4,80 | 1,49 | 1,48 | 1,17 | 521,3 |
| same | 4.809 | 1.093,9 | 4,32 | 0,63 | 1,11 | 1,68 | 732,0 |
| far | 3.719 | 1.242,8 | 4,77 | 0,78 | 1,79 | 1,04 | 848,4 |
| stock2 | 4.263 | 1.170,3 | 5,00 | 1,61 | 1,40 | 1,26 | 795,2 |
| stockB | 4.568 | 1.076,2 | 4,80 | 1,61 | 1,42 | 1,21 | 721,9 |
| farB | 4.799 | 997,6 | 4,83 | 0,80 | 1,71 | 1,09 | 677,0 |
| sameB | 6.511 | 808,8 | 4,27 | 0,62 | 1,12 | 1,62 | 523,9 |
| affB | 6.819 | 770,9 | 4,44 | 1,28 | 1,43 | 1,20 | 485,9 |
| reuseB | 7.468 | 731,0 | 4,60 | 0,64 | 1,04 | 1,69 | 539,7 |
| plainB | 5.962 | 871,0 | 4,80 | 1,47 | 1,34 | 1,25 | 601,6 |
| stockC | 7.871 | 699,9 | 4,54 | 1,38 | 1,31 | 1,24 | 508,1 |

Con afinidad libre, reutilizar un hilo por PID bajó de 6.514 a 6.251 lecturas/s en la primera comparación y subió de 5.962 a 7.468 en la segunda. Con los workers fijados a una CPU, poner el supervisor en la misma CPU dio menos lecturas/s que dejar a Tokio elegir en las dos pasadas. Separarlos tres CPU dio el menor caudal entre las tres variantes con afinidad en las dos series.

Con la misma CPU, los cambios involuntarios del Kernel por lectura bajaron de 1,49 a 0,63 y de 1,28 a 0,62 en los hilos estables. Los de los workers subieron de 1,17 a 1,68 y de 1,20 a 1,62. En ambas comparaciones, los workers también pasaron más tiempo esperando CPU.

El control sin cambios pasó de 7.581 a 4.263 lecturas/s en la primera serie y de 4.568 a 7.871 en la segunda. Con esa variación no podemos atribuir los cambios de caudal al planificador. La espera de CPU de los workers es tiempo que los hilos pasan listos para ejecutar. No se suma a la CPU consumida ni a la duración HTTP.

## Carga y aislamiento

Docker Linux arm64 sin red externa asignó las CPU 0 a 5 al servicio y 6 a 8 a k6 2.4.0. El equipo físico era compartido. El Kernel usó mimalloc, doce workers y ocho admisiones por app. Next.js 16.4.6 usó seis procesos de Node 26. Cada app tenía SQLite y 48 cuentas. Una de cada cinco lecturas llevaba sesión. Antes de medir, la ruta de miembro sin sesión debía devolver 401 en cada app.

Con 24 clientes, cada app tenía cuatro clientes que esperaban la respuesta para iniciar otra petición. A tasa fija, k6 reservó 96 usuarios virtuales por app y programó 2.000 llegadas/s en cada una. El p95 HTTP incluye solo las lecturas correctas. Las iteraciones omitidas no llegaron al servicio. La CPU por lectura correcta incluye también el trabajo de los rechazos.

En 27 bloques, k6 validó 2.835.601 respuestas correctas, 1.831.292 de Konae. Comparó el cuerpo completo con las 20 filas esperadas para la app y la cuenta de cada solicitud. No detectó datos cruzados. Todos los errores HTTP fueron 503. Los doce PID de los workers se mantuvieron en las muestras de cada bloque. [Usage](apps.tsv) contó todas las solicitudes recibidas por Konae en las 138 comprobaciones por app, incluidas las rechazadas.

Pasaron once pruebas del banco de k6 y 56 del Kernel. Otras cuatro con workers reales verificaron la cancelación durante una sustitución, el cambio de versión, la separación entre deployments y la reutilización después de un error. No ejecutamos la prueba de IPC v1 porque faltaba el runner histórico.
