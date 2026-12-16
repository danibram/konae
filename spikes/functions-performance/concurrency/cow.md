# Memoria inicial de StarlingMonkey desde el descriptor del Kernel

Con la copia en escritura, el worker de Linux pasó de 544 a 369 µs por lectura en la prueba del binario integrado. En HTTP, con cuatro workers y ocho conexiones, Konae alcanzó el 86,6 % del caudal de Next.js en la ruta pública y el 97,6 % en la ruta con sesión. La diferencia con sesión cambió de signo al repetir el ensayo.

## Qué cambió

La [medición anterior](ciclo.md) dejó la copia en escritura fuera del runner. Cuando Wasmtime recibía solo la dirección de memoria, intentaba escribir la imagen inicial en un archivo de memoria. El límite de tamaño de archivo del worker es cero.

El Kernel ya entrega un descriptor abierto de solo lectura y comprueba la integridad del componente. [Wasmtime 48.0.11 acepta ese descriptor para Module](https://github.com/bytecodealliance/wasmtime/blob/v48.0.11/crates/wasmtime/src/runtime/module.rs#L468-L493). Para [Component](https://github.com/bytecodealliance/wasmtime/blob/v48.0.11/crates/wasmtime/src/runtime/component/component.rs#L253-L276) añadimos un [método equivalente](../../../kernel-rs/functions-runner-wasm/wasmtime-open-file.patch) que llama al mismo cargador de archivos. El runner le pasa un duplicado del descriptor verificado. El original sigue disponible si el worker expulsa la entrada de su caché y vuelve a necesitarla.

El proceso mapea las páginas limpias del archivo. Cada escritura genera una copia privada y Wasmtime restaura la memoria al liberar la instancia. Cada petición sigue usando un Store y una instancia nuevos. El archivo debe permanecer inmutable. El Kernel puede quitar su nombre de la caché porque el descriptor mantiene vivo el contenido. El worker conserva su UID propio y ambos límites de tamaño de archivo a cero.

La [compilación Linux](../../../kernel-rs/functions-runner-wasm/linux-cargo.sh) verifica el SHA-256 de la versión fijada, extrae el paquete en un directorio temporal y aplica el parche allí. Cargo usa esa ruta solo durante la compilación. Cuando Wasmtime publique la API para componentes se podrá retirar el parche y el script. Mientras tanto, al cambiar de versión hay que revisar ambos. La compilación normal con Cargo conserva la ruta anterior. El cambio de configuración modifica la huella de compilación y deja fuera de uso los componentes nativos de la otra ruta.

## Resultados en Docker

Medimos el 16 de diciembre de 2026 en Linux arm64 con nueve CPU visibles. Usamos Rust 1.95.0 y Wasmtime 48.0.11 para los dos runners. La referencia fue `d7ed2ec3`. El prototipo y el binario integrado de `b492c466` produjeron el mismo componente nativo para la sonda. Sus huellas de configuración coincidieron y fueron distintas de la referencia. Los servidores usaron el mismo preparador y el mismo Kernel de comparación que en [la prueba anterior](ciclo.md).

En la [prueba del worker](cow-worker.tsv) intercalamos 72 rondas de 151 llamadas por versión y tanda. El puente respondió con 20 filas fijas y el cliente validó el cuerpo completo. El supervisor usó la política de producción y comprobamos el UID 10002 y los límites en `/proc`.

| Tanda | Referencia | Con copia en escritura | Ahorro mediano por ronda | Rondas ganadas |
| --- | ---: | ---: | ---: | ---: |
| Prototipo | 513 µs | 360 µs | 29,1 % | 72 de 72 |
| Integración Linux | 544 µs | 369 µs | 30,8 % | 71 de 72 |

### HTTP frente a Next.js

Cada tanda incluye 129.600 peticiones medidas en una app. Rotamos los servidores durante 18 rondas de 1200 peticiones por ruta y servidor. Invertimos el orden inicial de los runners en la segunda tanda. Comparamos el mismo handler de Hono 4.13.19 con TrieRouter, 48 cuentas, SQLite en WAL y lecturas de 20 filas. Next.js 16.4.6 corrió con Node 26 y `next start`. El cliente verificó el contenido de cada respuesta y el 401 sin sesión en la ruta privada.

| Tanda | Ruta | Referencia, lecturas/s | Con copia en escritura | Next.js | Cambio frente a la referencia | % de Next.js |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Prototipo | Pública | 2910 | 4917 | 5481 | +68,1 % | 89,7 % |
| Prototipo | Con sesión | 2841 | 4728 | 4689 | +68,4 % | 103,8 % |
| Integración Linux | Pública | 2111 | 3527 | 3992 | +53,7 % | 86,6 % |
| Integración Linux | Con sesión | 2132 | 3339 | 3449 | +60,0 % | 97,6 % |

Los [caudales](cow-http.tsv) son medianas de las rondas. Los [porcentajes](cow.tsv) son medianas de cocientes emparejados. Los tres servidores rindieron menos en la segunda tanda. Frente a Next.js, Konae ganó 8 de 36 rondas públicas y 18 de 36 con sesión. Los resultados con sesión no permiten declarar un ganador.

El p95 público del binario integrado bajó de 6,53 a 4,88 ms frente a la referencia. El p99 público subió de 8,86 a 9,42 ms en esa misma tanda. Con sesión bajaron el p95 de 6,43 a 4,80 ms y el p99 de 8,70 a 7,83 ms. Los percentiles reúnen todas las peticiones de cada fila.

El RSS agregado de los cuatro workers pasó de 98,2 a 73,3 MiB en la segunda tanda. El archivo nativo creció de 24.978.536 a 29.418.264 bytes. El RSS cuenta las páginas compartidas en cada proceso, así que la diferencia no mide la memoria física liberada en la máquina.

### Comparación alternada

En [otras 73.728 lecturas](cow-pares.tsv) intercalamos la referencia y el prototipo en bloques de 192 peticiones, con 16 de calentamiento. Alternamos ABBA y BAAB. Cada una de las tres series usó una app nueva y 16 rondas por ruta.

| Ruta | Cambio mediano de caudal | Cuartiles 25 y 75 | Rondas ganadas | CPU de workers por lectura |
| --- | ---: | ---: | ---: | ---: |
| Pública | +48,7 % | +35,3 % a +61,3 % | 46 de 48 | −40,3 % |
| Con sesión | +45,8 % | +38,6 % a +56,2 % | 47 de 48 | −41,4 % |

La magnitud de la mejora depende de la duración de los bloques. En las tres pruebas ganamos caudal en ambas rutas. Estas cifras corresponden a lecturas calientes de una app.

## Cuando Linux no permite escanear las páginas

La compilación Linux consulta a Wasmtime antes de activar la copia en escritura. Sin `PAGEMAP_SCAN` mantiene la copia normal y la limpieza completa. El compilador nativo y el worker deben detectar la misma capacidad. Wasmtime rechaza el artefacto cuando sus configuraciones son incompatibles.

Probamos el caso adverso en el mismo Linux con el escaneo desactivado a propósito en ambos procesos. Forzar la copia en escritura elevó el tiempo de 622 a 701 µs por lectura, un 10,52 % más en la mediana de 72 rondas. Solo ganó 10. Es la fila `no-scan` de la tabla del worker. Ese ensayo usó cinco CPU, por lo que solo comparamos los dos binarios dentro de la tanda. No se probó en un kernel antiguo.

En `b6a7cd20` simulamos un resultado negativo de la consulta de disponibilidad. El componente resultante coincidió byte por byte con el de la referencia. Al repetir las 72 rondas sin escaneo, la penalización mediana pasó del 10,52 % al 1,18 % frente a la referencia de cada tanda. Es la fila `fallback`. Con escaneo disponible, el mismo código generó un componente idéntico al de `b492c466`. Las dos configuraciones pasaron la prueba de aislamiento tras eliminar el archivo de la caché.

## Aislamiento y carga con seis apps

La [prueba del worker](../../../kernel-rs/functions-runner-wasm/tests/worker_isolation.rs) elimina el archivo nativo después de entregar el descriptor y antes de invocar el handler. En Docker repetimos 128 veces la secuencia de seis peticiones sobre 12 MiB, en un mismo proceso por modo, con errores tras escrituras dispersas y densas. Pasaron 768 invocaciones con escaneo obligatorio, 768 en automático y 768 con el escaneo desactivado y la copia en escritura forzada. También pasó la prueba con la compilación normal de Cargo.

La [prueba de tres minutos](cow-apps.tsv) usó seis apps con filas distintas, seis workers globales, dos por app como máximo y ocho admisiones por despliegue. El contenedor usó cinco CPU. Las pruebas del runner ocuparon las otras cuatro. Este ensayo comprueba las respuestas bajo contención y no incluye una comparación de velocidad entre versiones.

| Tráfico | Correctas | Errores | p95 ms | p99 ms |
| --- | ---: | ---: | ---: | ---: |
| Continuo, A y B | 184.903 | 0 | 14,78 | 24,39 |
| Ráfagas, C y D | 8.996 | 4 | 19,80 | 49,84 |
| Periódico, E y F | 3.600 | 0 | 9,60 | 35,61 |
| Total | 197.499 | 4 | 14,95 | 25,17 |

El cliente comprobó las 20 filas de cada respuesta correcta. No detectó datos de otra app. A los 157,77 segundos, la app C recibió cuatro respuestas `503 queue_full` en la misma ráfaga. El cliente había enviado casi juntas dos ráfagas anteriores, una con 189 ms de retraso y otra con 30 ms. Las ocho solicitudes seguían en curso al enviar las cuatro siguientes. Se mantuvo el límite de admisión.
