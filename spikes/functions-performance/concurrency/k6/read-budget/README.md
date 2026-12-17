# Coste de una lectura GET entre el Kernel y el worker

Con seis apps y 24 clientes, Konae completó 10.188 lecturas correctas/s y Next.js 16.706. Son las medianas de tres pasadas de 30 segundos, todas sin errores. La mediana del p95 fue de 4,479 ms y 4,348 ms, respectivamente. Konae no sostuvo las 12.000 lecturas/s. Next.js alcanzó 17.832/s en la pasada C con 24 clientes, frente a las 5.350/s de su primera pasada. La variación entre pruebas limita lo que podemos concluir de las medianas. El ahorro directo medido en el Kernel fue de unos 0,96 µs. No explica la diferencia con el ensayo anterior.

Seis CPU dan un máximo de 500 µs de CPU por lectura a 12.000/s si se aprovechan por completo. Los 148,38 µs del [ensayo anterior](../guest-allocations/README.md) eran la diferencia entre 648,38 y 500 µs. Incluían todo el trabajo de ambos procesos. En las tres pasadas de la PR la mediana de la suma fue 552,04 µs, a 52,04 µs del objetivo. En la pasada C fueron 505,86 µs y se usaron 5,68 CPU en promedio. Con esa ocupación harían falta 473,33 µs por lectura para sostener 12.000/s. Para cada pasada dividimos el tiempo de CPU de los procesos por las lecturas correctas. En saturación esto incluye también el trabajo de los rechazos.

## Pruebas con k6

Cada tanda tuvo cinco segundos de calentamiento. Las pasadas A coincidieron con las pruebas del worker externo. Repetimos esa pareja al final y usamos las pasadas 24, B y C para las medianas. Las filas sin letra a 24 clientes corresponden a las primeras pasadas. La [tabla completa](overview.tsv) y el [desglose por app](apps.tsv) conservan el orden. El p95 de esta tabla incluye solo lecturas correctas. Un 503 indica que el servidor recibió y rechazó la petición. Una iteración omitida es una petición que k6 no pudo lanzar.

| Versión | Carga | Correctas/s | p95 en ms | 503 | Omitidas | Kernel en µs | Workers en µs |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Base | 24 clientes | 7.139 | 6,315 | 0 | 0 | 236,45 | 511,60 |
| Guest experimental | 24 clientes | 7.415 | 6,408 | 0 | 0 | 231,50 | 485,54 |
| Kernel y guest experimental | 24 clientes | 4.322 | 15,250 | 0 | 0 | 329,88 | 673,41 |
| Next.js | 24 clientes | 5.350 | 13,517 | 0 | 0 | N/A | N/A |
| PR | 24 clientes | 9.369 | 4,948 | 0 | 0 | 184,37 | 410,96 |
| Next.js | 12.000/s | 6.281 | 209,694 | 0 | 170.964 | N/A | N/A |
| PR | 12.000/s | 1.245 | 218,526 | 218.357 | 104.285 | 1.216,99 | 964,12 |
| Base | 12.000/s | 8.030 | 27,706 | 115.211 | 3.835 | 241,70 | 439,62 |
| Next.js A | 24 clientes | 9.817 | 7,675 | 0 | 0 | N/A | N/A |
| PR A | 24 clientes | 10.134 | 4,489 | 0 | 0 | 171,86 | 380,19 |
| PR B | 24 clientes | 10.188 | 4,479 | 0 | 0 | 173,98 | 378,06 |
| Next.js B | 24 clientes | 16.706 | 4,348 | 0 | 0 | N/A | N/A |
| PR | 12.000/s | 9.062 | 17,775 | 87.362 | 717 | 212,19 | 407,98 |
| Next.js | 12.000/s | 11.874 | 27,713 | 0 | 3.610 | N/A | N/A |
| Next.js C | 24 clientes | 17.832 | 4,017 | 0 | 0 | N/A | N/A |
| PR C | 24 clientes | 11.261 | 3,981 | 0 | 0 | 156,51 | 349,35 |

A 12.000/s la PR rechazó el 85,39 % de las peticiones recibidas en la primera tanda y el 24,32 % en la segunda. El orden de Konae y Next.js se invirtió entre ambas. Los doce PID se mantuvieron durante cada prueba de Konae. Los recuentos de Usage coincidieron con las peticiones enviadas. k6 no detectó respuestas con filas equivocadas.

