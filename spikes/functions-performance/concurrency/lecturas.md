# Lecturas de Functions en Linux

La [prueba posterior del adaptador de StarlingMonkey](adaptador.md) mide el coste de procesar las cabeceras en las lecturas de 20 filas.

Con ocho clientes y dos workers, el Kernel pasó de 594 a 645 lecturas públicas por segundo y de 562 a 630 con sesión al devolver 200 filas. Con 20 filas domina la espera de un worker. Los cambios de serialización apenas afectan a esa carga.

## Qué cambió

El [lector de acciones](../../../kernel-rs/kernel/src/actions/execution.rs) ya comprueba el [presupuesto JSON](../../../kernel-rs/kernel/src/actions/results.rs) antes de convertir cada columna. Ahora usa ese recuento y deja de serializar otra vez cada fila para medirla. Suma el tamaño UTF-8 y los bytes adicionales de los escapes JSON. El límite sigue en 2 MiB para el array completo y 1.000 filas. El Kernel rechaza la fila 1.001 antes de convertirla.

Al [validar la respuesta](../../../kernel-rs/kernel/src/functions/invocation.rs), el Kernel descuenta los bytes que escribe el serializador sin guardar una copia del cuerpo. El [protocolo del worker](../../../kernel-rs/functions-executor/src/protocol.rs) reserva cuatro bytes para la longitud y escribe el mensaje detrás. Conserva el formato de los mensajes y el límite de tamaño. Cada lectura sigue pasando por la autorización de la app y su consulta SQLite. No hay caché de filas ni cambios en el número de workers por defecto.

En una prueba aparte con SQLite en memoria alterné las dos implementaciones de `query_rows` sobre la misma conexión. Comprobé la igualdad de los resultados antes de medir. La tabla da la mediana de ocho tandas por versión en microsegundos por consulta, incluida la construcción de las filas.

| Filas | Bytes de texto por valor | Antes | Ahora |
| ---: | ---: | ---: | ---: |
| 20 | 96 | 84,7 | 82,1 |
| 200 | 1.024 | 852,4 | 641,7 |
| 1.000 | 96 | 780,1 | 636,0 |
| 20 | 8.192 | 649,9 | 497,6 |

## Lecturas HTTP con ocho clientes

Cada celda indica lecturas por segundo y p95 en milisegundos. Para medir el efecto del código hay que comparar las dos columnas con dos workers. La columna de cuatro workers también cambia la capacidad disponible para una app.

| Filas | Acceso | Antes, 2 workers | Ahora, 2 workers | Ahora, 4 workers | Next.js |
| ---: | --- | ---: | ---: | ---: | ---: |
| 20 | Público | 2204 / 4,90 | 2158 / 5,05 | 3025 / 3,51 | 4829 / 3,26 |
| 20 | Con sesión | 2056 / 5,28 | 2138 / 5,10 | 3036 / 3,61 | 4487 / 3,35 |
| 200 | Público | 594 / 17,36 | 645 / 13,30 | 975 / 9,73 | 1465 / 9,79 |
| 200 | Con sesión | 562 / 16,53 | 630 / 14,65 | 943 / 10,91 | 918 / 14,35 |

La serie de 200 filas mejoró el caudal un 8,6 % en público y un 12,1 % con sesión. La primera serie dio un 11,2 % y un 8,8 %. El p95 público varió entre series. En la primera pasó de 15,31 a 15,84 ms y en la segunda de 17,36 a 13,30 ms. Con un solo cliente, Next.js completó 934 lecturas públicas por segundo frente a 290 de Konae con el cambio.

En las trazas públicas de 200 filas, la mediana de la fase SQLite, que incluye la conversión de filas, pasó de 550 a 335 µs. Con sesión pasó de 657 a 439 µs. En las trazas iniciales de 20 filas y ocho clientes, el Kernel esperaba 2,21 ms por un worker frente a 22 µs en SQLite y 776 µs en el handler. Con un cliente la espera bajó a 2 µs. Son medianas de fases que se solapan.

