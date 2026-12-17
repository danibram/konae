# Cuánto cuesta el selector del intérprete

En k6 con seis apps, sustituir el selector de dos entradas y adelantar ocho destinos de SpiderMonkey dejó el caudal casi igual en ocho parejas. Con 12.000 llegadas/s, la candidata sirvió 6.589 lecturas correctas/s y la base 6.362. El parche perdió caudal sin saturación y no demostró una ventaja sobre la variante anterior de ocho destinos. La PR mantiene el preparador de producción.

## Comparación con Next.js

Docker Linux arm64 asignó las CPU 0 a 5 al servicio y 6 a 8 a k6 2.4.0. El equipo físico era compartido. Konae usó mimalloc, dos workers y ocho admisiones por app. Next.js 16.4.6 usó seis procesos de Node 26. Cada app tenía SQLite y 48 cuentas. Una de cada cinco peticiones llevaba sesión. Antes de medir, la ruta privada sin sesión debía devolver 401 en cada app.

Las filas siguen el orden de ejecución. Cada bloque duró 30 segundos tras cinco de calentamiento. Las filas con sufijo `24` usan cuatro clientes por app. Las de sufijo `12` programan 2.000 llegadas/s por app con 96 usuarios virtuales disponibles en cada una. `hot` corresponde al parche del preparador y `next` a Next.js.

| Bloque | Correctas/s | p95 HTTP, ms | 503 | Rechazos, % | Sin iniciar | RSS, MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| base24 | 7.859,3 | 5,68 | 0 | 0,00 | 0 | 290,3 |
| hot24 | 7.722,6 | 5,81 | 0 | 0,00 | 0 | 291,9 |
| next24 | 12.903,8 | 5,31 | 0 | 0,00 | 0 | 1.957,8 |
| next12 | 10.578,4 | 83,46 | 0 | 0,00 | 42.528 | 2.002,1 |
| hot12 | 6.588,8 | 32,93 | 158.710 | 44,52 | 3.551 | 307,6 |
| base12 | 6.361,5 | 36,95 | 164.121 | 46,23 | 4.913 | 311,7 |

El p95 HTTP incluye solo las lecturas correctas. Calculamos los rechazos sobre las peticiones que llegaron al servidor. En el bloque de Next.js a tasa fija, k6 omitió 42.528 iteraciones. Tampoco Next.js sostuvo las 12.000 llegadas/s en esas condiciones.

Sin rechazos, la [CPU por lectura](cpu.tsv) de los workers pasó de 503,59 a 506,78 µs y la del Kernel de 211,32 a 218,99 µs. A tasa fija el coste conjunto bajó de 872,08 a 844,94 µs por lectura correcta, incluido el trabajo de atender los rechazos. La [tabla por bloque](overview.tsv) recoge también la espera de CPU y la cola. Una pasada por versión no basta para atribuir esos cambios al selector.

## Cómo probar el cambio

En Linux arm64, Cranelift genera un salto indirecto para un `br_table` de dos entradas del bucle de SpiderMonkey. El [parche experimental](selector.patch) sustituye ese salto por dos comparaciones y mantiene el destino por defecto. El selector usa el índice que acaba de leer. Si necesita la segunda comparación, vuelve a leer la misma variable local sin ninguna escritura intermedia. El parche conserva la consulta dinámica de la tabla de 206 destinos y las comprobaciones de interrupción.

Para reproducir el preparador experimental `cmpHot`, aplica los dos parches en este orden en una copia de la PR. Para `cmpPrior`, aplica solo el primero.

```sh
dir=spikes/functions-performance/concurrency/k6
git apply "$dir/interpreter/interpreter.patch"
git apply "$dir/worker-cpu/selector.patch"
```

El test del preparador compara los destinos con los del motor fijado en el repositorio. La prueba de CPU usa el mismo runner que la base y un Store y una instancia nuevos en cada petición.

## Qué aportó cada cambio

El supervisor del ensayo aislado pidió 20 filas a la ruta de Hono y contestó a la acción con datos conocidos. Comprobó el nombre de la acción, el PID, el estado y el cuerpo completo. Calculamos la CPU del proceso sumando los tiempos de ejecución de los hilos en `schedstat` antes y después de cada bloque. Tras dos rondas de calentamiento rotamos el primer worker e invertimos el orden entre rondas.

