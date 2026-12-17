# Cuánto cuesta el selector del intérprete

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
