# Conversiones UTF-8 en C++ dentro de StarlingMonkey

El [parche de ComponentizeJS](codec.patch) añade dos funciones privadas al objeto de memoria del adaptador. `decodeUtf8` valida el intervalo y crea una cadena de SpiderMonkey a partir de los bytes de la instancia. `encodeUtf8` calcula la longitud en bytes, reserva el destino con `cabi_realloc` y escribe allí. Vuelve a obtener la cadena lineal después de reservar por si el recolector la ha movido. Una cadena vacía conserva el par de puntero 1 y longitud 0.

El [parche del generador de enlaces](bindings.patch) usa esas funciones para las cadenas de las llamadas síncronas del worker. Así se evita construir una vista de memoria en JavaScript al entrar y copiar desde un `Uint8Array` temporal al salir. Los metadatos de la petición, las acciones y la respuesta siguen en JSON. La firma de `handle`, la lista de importaciones y el canal de bytes de los cuerpos no cambian.

## Cómo reconstruir el prototipo

Usa copias desechables de los fuentes en Linux. El preparador normal exige el hash del motor publicado. Los parches solo se aplican al banco de pruebas.

1. Sigue las [instrucciones del experimento de heap](../../engine/README.md) para obtener ComponentizeJS 0.21.0 con el submódulo StarlingMonkey 0.3.0. Aplica solo `checkpoint.patch` y `streaming.patch`. El motor recompilado cambia la ubicación de las instrucciones del recolector. Los controles recompilados y los candidatos usan el mismo punto de recolección cada 32 operaciones.
2. En la raíz de ComponentizeJS aplica `git apply /ruta/a/native/codec.patch`. Para medir el control recompilado omite este paso y el parche del generador.
3. En la raíz de Konae aplica `git apply spikes/functions-performance/concurrency/k6/native/bindings.patch`. Para medir las funciones instaladas sin invocarlas, omite solo este paso.
4. Construye el motor en la raíz de ComponentizeJS con CMake 3.31.6. Reserva directorios de salida separados por variante.

```sh
mkdir -p lib
cmake -B build -DCMAKE_BUILD_TYPE=Release
cmake --build build --parallel 6 --target starlingmonkey_embedding
sha256sum lib/starlingmonkey_embedding.wasm
```

5. En la copia temporal de `kernel-rs/functions-prepare/build.rs` apunta `engine` al archivo generado y fija su SHA-256 en la comprobación correspondiente. Conserva el resto de comprobaciones. Compila el preparador con `cargo build --release --locked` en su directorio, con las dependencias de `KONAE_STARLING_TOOLS` del [Dockerfile](../../Dockerfile).
6. Coloca el preparador en un directorio con los mismos binarios Linux de `kernel` y `konae-functions-runner-wasm` para cada variante. Exporta la ruta como `BENCH_BINARIES`. Usa los [comandos de k6 con mimalloc](../README.md) para `--worker-counts` y `--target-rps 12000 --target-slots 2`. El banco estándar mide 180 segundos por configuración de workers y 30 segundos a tasa fija.

El prototipo pasa punteros de la memoria lineal solo entre funciones internas. El límite superior de la memoria no acredita por sí solo la procedencia de un puntero. Antes de distribuir el motor habría que revisar que la app nunca pueda invocar esas funciones con direcciones elegidas por ella, y fijar y verificar los binarios para cada plataforma.