La serie `long` usó cuatro tandas de 6.000 lecturas por caso con ocho clientes. Con dos workers, el caudal público de 20 filas cayó un 2,1 % y el de sesión subió un 4,0 %. En las otras series de 20 filas el caudal público también bajó, entre un 0,9 % y un 4,2 %. Hay que vigilar ese coste en apps que devuelven pocas filas. Next.js superó a las tres configuraciones de Konae en las dos lecturas pequeñas de la serie larga.

Con el mismo código, pasar de dos a cuatro workers aumentó el caudal un 40 % en público y un 42 % con sesión. La suma del RSS de los workers pasó de 54,5 a 107 MiB. Esa suma cuenta páginas compartidas varias veces. Probaría `KONAE_FUNCTIONS_APP_SLOTS=4` cuando una app concentra el tráfico. Mantendría dos con varias apps activas porque el ajuste se aplica a todas y comparten el límite global. Esta prueba mide una sola app y no permite inferir el efecto sobre sus vecinas.

En una compilación de diagnóstico añadí temporizadores dentro del worker. Para las 20 filas públicas con ocho clientes medí 143 µs de inicialización, 212 µs entre el inicio de la invocación y el intercambio con el Kernel, 119 µs en ese intercambio y 205 µs desde entonces hasta obtener la respuesta. El siguiente paso es perfilar el trabajo de JavaScript antes y después de la acción. Los temporizadores quedaron fuera de los binarios comparados.

## Verificación

Pasaron 170 pruebas seleccionadas. Incluyen los límites de filas y bytes, escapes JSON, texto inválido, BLOB, el protocolo, las transacciones HTTP, el aislamiento entre peticiones y la identidad después de exportar e importar la app. Las pruebas de integración con el worker real usaron el control de memoria de desarrollo. Las mediciones HTTP usaron el modo Linux con usuario separado para los workers.

## Cómo se midió

Docker sobre Linux arm64 con nueve CPU virtuales, Rust 1.91.1 en release y el runner Wasm. El Kernel se ejecutó con UID 10001 y los workers con UID 10002. Usé ocho workers globales, ocho admisiones y una app activa. Next.js 16.4.6 se ejecutó con Node 26 en modo de producción. Cada servidor se ejecutó por separado en el mismo contenedor, sin red externa, con HTTP local y conexiones persistentes.

Usé la app de referencia de `spikes/functions-next` del commit `a72833ed` con Hono 4.13.13, la misma función de lectura y una copia de las bases de datos para Next.js. SQLite en WAL tenía 12.544 filas, 256 por ámbito, con 48 cuentas sintéticas y un ámbito público. La consulta ordena por id y devuelve 20 o 200 filas. El relleno por valor pasó de 96 a 1.024 bytes en el segundo caso. El cliente comprobó el 401 sin sesión, rotó las cuentas y verificó las filas de cada respuesta. El tiempo total incluye esa verificación. La latencia individual termina al recibir el cuerpo.

El [TSV](lecturas.tsv) recoge el caudal mediano por tanda, percentiles sobre las peticiones agrupadas y el caudal de cada tanda en orden. `base` es el árbol de trabajo con el [reparto de workers](reparto.md) anterior a esta optimización. `light` añade el cambio y el sufijo `4` sube el límite por app a cuatro. `next` identifica Next.js.

Alterné servidores e invertí el orden de los casos en turnos impares. Descarté 48 lecturas de calentamiento por caso con 20 filas y 16 con 200. Las series `normal` y `wide` comparan las dos versiones en cuatro tandas de 750 y 60 lecturas por caso. `repeat` y `compare` añaden Next.js y cuatro workers en seis tandas de 750 y cuatro de 100, respectivamente. `slots` es la exploración previa al cambio. Las trazas se midieron aparte.
