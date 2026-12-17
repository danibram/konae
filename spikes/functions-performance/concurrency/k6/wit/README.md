# Registros WIT en StarlingMonkey

Este experimento cambia la firma de `handle` entre el componente y el runner de StarlingMonkey. El preparador y el runner deben compilarse juntos. La versión publicada del contrato y el formato de la caché siguen intactos. Usa un directorio de datos nuevo para cada variante y descarta los componentes después de medir.

[El adaptador](typed.patch) pasa URL, método, pares de cabeceras, actor y operaciones en un registro. Otro registro devuelve el estado HTTP y los pares de cabeceras en orden. Los cuerpos cruzan por los canales de bytes habituales. Los argumentos de las acciones y sus resultados siguen en JSON porque su forma depende de la app.

[El validador para el banco](validator.patch) admite los tipos `request-meta` y `response-meta` solo si coinciden los nombres, el orden y los tipos de todos sus campos. Comprueba la firma de `handle` según los registros presentes. Mantiene la lista de interfaces de host permitidas. Las cuatro variantes usan el mismo Kernel experimental.

## Repetir la prueba

En una copia limpia de la rama, aplica el validador para medir la referencia JSON. Aplica también el adaptador para medir ambos registros. Ejecuta cada prueba en una salida vacía desde la raíz del repositorio. El banco necesita nueve CPU de Linux. Para usar mimalloc en el Kernel, sigue los [pasos de preparación](../README.md) y exporta `BENCH_MIMALLOC` con la ruta absoluta de la biblioteca.

```sh
k6=spikes/functions-performance/concurrency/k6
git apply "$k6/wit/validator.patch"
bash "$k6/docker.sh" /tmp/json-reads --worker-counts
bash "$k6/docker.sh" /tmp/json-rate --target-rps 12000 --target-slots 2
git apply "$k6/wit/typed.patch"
bash "$k6/docker.sh" /tmp/wit-reads --worker-counts
bash "$k6/docker.sh" /tmp/wit-rate --target-rps 12000 --target-slots 2
```

El banco estándar ejecuta las lecturas con varias configuraciones de workers durante 180 segundos cada una. Compara la fila de doce workers con mimalloc. La prueba a tasa fija dura 30 segundos y devuelve un código de error si hay rechazos, datos incorrectos o iteraciones sin iniciar.