El [reparto de CPU](cpu.tsv) de la primera pasada de la PR a 24 clientes permite acotar el ahorro posible. De los 595,33 µs, el proceso del Kernel consumió 58,19 µs en modo sistema y 126,17 µs en modo usuario. Los workers consumieron 27,14 y 383,82 µs, respectivamente. Si el coste en modo sistema fuera cero, aún quedarían 509,99 µs en modo usuario. Los [cambios de contexto](switches.tsv) y la espera hasta que Linux vuelve a ejecutar un hilo no se pueden restar de la CPU consumida.

## Cuánta CPU ahorran las operaciones eliminadas

Medimos el tiempo de CPU del hilo en Linux, fijado a la CPU 3, con mimalloc y 32 parejas de 10.000 operaciones después de dos de calentamiento. Alternamos el orden. La [tabla de costes](cost.tsv) muestra medianas en nanosegundos y calcula el ahorro con las diferencias de cada pareja.

- Eliminar la creación del canal de Tokio, el cierre y la primera lectura de fin de cuerpo ahorró 90,85 ns por operación. La prueba simula el canal vacío y su recepción en un hilo.
- Para un GET anónimo con una cabecera Accept, validar las cabeceras y leer el resumen vacío en lugar de calcular la huella y serializar el actor ahorró 865,59 ns.

Sumar ambos ahorros da 0,956 µs. Es una estimación parcial de esas operaciones. La prueba excluye HTTP, IPC, SQLite y Wasm. La variación entre tandas de k6 supera ese ahorro.

## Qué ocurre al llenar la cola

A 12.000/s la primera pasada de la PR usó una media de 2,62 CPU, frente a 5,44 en la siguiente pasada de la base. El tiempo de espera en cola por app pasó de una mediana de 7,55 ms a 3,30 ms. Para comprobar si el parche reproduce esa caída, intercalamos [otras ocho parejas a 12.000/s](pressure.tsv) de cuatro segundos por versión con los procesos ya calientes.

La base obtuvo una mediana de 9.522 lecturas correctas/s y la PR de 9.390. La variación por pareja tuvo una mediana del −1,04 %. La PR ganó dos de las ocho parejas. La mediana de rechazos pasó del 19,68 % al 20,95 %. En estos bloques ambas versiones usaron una mediana de 5,54 CPU. El ahorro aislado no dio más capacidad bajo saturación.

## Qué cambió al alternar las versiones

En [ocho rondas](paired.tsv) con 24 clientes, cada versión tuvo cinco segundos de calentamiento inicial y cuatro segundos de medida por ronda. Rotamos e invertimos el orden. Las 866.377 lecturas devolvieron los datos esperados. Los doce workers de cada versión conservaron el PID. Los contadores de uso cuadraron por app.

- `cmpBase` usa el Kernel y el guest originales. `cmpKernel` cambia solo el Kernel y corresponde a la PR.
- `cmpGuest` cambia solo la construcción de Request. `cmpBest` combina ambos cambios. Los dos usan el prototipo `cmpReadySafe`.

En la [comparación directa](effects.tsv) entre la PR y la base, la mediana de la variación de caudal por ronda fue +10,15 %, con seis victorias en ocho rondas. La CPU del Kernel bajó un 9,92 % y la del worker un 5,61 % aunque el worker ejecutaba el mismo código. El cambio de carga en el equipo impide atribuir todo el ahorro al parche.

Para [estimar el efecto de cada cambio](factors.tsv), en cada ronda calculamos la media geométrica de las dos razones que resultan de cambiar un componente manteniendo fijo el otro. La tabla muestra la mediana de las ocho variaciones. El prototipo del guest ganó en caudal cuatro veces de ocho. Quedó fuera de la PR.

| Cambio | CPU del Kernel | CPU del worker | CPU total | Lecturas/s | p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Kernel | −6,45 % | −4,21 % | −4,93 % | +4,50 % | −7,11 % |
| Guest | +0,82 % | −1,10 % | −0,59 % | −0,95 % | +1,92 % |

## Comprobaciones de aislamiento

En Docker pasaron 61 pruebas del Kernel y cinco con el runner externo, incluida la prueba HTTP con autenticación, transacciones, publicación, plazo y uso. La prueba de compatibilidad con el runner antiguo quedó fuera de esta ejecución.

