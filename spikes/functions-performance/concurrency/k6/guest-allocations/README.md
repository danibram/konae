# Objetos, propiedades y promesas en StarlingMonkey

En una lectura pública de 20 filas, el adaptador experimental ahorra cinco entradas en `NativeObject::create` y cinco en `NativeDefineProperty`. Cambiar el método `async` de la acción por `Promise.resolve` mantiene las ocho entradas en la rutina de creación de promesas. La app sigue esperando el resultado.

## Qué ejecuta una lectura

La sonda añade contadores al Wasm preparado a partir de `e7a42d4d`. Guarda los valores antes de llamar a la acción, al entregar el único bloque de respuesta y al final del enlace. Las tres columnas son incrementos. La última incluye la conversión de la cabecera de respuesta y la salida del guest.

| Función inferida | Hasta la acción | Hasta el bloque | Después | Total | Adaptador experimental |
| --- | ---: | ---: | ---: | ---: | ---: |
| NativeObject::create | 78 | 65 | 11 | 154 | 149 |
| NativeGetProperty | 98 | 98 | 14 | 210 | 209 |
| NativeDefineProperty | 93 | 20 | 5 | 118 | 113 |
| NativeObject::addProperty | 78 | 14 | 1 | 93 | 93 |
| CreatePromiseObjectWithoutResolutionFunctions | 4 | 4 | 0 | 8 | 8 |
| SavedStacks::insertFrames | 4 | 8 | 4 | 16 | 16 |

Cada contador registra entradas en una función. Varias rutinas pueden intervenir en una misma asignación. El compilador también puede integrar llamadas en el código de otra rutina. Los totales no miden bytes, objetos vivos ni tiempo de CPU.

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

El [parche de laboratorio](adapter.patch) combina cuatro cambios en el adaptador de StarlingMonkey. `cmpResolve` enlaza las funciones de Promise al preparar la imagen. `cmpContext` adelanta el contexto anónimo y dos callbacks. `cmpObject` prepara el objeto de cabecera de la respuesta. `cmpHeaders` evita arrays temporales en Headers y Response. `cmpFull` reúne los cuatro. `cmpParse` ensaya por separado el calentamiento de JSON con datos artificiales.

## Repetir el recuento

Desde este directorio, con Python 3, el siguiente comando reconstruye la [tabla de recuentos](counts.tsv) a partir de las trazas.

```sh
python3 -B counts.py traces/*.txt | cmp - counts.tsv
```

Para generar otra traza, usa `python3 -B instrument.py base.wasm count.wasm` sobre el componente portátil de prueba antes de compilarlo con el runner. La sonda comprueba el SHA-256 de la sección de código y las instrucciones de los tres puntos de medida. Está limitada al motor y a la disposición de este ensayo. Úsala solo en un supervisor de laboratorio con una acción como máximo y un único bloque de respuesta. Añade 300 caracteres al cuerpo, cuatro por contador y punto de medida. Cada carácter representa cinco bits a partir de ASCII 65. Guarda el sufijo en una línea `trace nombre sufijo` y pasa el archivo a `counts.py`. El contador se trunca a 20 bits. El ensayo toma una lectura tras dos de calentamiento en el mismo proceso, cada una en un Store nuevo.
