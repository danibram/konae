# Objetos, propiedades y promesas en StarlingMonkey

El enlace Wasm de `handle` recibe una promesa del adaptador. El generador esperaba esa promesa dentro de otra función `async` para escribir el resultado en la memoria del guest. Ahora pasa al adaptador la función que escribe el resultado y la dirección que el llamador reservó para esa invocación. El adaptador completa la limpieza en `finally`, escribe la respuesta y devuelve su propia promesa al motor. La app solo recibe la petición y su contexto.

El generador aplica el cambio solo a la función `handle(string, u32) -> string` que exporta el adaptador de StarlingMonkey. Conserva el contrato WIT, las acciones permitidas y un Store nuevo por petición. La prueba con una promesa personalizada alterna dos actores con un rechazo intermedio y comprueba el cuerpo, el estado, la cabecera, los argumentos del handler y el PID.

En [ocho parejas de k6](bridge-pairs.tsv) con 24 clientes, el enlace nuevo ganó cinco veces en caudal y seis en CPU del worker. La mediana de la variación por pareja fue del +9,13 % en lecturas/s, del −11,27 % en CPU del worker y del −7,85 % en p95. Las 474.291 lecturas devolvieron los datos esperados. Los bloques duraron cuatro segundos tras el calentamiento y alternaron el orden. Las medianas de cada versión fueron 7.170 y 7.923 lecturas/s. Los cambios por pareja y el cociente de las dos medianas son estadísticas distintas.

Con el supervisor y los workers en la CPU 3, 20 filas y la misma respuesta simulada, el enlace ahorró un 9,89 % de CPU en un orden de arranque y un 11,07 % en el otro. Ganó 78 de 80 bloques de 127 lecturas. Con 200 filas ganó 47 de 52 bloques de 79 lecturas y ahorró un 4,60 % y un 7,23 %.

## Resultado con el preparador de la PR

La última serie usa la revisión `47ac15c2` en la misma máquina. Cada bloque duró 30 segundos, con cinco de calentamiento. La tabla sigue el orden de ejecución. El p95 incluye solo las respuestas correctas. Bajo saturación, los rechazos de Konae y las iteraciones omitidas por k6 hacen que cada servicio complete una fracción distinta de la carga.

| Prueba | Lecturas correctas/s | p95 en ms | 503 | Iteraciones omitidas |
| --- | ---: | ---: | ---: | ---: |
| Konae nuevo, 24 clientes | 8.612 | 5,271 | 0 | 0 |
| Next.js, 24 clientes | 10.796 | 6,435 | 0 | 0 |
| Konae base, 24 clientes | 5.009 | 9,382 | 0 | 0 |
| Next.js, 12.000/s | 9.487 | 117,615 | 0 | 75.151 |
| Konae nuevo, 12.000/s | 5.155 | 48,876 | 183.596 | 21.709 |

Con 24 clientes, el worker gastó 445,45 µs de CPU y el Kernel 202,93 µs por lectura. Para alcanzar las 12.000 lecturas/s con seis CPU haría falta ahorrar otros 148,38 µs frente a esa tanda. La base tuvo un coste de CPU muy distinto al de los bloques alternos. Usamos el +9,13 % de las parejas para estimar la mejora, porque las tandas largas se ejecutaron por separado y la carga del equipo varió.

Con 12.000 llegadas/s, k6 validó 154.698 lecturas y el servicio rechazó el 54,27 % de las peticiones que recibió. La [tabla de las series](overview.tsv) separa las peticiones rechazadas de las iteraciones omitidas por k6. Los [resultados de Konae por app](apps.tsv) permiten comprobar el reparto entre las seis apps.

El prototipo `cmpBridge` y la revisión final `cmpFinal` generaron la misma sección de instrucciones del motor y coincidieron en los 25 contadores en los tres puntos de medida. Cambió la sección de datos de la imagen inicial, que también varió al repetir la preparación con el mismo binario final. Por eso separamos esta serie de las comparaciones del prototipo.

Pasaron cinco pruebas unitarias del preparador, siete de protocolo y 19 del worker en Docker Linux. Ampliamos a 132 invocaciones la prueba de restauración tras errores. Los casos cubren mutaciones entre actores, crecimiento de memoria, cancelación, límites de respuesta, microtareas y el contrato web compartido. En las series de k6 no vimos cuerpos incorrectos ni cambios de PID de los doce workers durante la medición. El recuento de Usage coincidió con las peticiones enviadas por app.

## CPU de la llamada Wasm

El runner de diagnóstico midió el reloj de CPU del hilo con 24 clientes durante 16 segundos por versión. Las [fases](phases.tsv) incluyen el adaptador y los cruces Wasm. La llamada al host para ejecutar la acción queda fuera de las dos primeras filas. La referencia de 370 µs procedía de [otra tanda](../worker-cpu/README.md).