La [prueba de regresión](https://github.com/danibram/konae/commit/ff93aa25) cambia método, URL, señal y cabeceras, provoca un error y alterna actores dentro del mismo proceso. Pasó con el preparador de la PR y con el experimental. El experimental pasó once pruebas, incluida la restauración de memoria tras un error con 132 invocaciones. El cambio del Kernel conserva un Store y una instancia nuevos por petición.

## Cómo se hizo la prueba

La base fue `f93df68e` de la PR 131. Compilamos el Kernel de referencia en Docker y comprobamos que coincidía byte por byte con el del [ensayo de promesas](../guest-allocations/README.md). Usamos el mismo runner Wasmtime para todos los casos. Un preparador distinto cambia la imagen que se carga al iniciar cada petición.

Docker Linux arm64 restringió la ejecución a las CPU 0 a 5 para el servicio y 6 a 8 para k6 2.4.0 en un equipo compartido. Konae usó mimalloc, dos workers y ocho admisiones por app. Next.js 16.4.6 usó seis procesos Node 26. Cada app tenía SQLite y 48 cuentas. Una de cada cinco peticiones llevaba una sesión. k6 comprobó las 20 filas de cada respuesta HTTP 200 contra la app y la cuenta esperadas.

### Trabajo del Kernel

El [parche del Kernel](https://github.com/danibram/konae/commit/acdfdb8e) evita crear un canal de Tokio cuando el cuerpo ya terminó. El worker sigue recibiendo el fin del cuerpo. Para un GET, el Kernel valida la cantidad de cabeceras, el tamaño, los nombres y los valores. Omite la ordenación, la copia y el hash de las cabeceras que solo usa el comprobante de una escritura. Solo serializa el actor para el comprobante si hay una clave. La identidad que limita las filas sigue entrando en el contexto de ejecución. Los POST conservan la huella y la comprobación de idempotencia.

### Prototipos del guest

El prototipo `cmpReadySafe` prepara una petición vacía antes de ejecutar el módulo de la app. Cada invocación usa un Store y una instancia nuevos. El adaptador construye las cabeceras de esa petición con el constructor habitual y calcula la URL de nuevo. Si la app reemplaza Request o añade body o signal al prototipo de Object, el adaptador recurre al constructor. Los POST siguen usando la fuente del cuerpo del host.

El [recuento de llamadas](counts.tsv) usa la sonda del ensayo anterior. Sus nombres se infieren del motor de depuración. Cada número cuenta entradas en una función durante una lectura de 20 filas. Mide actividad del motor y no determina cuántos bytes se asignaron. Los ensayos de CPU y k6 se ejecutaron sin esa sonda.

| Variante | Creación de objetos | Consulta de propiedades | Definición de propiedades | Adición de propiedades |
| --- | ---: | ---: | ---: | ---: |
| Base | 136 | 208 | 89 | 63 |
| GET con cabeceras nuevas | 133 | 201 | 80 | 54 |
| GET con cabeceras preparadas e iteración | 130 | 199 | 79 | 53 |
| GET con acceso por índice | 127 | 194 | 75 | 53 |
| Respuesta con una cabecera | 132 | 204 | 84 | 63 |
| GET por índice y respuesta con una cabecera | 123 | 190 | 70 | 53 |

### CPU de un worker aislado

El supervisor devolvió las filas de una acción simulada y verificó el cuerpo completo. Fijamos el grupo en la CPU 3 y alternamos los bloques. Las dos series de 20 filas invirtieron el orden de arranque, con 42 bloques de 113 peticiones por candidato. La de 200 filas usó 26 bloques de 89. Cada celda muestra la mediana de la variación de CPU por bloque frente al control de la misma ronda. Los valores negativos indican menos CPU.

| Variante | 20 filas | Orden inverso | 200 filas |
| --- | ---: | ---: | ---: |
| cmpReadySafe | −3,46 % | −3,05 % | −3,99 % |
| cmpReadyPairs | −1,88 % | −1,79 % | −3,38 % |
| cmpReady | −5,64 % | −3,33 % | −4,06 % |
| cmpList | −2,18 % | −2,80 % | −2,59 % |
| cmpBoth | −5,73 % | −5,41 % | −3,28 % |
| cmpReWarm | −2,04 % | −0,96 % | −1,82 % |

En la [prueba del worker](worker.tsv), cmpReadySafe ganó 63 de 84 bloques con 20 filas. Elegimos esta variante para k6 porque mantiene el constructor normal de Headers. cmpReadyPairs rellena el mapa de la imagen inicial con un iterador y cmpReady lo hace por índice. cmpList intenta evitar el generador de cabeceras de respuesta. Su comprobación lee propiedades del iterador y podría ejecutar un getter de una app dos veces. Por eso descartamos también cmpBoth, que combina cmpReady y cmpList. cmpReWarm ensaya una llamada sintética durante la preparación. El primer intento falló porque las clases web aún no estaban instaladas. Tras corregir el orden redujo de 17 a 11 las entradas en PCToLineNumber, con un ahorro menor de CPU.
