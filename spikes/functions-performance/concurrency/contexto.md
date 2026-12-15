# Cuánto cuesta preparar una lectura de 20 filas en JavaScript

El [parche experimental](contexto.patch) redujo un 3,01 % el tiempo del worker en la prueba de confirmación. Al medir HTTP con ocho peticiones en vuelo, el cambio mediano del caudal quedó entre −1,97 % y −0,20 % en cuatro comparaciones con tandas cortas. Mantengo el adaptador de `9b02f160`. El commit `2879dcd5` amplía el contrato de prueba de StarlingMonkey y deno_core.

El experimento incluye 259.200 lecturas HTTP con Next.js y 147.456 entre las dos versiones de Konae. Todas devolvieron los datos esperados. Para probar la candidata en una copia de la PR, aplica `git apply spikes/functions-performance/concurrency/contexto.patch` en la raíz y vuelve a compilar el preparador.

## Coste dentro del worker

Preparé el mismo export de Hono con cada variante. En Docker Linux arm64, un cliente de Rust mantuvo vivo un proceso por componente y alternó el orden de las llamadas. Cada petición creó un Store y una instancia nuevos. El cliente respondió a la acción `public.read` con 20 filas fijas, comprobó el estado 200 y comparó el cuerpo completo. El reloj incluye IPC y procesamiento de la acción simulada. Excluye la compilación, HTTP, SQLite y autenticación.

El [TSV del worker](contexto-worker.tsv) reúne 79.064 invocaciones medidas en cinco series. Cada serie descarta dos bloques de calentamiento por variante. Las columnas de tiempo muestran las medianas de los estadísticos de cada bloque. El cambio compara los tiempos medianos dentro de cada ronda y toma la mediana de esos porcentajes.

### Cuánto podría ahorrar cada paso

En 24 rondas de 101 invocaciones por variante sustituí una parte del adaptador por el mínimo que dejaba pasar esta lectura. Estos controles omiten requisitos del contrato y solo permiten estimar el coste. Los resultados se solapan y cada cambio altera la disposición de la imagen inicial.

| Variante | Qué cambia frente a la referencia | Mediana, µs | Tiempo por pares |
| --- | --- | ---: | ---: |
| ref | Ejecuta el adaptador de `9b02f160` | 609,94 | |
| request | Entrega al handler la entrada sin construir Request | 583,60 | −4,30 % |
| url | Prescinde de normalizar la URL de Request | 608,19 | −0,56 % |
| context | Conserva la llamada a la acción y omite el actor, la congelación y los clientes | 604,17 | −1,31 % |
| headers | Sustituye la recogida y validación de cabeceras por un valor fijo | 576,67 | −5,44 % |
| response | Fija también las cabeceras y envía la cadena del cuerpo directamente | 547,19 | −10,47 % |
| warm | Crea una petición y una respuesta sintéticas al preparar la imagen | 604,98 | −0,87 % |

### Qué conserva la candidata

La variante `final` recorre por índice los pares que devuelve `Object.entries` cuando las cabeceras llegan como objeto. Los iterables siguen pasando por su iterador. Al emitir una sola cabecera obtiene la única clave del Map sin ordenar. Si hay varias, conserva el orden alfabético. Sigue combinando los valores repetidos y emite cada `Set-Cookie` por separado. El adaptador solo prepara clientes de módulos si el Kernel ha enviado operaciones. Cada invocación conserva su propio actor, acciones y límites de respuesta.

La serie `simple` compara dos formas de tratar una sola clave. `plain` devuelve enseguida el único par cuando solo hay un valor. `single` conserva el recorrido común y evita llamar a `join` cuando solo hay un valor. `lean` combina `plain` con los cambios del constructor y del contexto. Descarté el retorno temprano porque un iterador de cookies puede seguir leyendo valores que la app añade después de la primera entrega.

La serie `direct` prueba otro diseño. El adaptador lee el Map privado de Headers si la colección conserva sus métodos originales y solo contiene un valor. `combined` añade el constructor y el contexto. Este diseño exige pasar más información entre el preparador y el adaptador. Ninguna de sus dos variantes superó a `lean` en la mediana de esa serie.

En la primera comparación de `final`, Docker también construía la imagen HTTP de la segunda app. La candidata ganó 33 de 48 rondas y redujo el tiempo mediano por pares un 2,40 %. Repetí la prueba sin compilaciones, con el orden inicial invertido y 151 llamadas por bloque. Ganó 62 de 72 rondas. La mediana pasó de 642,29 a 620,31 µs, un 3,01 % menos al comparar cada par. El [contador de segmentos](../../../kernel-rs/functions-prepare/examples/snapshot-size.rs) midió 3.990.358 bytes activos frente a 3.977.984 de referencia. La copia inicial creció 12.374 bytes, un 0,31 %.

## Lecturas HTTP en Docker