| Media por lectura | Base de esta tanda | Nuevo enlace |
| --- | ---: | ---: |
| Hasta la acción | 228,85 µs | 207,71 µs |
| Del retorno de la acción al primer bloque | 157,97 µs | 162,76 µs |
| Suma de ambos tramos | 386,82 µs | 370,47 µs |
| Del bloque al final de la llamada | 32,63 µs | 24,06 µs |
| Restauración de memoria | 52,67 µs | 51,40 µs |
| Memoria copiada | 820 KiB | 724 KiB |
| Regiones restauradas | 98 | 100 |

La sonda recogió 108.052 respuestas del enlace nuevo y 107.503 de la base, en ese orden. El ahorro se concentró antes de la acción y al terminar la llamada. Con la sonda activa, el caudal fue parecido, 6.752 y 6.719 lecturas/s. El coste del tramo posterior a la acción subió 4,79 µs.

## Controles de carga del prototipo

Docker Linux arm64 asignó las CPU 0 a 5 al servicio y 6 a 8 a k6 2.4.0, en un equipo compartido. Seis apps usaron SQLite, 48 cuentas por app y una sesión en una de cada cinco peticiones. Konae usó mimalloc, dos workers y ocho admisiones por app. Next.js 16.4.6 usó seis procesos de Node 26. k6 comprobó las 20 filas de cada respuesta HTTP 200 contra la app y la cuenta esperadas. Las series de 30 segundos empezaron después de cinco de calentamiento.

| Carga | Servicio | Lecturas correctas/s | p95 de éxitos en ms | 503 | Iteraciones omitidas |
| --- | --- | ---: | ---: | ---: | ---: |
| 24 clientes | Konae base | 7.101 | 6,89 | 0 | 0 |
| 24 clientes | Adaptador | 6.006 | 8,12 | 0 | 0 |
| 24 clientes | Next.js | 4.710 | 13,77 | 0 | 0 |
| 12.000/s | Next.js | 3.644 | 310,23 | 0 | 250.016 |
| 12.000/s | Adaptador | 4.464 | 48,01 | 211.089 | 14.913 |
| 12.000/s | Konae base | 3.178 | 75,31 | 224.075 | 40.428 |
| 12.000/s, repetición | Enlace nuevo | 5.948 | 43,80 | 169.633 | 11.885 |
| 12.000/s, repetición | Konae base | 5.556 | 44,73 | 179.815 | 13.374 |
| 12.000/s, repetición | Next.js | 10.252 | 91,11 | 0 | 52.246 |

El enlace nuevo completó un 7,04 % más lecturas que su control en la repetición. De 348.118 peticiones que alcanzaron el servicio, 169.633 recibieron un 503, el 48,73 %. k6 omitió otras 11.885 por falta de clientes libres. Cada 503 cuenta como petición enviada. Las iteraciones omitidas nunca llegaron al servidor. Las pruebas a 12.000/s incumplieron los umbrales de k6.

El equipo compartido introdujo mucha variación. Next.js pasó de 3.644 a 10.252 lecturas/s entre las dos pruebas de saturación, y la misma base de Konae pasó de 3.178 a 5.556. Para estimar el efecto del cambio usamos las parejas alternas y los dos órdenes con la CPU fija. No extrapolamos los porcentajes de una sola tanda.

En la repetición, el [coste de CPU por lectura correcta](cpu.tsv) del nuevo enlace sumó 580,27 µs del worker y 344,17 µs del Kernel. Incluye atender los rechazos. Servir 12.000 lecturas/s con seis CPU permitiría gastar como máximo 500 µs por lectura entre ambos. Incluso en las parejas sin rechazos, la mediana de la suma fue de 700 µs. Haría falta recortar otro 29 % sobre esa cifra.

## Qué ejecuta una lectura

La sonda añade contadores al Wasm preparado a partir de `e7a42d4d`. Guarda los valores antes de llamar a la acción, al entregar el único bloque de respuesta y al final del enlace. Las tres columnas son incrementos. La última incluye la conversión de la cabecera de respuesta y la salida del guest.

| Función inferida | Hasta la acción | Hasta el bloque | Después | Total | Adaptador experimental | Enlace nuevo |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| NativeObject::create | 78 | 65 | 11 | 154 | 149 | 136 |
| NativeGetProperty | 98 | 98 | 14 | 210 | 209 | 208 |
| NativeDefineProperty | 93 | 20 | 5 | 118 | 113 | 89 |
| NativeObject::addProperty | 78 | 14 | 1 | 93 | 93 | 63 |
| CreatePromiseObjectWithoutResolutionFunctions | 4 | 4 | 0 | 8 | 8 | 5 |
| SavedStacks::insertFrames | 4 | 8 | 4 | 16 | 16 | 10 |

Cada contador cuenta las entradas en una función. Varias rutinas pueden intervenir en una misma asignación. El compilador también puede integrar llamadas en el código de otra rutina. Los totales no miden bytes, objetos vivos ni tiempo de CPU.

El módulo de producción carece de nombres. Para atribuir símbolos comparamos los conjuntos de secuencias de 13 bytes de cada cuerpo con los del motor de depuración de ComponentizeJS. Elegimos el cuerpo con más coincidencias. Para `NativeObject::create` el índice 6219 comparte 342 secuencias y el segundo comparte 113. Para la creación de promesas el índice 7306 comparte 214 frente a 16. Los nombres son hipótesis. El índice y el recuento se observan directamente.