En 32 rondas de 131 lecturas, sustituir solo el selector de dos entradas aumentó la CPU un 0,34 %. Dividir la tabla grande por los índices 16, 106 y 126 dio variaciones del +0,71 %, −0,31 % y −1,20 %. Mantener la consulta dinámica y comprobar ocho destinos frecuentes antes del salto indirecto, junto con el cambio del selector, redujo la CPU un 5,72 % en la mediana de las parejas.

Repetimos con el componente modificado y con un preparador que aplica el mismo cambio a cada app. La tabla muestra 48 rondas de 141 lecturas por variante. La variación es la mediana de las diferencias relativas al control de cada ronda.

| Variante | Cambios | CPU del worker, µs | Variación | Rondas con menos CPU |
| --- | --- | ---: | ---: | ---: |
| cmpBase | PR en `03f67926` | 237,42 | 0 % | |
| cmpEight | Selector y ocho destinos en el componente de la base | 225,27 | −6,32 % | 44 |
| cmpHot | Selector y ocho destinos en el preparador | 228,30 | −4,30 % | 37 |
| cmpPrior | Solo los ocho destinos en el preparador | 226,48 | −4,40 % | 38 |
| cmpCombo | Como cmpHot con `--minify-syntax` en los dos adaptadores | 228,40 | −3,44 % | 39 |

El selector adicional no mejoró el resultado de los [ocho destinos](../interpreter/README.md) al preparar otro componente. Con 200 filas, `cmpHot` gastó un 10,39 % más que `cmpBase`. Dos componentes que generamos de nuevo con el mismo ejecutable de la base también gastaron un 12,75 % y un 12,76 % más que el original en el ensayo de control de 28 rondas. Esta variación impide atribuir todo el aumento a los saltos.

El [barrido completo](worker.tsv) incluye dos variantes de la API web. `cmpShort` simplifica la construcción del cuerpo de texto y `cmpSingle` guarda una sola cadena si la cabecera tiene un valor. Juntas, en `cmpTogether`, redujeron los [pasos del intérprete](steps.tsv) de 6.002 a 5.956 y la CPU un 0,35 % en 24 rondas. `cmpMini` minifica la sintaxis de los adaptadores y `cmpBoth` añade el cambio de cabeceras a esa variante. No cambiamos el código de Hono.

## Ocho parejas con seis apps

Dos copias de las seis apps corrieron en Docker Linux arm64. Cada copia usó doce workers con un UID distinto por grupo. Después de calentar cada copia cinco segundos, k6 dirigió los 24 clientes a una sola copia durante cuatro segundos por bloque. Alternamos cuál empezaba. Las [498.541 respuestas](paired.tsv) coincidieron con las filas esperadas. Usage contó las peticiones de cada app y los doce PID de cada grupo se mantuvieron estables en las muestras.

| Medida | Base | cmpHot | Variación por pareja | Parejas con mejora |
| --- | ---: | ---: | ---: | ---: |
| CPU del worker, µs | 503,50 | 492,13 | −2,50 % | 6 |
| CPU del Kernel, µs | 211,53 | 215,69 | +2,16 % | 2 |
| CPU conjunta, µs | 714,92 | 707,82 | −1,07 % | 5 |
| Lecturas correctas/s | 7.815,9 | 7.853,2 | +0,48 % | 4 |
| p95 HTTP, ms | 5,67 | 5,62 | −0,87 % | 5 |

Cada columna resume las medianas de los bloques. Calculamos el coste conjunto sumando los dos procesos de cada bloque antes de tomar la mediana. Con seis CPU, el objetivo de 12.000 lecturas/s deja 500 µs por lectura a plena ocupación.

## Dónde ejecuta código el worker

En el [ensayo anterior](../switches/README.md), Linux atribuyó 422,59 µs por lectura a la ejecución en espacio de usuario del worker. En esta sesión, sin sondas y con 24 clientes, fueron 473,18 µs para la base y 474,58 µs para el parche. Los relojes del hilo que usamos a continuación también cuentan CPU de sistema. No sirven para repartir los 422,59 µs de otra sesión entre las fases actuales.

Para localizar el intérprete principal, tomamos muestras del contador de programa en un worker aislado de Linux arm64. Un temporizador de 131.071 ns envió señales al hilo de ejecución. Guardamos el desplazamiento solo cuando la instrucción pertenecía al código del componente compilado. El [analizador](analysis.py) busca cada desplazamiento en la tabla de símbolos de su propio ELF. El índice 6216 del módulo principal contiene la tabla de 206 destinos de [la sonda de instrucciones](../interpreter/README.md).