El cliente mantuvo ocho peticiones en vuelo contra una app. Konae usó cuatro workers con UID 10002 por servidor. Verifiqué las huellas SHA-256 del Kernel y el runner comunes, de los dos preparadores y de los componentes en cachés independientes. Next.js 16.4.6 corrió en producción con Node 26.0.0 y un proceso. Ambos ejecutaron la misma lógica con Hono 4.13.19 y TrieRouter. Las bases SQLite tenían los mismos datos iniciales. La ruta privada alternó 48 cuentas. El cliente comprobó el 401 sin sesión y las 20 filas esperadas en cada éxito.

La [comparación con Next.js](contexto.tsv) rota el orden de los tres servidores e invierte el de los accesos. Cada celda de caudal resume 18 tandas de 1.200 lecturas tras 48 calentamientos por tanda. El p95 agrupa las 21.600 latencias por celda. La segunda app añade las [cuatro cabeceras del experimento anterior](cabeceras.md#qué-medí) y el cliente comprueba sus valores en cada respuesta.

| Respuesta | Variante | Públicas/s | p95, ms | Con sesión/s | p95, ms |
| --- | --- | ---: | ---: | ---: | ---: |
| Sencilla | Referencia | 2.644 | 5,21 | 2.577 | 5,50 |
| Sencilla | Candidata | 2.585 | 5,46 | 2.539 | 5,38 |
| Sencilla | Next.js | 4.515 | 3,59 | 4.082 | 4,24 |
| Cuatro campos extra | Referencia | 1.396 | 15,09 | 1.503 | 13,25 |
| Cuatro campos extra | Candidata | 1.668 | 9,72 | 1.733 | 10,99 |
| Cuatro campos extra | Next.js | 1.721 | 12,91 | 2.227 | 18,12 |

Al comparar el caudal de la candidata con Next.js en cada ronda, la mediana de los cocientes fue del 56,3 % en público y del 61,1 % con sesión para la respuesta sencilla. Con cuatro campos extra dio el 83,3 % y el 83,5 %. La velocidad de Next.js en la segunda serie osciló entre 873 y 4.591 lecturas públicas por segundo. Las condiciones cambiaron demasiado para atribuir la diferencia entre series a las cabeceras.

Frente a la referencia de Konae, la candidata perdió un 7,13 % en público y un 10,06 % con sesión en la primera serie por pares. Con más campos ganó un 18,22 % y un 8,47 %. Estas cifras comparan cada par de tandas dentro de una ronda. Dividir las medianas de la tabla da otro resultado.

## Qué pasa al acortar las tandas

En la [prueba de contraste](contexto-pares.tsv), un solo proceso de Node conservó las conexiones con los dos Kernels. Cada ronda alternó cuatro tandas en orden ABBA o BAAB, con A como referencia y B como candidata. Para cada tipo de acceso medí 48 rondas, 24 en cada orden. En cada tanda descarté 16 lecturas y medí 192 con ocho clientes. Calculé el caudal de cada versión dividiendo 384 peticiones por la suma de las dos duraciones y el p95 sobre las 384 latencias. La tabla muestra las medianas de las rondas.

| Respuesta | Acceso | Caudal por pares | Rondas ganadas | p95 de referencia, ms | p95 de candidata, ms |
| --- | --- | ---: | ---: | ---: | ---: |
| Sencilla | Público | −1,97 % | 22/48 | 9,04 | 9,18 |
| Sencilla | Sesión | −0,20 % | 24/48 | 10,14 | 9,93 |
| Cuatro campos extra | Público | −0,30 % | 24/48 | 5,38 | 5,24 |
| Cuatro campos extra | Sesión | −1,29 % | 21/48 | 5,33 | 5,74 |

Cuando la referencia abrió la ronda, el cambio mediano de caudal quedó entre +0,64 % y +2,95 % según el caso. Cuando abrió la candidata, quedó entre −4,73 % y −1,84 %. Las cuatro comparaciones cambiaron de signo con el orden. Para las lecturas públicas con cabeceras extra, el tiempo de CPU de los workers por petición bajó un 5,56 % por pares. Ese ahorro merece otra prueba a una tasa de llegada fija, que permita comparar CPU y latencia con la misma cantidad de trabajo por segundo.

## Contrato de las cabeceras

El [caso común](../../../kernel-rs/functions-runner/tests/fixtures/function-contract.js) comprueba qué recibe la app al recorrer una sola cabecera después de modificarla. También comprueba que dos nombres que solo difieren en las mayúsculas se combinen antes de `x-z` y que las dos cookies sigan separadas. Los dos motores pasaron estas comprobaciones con el adaptador de referencia. La candidata también las pasó en StarlingMonkey.

En una prueba aparte sobre Node en Linux comparé las clases Headers de las dos versiones con los mismos objetos, listas de pares e iteradores. Las 12.000 comparaciones coincidieron, incluidos 3.291 rechazos. La prueba del worker comprobó el cuerpo y el estado. Las variantes de diagnóstico que fijan las cabeceras no sirven para verificar el contrato.
