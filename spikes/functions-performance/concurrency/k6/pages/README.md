# Qué escribe SpiderMonkey en las páginas que restaura Wasmtime

En una lectura de 20 filas con Hono, Wasmtime restauró 843.776 bytes. Al salir del handler solo 47.933 bytes diferían de la imagen inicial, un 5,7 %. Comparar el contenido para saltarse copias redujo los bytes que habría que escribir, pero no produjo una mejora de caudal estable con seis apps.

## Páginas por petición

Las [98 regiones de la prueba HTTP](../drop/README.md) son grupos de páginas contiguas. En el ensayo aislado obtuvimos 96 regiones y 206 páginas de 4 KiB. El supervisor simuló la respuesta de la acción y envió la misma petición pública tres veces al mismo worker. Cada invocación usó un Store y una instancia nuevos. La [sonda](density.patch) compara cada página privada con el original antes de restaurarla. Cuenta las diferencias finales. Una página que recibió una escritura y volvió al valor inicial puede tener cero diferencias.

| Variante | Regiones | Páginas | Bytes distintos |
| --- | ---: | ---: | ---: |
| Hono con acción | 96 | 206 | 47.933 |
| Mismo bundle de Hono con un handler que devuelve "ok" | 99 | 184 | 21.218 |
| Acción directa con Response.json | 89 | 186 | 45.612 |
| Módulo mínimo que devuelve "ok" | 88 | 173 | 21.532 |

En el [mapa de la primera petición](pages.tsv), 74 páginas cambiaron como máximo ocho bytes. Seis terminaron idénticas a la imagen. El handler mínimo ya toca 173 páginas. Cada variante produce su propia imagen al preparar el módulo, por lo que las diferencias entre filas incluyen la distribución inicial de los objetos.

En [otras tres variantes](density.tsv) ejercitamos APIs antes de guardar la imagen. Preparar Request, URL, Response y Headers dejó 198 páginas. Añadir JSON, codificación de texto, colecciones y promesas dejó 196. Invocar la ruta del adaptador con una función interna antes de cargar la app dejó 204. Ninguna redujo el número de regiones frente a la lectura original.

## Primera escritura por página

Una segunda sonda añadió una memoria de diagnóstico al módulo principal de Wasm. Registró las escrituras escalares y las de copia, relleno e inicialización de memoria. Las tres invocaciones dieron los mismos índices de primera y última escritura y los mismos recuentos. La traza identificó 205 de las 206 páginas. No registró la página 1058, donde la otra sonda encontró dos bytes distintos.

El motor publicado carece de nombres para estas funciones. Buscamos secuencias idénticas de 13 bytes de sus instrucciones en la versión de depuración de la misma distribución de ComponentizeJS 0.21.0. Los índices corresponden al componente preparado para esta prueba. Los nombres son hipótesis por similitud de código.

| Índice | Páginas que escribió primero | Coincidencia en la compilación de depuración |
| --- | ---: | --- |
| 4859 | 53 | dlmalloc |
| 10733 | 34 | ArenaLists::refillFreeListAndAllocate |
| 7241 | 18 | Atomize |
| 10759 | 14 | BufferAllocator::updateFreeListsAfterAlloc |
| 7240 | 8 | AtomizeStringSlow |

El primer escritor indica dónde investigar. Si otra función escribe después en esa página, eliminar la primera escritura no evita la copia. De las 53 páginas del índice 4859, en 20 también figura como último escritor.

## Comparar antes de copiar

El [parche experimental](blocks.patch) conserva el escaneo de Wasmtime. Para cada región respaldada por la imagen compara todos los bloques y copia íntegros los que difieren. Siempre copia el resto final. El sistema sigue restaurando las zonas que requieren ceros. El banco elige el tamaño según la ruta de arranque del mismo ejecutable. El cambio no se aplica al runner de producción.

Los [cálculos por tamaño](blocks.tsv) usan las diferencias en grupos de 64 bytes. Con bloques de 512 bytes, 463 requerían copia, 237.056 bytes en total. Hay que leer ambos lados para decidir cuáles escribir. El tiempo de comparación también puede depender del contenido. El ensayo no mide canales laterales.

Quitamos las sondas y alternamos los servidores durante [ocho rondas de cuatro segundos](paired.tsv) con k6, seis apps y 24 clientes. Ambos tamaños ganaron cuatro rondas frente a la copia completa del mismo binario. La mediana del cambio por ronda fue −0,86 % con 256 bytes y +0,49 % con 512. Las 601.597 lecturas devolvieron las filas previstas para la app y la cuenta.