| Componente | Muestras dentro de Wasm | En la función 6216 | Proporción |
| --- | ---: | ---: | ---: |
| Base | 13.389 | 3.685 | 27,52 % |
| Selector y ocho destinos | 12.282 | 2.781 | 22,64 % |
| Solo ocho destinos | 11.773 | 2.601 | 22,09 % |

Cada componente atendió 9.600 lecturas medidas. La [lista de las diez funciones más frecuentes](top.tsv) incluye el denominador de cada serie. Es una distribución de muestras, sujeta al intervalo del temporizador y a cuándo Linux entrega las señales. Excluye el trabajo de Rust fuera del código compilado y las esperas en tuberías. Los auxiliares de SpiderMonkey que llama el intérprete tienen sus propios índices.

En una [segunda ejecución aislada](isolated.tsv), con el temporizador desactivado, usamos el reloj de CPU del hilo en diez puntos. La instancia de la base costó 6,61 µs de media. Serializar la entrada y resolver la función exportada costó 0,80 µs. Desde la llamada a `handle` hasta la acción pasaron 108,00 µs de CPU. Tras la acción, llegar al envío del cuerpo costó 70,71 µs. Estos dos tramos incluyen cómputo en el guest y conversiones de la interfaz Wasm. Los relojes no aíslan el salto entre Rust y Wasm.

La base dedicó 35,06 µs a destruir la instancia y su Store. Dentro de ese intervalo, el escaneo de páginas costó 6,97 µs y el recorrido y la restauración de regiones 23,25 µs. El parche copió 819.200 bytes por lectura frente a 827.392 de la base. La versión que solo cambia los ocho destinos copió los mismos 819.200 bytes.

Las [huellas SHA-256](images.tsv) permiten separar código y datos. Las tres preparaciones de la base tienen el mismo código máquina en `.text` e imágenes distintas en `.rodata.wasm`. El componente modificado `cmpEight` conserva la imagen de `cmpBase` y genera el mismo código máquina que `cmpHot`.

## Cuánta CPU consume la lectura con seis apps activas

Con 24 clientes, repetimos 16 segundos por versión con [marcas de CPU](phases.tsv) en cada lectura. El runner de diagnóstico usa la [sonda de Wasmtime](../drop/profile.patch), destruye el Store antes de enviar el resultado y adjunta los contadores en una cabecera. La comparación de caudal usa el runner sin sondas. En las 216.206 respuestas de diagnóstico k6 recibió todas las marcas.

| Tramo | Base, µs de CPU | cmpHot, µs de CPU |
| --- | ---: | ---: |
| Preparar el Store y el puente | 3,60 | 3,76 |
| Instanciar el componente | 19,49 | 20,84 |
| Codificar la entrada y buscar handle | 2,39 | 2,70 |
| Entrar en handle y llegar a la acción | 220,40 | 235,78 |
| Acción y comunicación con el Kernel | 19,68 | 20,98 |
| Volver al guest hasta enviar el cuerpo | 149,83 | 159,40 |
| Enviar el cuerpo y terminar handle | 30,29 | 32,24 |
| Validar y recoger la respuesta | 2,08 | 2,25 |
| Destruir instancia y Store | 76,98 | 85,27 |

Los dos tramos de ejecución del guest a ambos lados de la acción sumaron 370,23 µs en la base. El tiempo de espera del supervisor y el trabajo de SQLite en el Kernel quedan fuera de ese reloj. Los siguientes costes forman parte de la destrucción de la instancia. Las dos últimas filas expresan cantidades por lectura.

| Dentro de la restauración | Base | cmpHot |
| --- | ---: | ---: |
| Localizar páginas privadas | 16,45 | 20,90 |
| Recorrer y restaurar regiones | 50,77 | 53,59 |
| Escanear tablas | 1,35 | 1,59 |
| Limpiar tablas | 0,76 | 0,80 |
| Bytes copiados de la imagen | 835.584 | 839.680 |
| Regiones de memoria | 99 | 99 |

Los tiempos de la tabla son medias en µs de CPU. Todos los tramos cronometrados costaron más en la segunda ejecución, incluida la acción, cuyo código no cambió. Esa diferencia entre bloques limita lo que podemos atribuir a los saltos.