## Controles

El supervisor invoca un GET anónimo con una cabecera y comprueba el estado 200 y las 20 filas antes del sufijo de diagnóstico. Devuelve esas filas al recibir la acción `public.read`. k6 usa SQLite y componentes sin estos contadores.

| Handler | Creación de objetos | Lectura de propiedades | Definición de propiedades | Creación de promesas | Inserción de pilas |
| --- | ---: | ---: | ---: | ---: | ---: |
| Texto fijo, síncrono | 71 | 122 | 69 | 5 | 10 |
| Texto fijo, async | 75 | 123 | 69 | 5 | 10 |
| Async con un await adicional | 81 | 125 | 69 | 6 | 12 |
| Async con parse y stringify de las filas | 95 | 125 | 69 | 5 | 10 |
| Acción directa con JSON | 112 | 143 | 73 | 6 | 12 |
| Acción mediante Hono | 154 | 210 | 118 | 8 | 16 |

En los cuatro controles sin acción, la primera columna de fases queda a cero. La ruta directa omite el enrutamiento y la construcción del contexto de Hono. La diferencia de 42 entradas en creación de objetos y 67 en lectura de propiedades mide el cambio de handler completo. Las apps conservan su propio código en todas las pruebas HTTP.

## Cambios descartados en el adaptador

El [parche de laboratorio](adapter.patch) combina cuatro cambios en el adaptador de StarlingMonkey. `cmpResolve` enlaza las funciones de Promise al preparar la imagen. `cmpContext` adelanta el contexto anónimo y dos callbacks. `cmpObject` prepara el objeto de cabecera de la respuesta. `cmpHeaders` evita arrays temporales en Headers y Response. `cmpFull` reúne los cuatro. `cmpParse` ensaya por separado el calentamiento de JSON con datos artificiales.

En [ocho parejas de cuatro segundos](adapter-pairs.tsv), el adaptador ganó en caudal cuatro veces. La mediana de los cambios por pareja fue del −1,87 % en lecturas/s, del −2,04 % en CPU del worker y del +8,92 % en p95. Las 416.299 lecturas devolvieron los datos esperados. La caída de CPU aislada tampoco fue estable. Con el supervisor y los workers en la CPU 3, `cmpFull` ahorró un 0,78 % en un orden de arranque y un 2,45 % en el inverso. Cada serie tuvo 36 bloques de 113 lecturas por variante. La [tabla de CPU del worker](worker.tsv) resume las medianas para cada orden.

En la prueba de fases del adaptador, la suma de los dos primeros tramos pasó de 396,45 a 439,12 µs. El ensayo previo de una llamada al inicializar el módulo falló al redefinir `AbortSignal.timeout`. No entró en las comparaciones.

## Repetir el recuento

Desde este directorio, con Python 3, el siguiente comando reconstruye la [tabla de recuentos](counts.tsv) a partir de las trazas.

```sh
python3 -B counts.py traces/*.txt | cmp - counts.tsv
```

Para generar otra traza, usa `python3 -B instrument.py base.wasm count.wasm` sobre el componente portátil de prueba antes de compilarlo con el runner. La sonda comprueba el SHA-256 de la sección de código y las instrucciones de los tres puntos de medida. Está limitada al motor y a la disposición de este ensayo. Úsala solo en un supervisor de laboratorio con una acción como máximo y un único bloque de respuesta. Añade 300 caracteres al cuerpo, cuatro por contador y punto de medida. Cada carácter representa cinco bits a partir de ASCII 65. Guarda el sufijo en una línea `trace nombre sufijo` y pasa el archivo a `counts.py`. El contador se trunca a 20 bits. El ensayo toma una lectura tras dos de calentamiento en el mismo proceso, cada una en un Store nuevo.

## Contar entradas en todas las funciones locales

La sonda de `entries.py` mide cuántas veces se ejecuta cada función local del módulo Wasm de StarlingMonkey. Activa los contadores al entrar en el adaptador y los apaga antes de enviar el sufijo. Excluye las 34 importaciones y la propia llamada de entrada. Una invocación recursiva cuenta como otra entrada. Los recuentos no miden tiempo de CPU.

Para verificar la lectura guardada y comparar sus totales con la sonda de tres fases, ejecuta desde esta carpeta lo siguiente.

```sh
python3 -B -m unittest test_entries
python3 -B entries.py decode traces/entries.trace
```

Para medir otro componente del mismo motor, ejecuta `python3 -B entries.py instrument base.wasm entries.wasm` y compila el resultado con el runner de laboratorio. Usa la misma lectura sintética que en la prueba anterior. El supervisor comprueba el prefijo de la respuesta y guarda los últimos 50.804 caracteres en la línea `trace nombre sufijo`. El sufijo reserva cuatro caracteres por índice y conserva los 20 bits bajos del contador. La sonda reserva memoria y cambia el cuerpo de la respuesta. Exclúyela de las mediciones de rendimiento.