## Fragmentación del asignador

Para comprobar si la distribución de los huecos libres influye en la copia, usamos el componente de prueba ya preparado. Instanciamos su módulo principal de forma aislada y pedimos bloques a `cabi_realloc` antes de guardar una imagen nueva. Conservamos las reservas, sin ejecutar el handler. La memoria lineal mantuvo sus 9.502.720 bytes en todos los ensayos. La reserva reduce el espacio libre que puede usar la app.

| Variante | Bytes solicitados al preparar | Regiones al leer | Páginas al leer |
| --- | ---: | ---: | ---: |
| Control | 0 | 96 | 206 |
| 1.024 bloques de 24 bytes | 24.576 | 96 | 204 |
| 256 bloques de cada tamaño de 248, 120, 56 y 24 bytes | 114.688 | 91 | 196 |
| 768 bloques de cada tamaño de 504, 248, 120, 56 y 24 bytes | 731.136 | 99 | 198 |

La reserva de 112 KiB evitó copiar 40 KiB por lectura en esta Function. Subir la reserva a 714 KiB aumentó la fragmentación respecto al control. Las copias ahorradas son tráfico de memoria por petición. La reserva es espacio ocupado en la imagen. Estas modificaciones se limitan al componente sintético del ensayo.

En las [dos series del worker aislado](reserve.tsv) fijamos el supervisor y los workers a la CPU 0. Cada serie ejecutó seis rondas de 640 lecturas por variante tras el calentamiento. Invertimos el orden de arranque entre series y alternamos el de medición en cada ronda. Con la reserva de 112 KiB, la mediana del cambio por ronda en CPU fue −2,34 % en la primera serie y +4,16 % en la segunda. Reducir el número de páginas no bastó para ahorrar CPU de forma repetible.

## Comparación con Next.js

Docker Linux arm64, seis apps SQLite, 48 cuentas por app, dos workers de Konae por app y seis procesos de Next.js 16.4.6. El servicio usó las CPU 0 a 5 y k6 2.4.0 las CPU 6 a 8. Una de cada cinco lecturas usó sesión. El banco verificó que el Kernel rechazara las lecturas privadas sin sesión. k6 comprobó el cuerpo completo de cada HTTP 200.

En las [tandas de 30 segundos con 24 clientes](sustained.tsv), cada cliente esperaba la respuesta antes de iniciar la lectura siguiente. El control de Konae usó el runner sin parches. Las tres tandas terminaron sin errores.

| Servidor | Lecturas/s | p95 |
| --- | ---: | ---: |
| Konae | 5.962 | 7,66 ms |
| Konae con bloques de 512 bytes | 5.389 | 8,52 ms |
| Next.js | 8.543 | 7,65 ms |

La variación entre tandas fue grande incluso con el control. Para aislar la copia por bloques damos más peso a las ocho rondas que alternan los modos de un único ejecutable. Para ver si el servicio puede sostener 12.000 lecturas/s contamos las respuestas correctas, las peticiones rechazadas y las iteraciones que k6 no pudo iniciar.

| Servidor | Correctas/s en la [primera serie](fixed.tsv) | Correctas/s en [orden inverso](reverse.tsv) |
| --- | ---: | ---: |
| Konae | 2.196 | 3.896 |
| Konae con bloques de 512 bytes | 4.954 | 4.079 |
| Next.js | 8.392 | 6.529 |

La primera serie duró 30 segundos por servidor y arrancó con Next.js. La segunda duró 20 segundos por servidor y arrancó con Konae. Ninguno sostuvo el objetivo. Konae devolvió HTTP 503 cuando se llenó la cola. En Next.js todas las respuestas fueron correctas, pero k6 agotó los clientes disponibles y dejó sin iniciar 107.968 y 106.866 iteraciones. No hubo lecturas con datos de otra cuenta o app en ninguna tanda.

Cada variante de 256 y 512 bytes superó los nueve casos de aislamiento seleccionados. En la copia local del test de restauración ampliamos a 132 las invocaciones con cambios de actor, errores y escrituras dispersas y densas en el mismo worker. Los resultados no justifican activar la comparación por bloques ni reservar memoria de las apps. El siguiente experimento debería localizar los sitios que piden memoria a la función 4859 y comprobar cuántos bloques pequeños podrían evitarse por petición.
