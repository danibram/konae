# Cuánto cuesta el selector del intérprete

En Linux arm64, Cranelift genera un salto indirecto para un `br_table` de dos entradas del bucle de SpiderMonkey. El [parche experimental](selector.patch) sustituye ese salto por dos comparaciones y mantiene el destino por defecto. El selector usa el índice que acaba de leer. Si necesita la segunda comparación, vuelve a leer la misma variable local sin ninguna escritura intermedia. El parche conserva la consulta dinámica de la tabla de 206 destinos y las comprobaciones de interrupción.

Para reproducir el preparador experimental `cmpHot`, aplica los dos parches en este orden en una copia de la PR. Para `cmpPrior`, aplica solo el primero.

```sh
dir=spikes/functions-performance/concurrency/k6
git apply "$dir/interpreter/interpreter.patch"
git apply "$dir/worker-cpu/selector.patch"
```

El test del preparador compara los destinos con los del motor fijado en el repositorio. La prueba de CPU usa el mismo runner que la base y un Store y una instancia nuevos en cada petición.