## Qué pasa con 200 filas

Con un worker aislado y la sonda de memoria, pedimos 200 filas en 2.000 invocaciones por imagen. La tabla muestra las [medianas](wide.tsv) en µs de CPU y el volumen restaurado.

| Medida | Base | Base 2 | Base 3 | cmpEight | cmpHot |
| --- | ---: | ---: | ---: | ---: | ---: |
| Antes de la acción | 104,25 | 105,29 | 101,92 | 98,71 | 97,08 |
| Después de la acción | 177,58 | 188,04 | 170,88 | 173,56 | 166,79 |
| Destrucción | 38,25 | 37,21 | 35,17 | 38,73 | 36,52 |
| Bytes copiados | 1.015.808 | 1.007.616 | 1.007.616 | 1.015.808 | 1.007.616 |
| Regiones | 96 | 97 | 97 | 96 | 97 |

Entre las tres preparaciones de la base, la cantidad copiada varió 8 KiB. Las dos que copiaron la misma cantidad difirieron en 17,17 µs después de la acción. La cantidad de bytes restaurados por sí sola no explica la variación.

## Cuánto influye el orden de arranque

Al repetir la prueba con [dos copias adicionales](duplicates.tsv) del fichero compilado original, la ventaja cambió de lado al cambiar qué worker arrancaba primero. Para cuantificarlo, arrancamos tres workers en los [seis órdenes posibles](order.tsv). Dos leyeron el mismo fichero y el tercero usó el parche. Por cada orden ejecutamos 18 rondas de 105 lecturas por proceso. Rotamos el orden de medida dentro de las rondas.

Con 20 filas y las CPU 0 a 5 disponibles, el primero de los dos controles consumió menos CPU en los seis órdenes. La mediana de la diferencia absoluta relativa al segundo fue del 15,83 %. Al fijar todo el grupo en la CPU 3, la diferencia bajó al 0,36 % y cada control ganó tres veces. Con 200 filas, la diferencia pasó del 7,83 % al 0,65 %. El experimento no identifica qué CPU física usó cada worker cuando Linux pudo elegir.

Para cada orden comparamos la mediana de CPU del parche con la media de las medianas de los dos controles. En la CPU 3, el parche ahorró un 5,87 % con 20 filas y un 2,49 % con 200 en la mediana de los seis órdenes. Ganó las seis veces en ambos tamaños. El resultado inicial con 200 filas cambió de signo. Para comparar cambios pequeños en un worker aislado conviene fijar una CPU, variar el orden de arranque y medir una copia idéntica de la base. En HTTP mantuvimos seis CPU por servicio.

En el [último control](direct.tsv) sustituimos el segundo worker idéntico por la variante anterior de ocho destinos. Repetimos los seis órdenes en la CPU 3. Con 20 filas, los ocho destinos ahorraron un 7,16 % frente a la base y la combinación del selector con los ocho destinos ahorró un 5,51 %. El selector nuevo costó un 1,96 % más frente a los ocho destinos y perdió en los seis órdenes. Con 200 filas, el selector ahorró un 0,30 % frente a los ocho destinos y ganó tres veces. Cada porcentaje es la mediana de las seis diferencias relativas entre las dos variantes indicadas.

## Aislamiento y comprobaciones

En los 24 bloques HTTP medidos, k6 validó 2.275.541 cuerpos completos, 1.570.918 de Konae. No detectó filas de otra app ni de otro usuario. Todos los errores HTTP fueron rechazos 503. Los doce PID de cada grupo se mantuvieron en las muestras. Los [recuentos por app](apps.tsv) de Usage coincidieron con las peticiones de k6, incluidos los rechazos.

En Docker Linux pasaron las seis pruebas unitarias del preparador experimental, las siete del protocolo, cinco de aislamiento del worker y tres del analizador. Entre las pruebas de aislamiento repetimos 132 invocaciones alternando escrituras en memoria, errores y lecturas posteriores. En la variante con minificación, una prueba de promesas agotó el plazo de Wizer mientras había otras compilaciones en curso. Pasó al repetirla en solitario con el mismo binario y el mismo plazo.

Para revisar las mediciones del archivo de resultados, ejecuta `python3 -B verify.py` desde la carpeta extraída. El [analizador](analysis.py) también permite regenerar solo las tablas de muestras y fases. Las [pruebas](test_analysis.py) cubren límites de símbolos, solapamientos y unidades.
