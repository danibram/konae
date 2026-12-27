# Latencia de escritura con confirmación en S3

El experimento del 27 de diciembre de 2026 probó si una escritura pequeña podía ahorrar una petición a S3 sin adelantar la respuesta al cliente. En MinIO, con 75 ms de retraso por PUT, la mediana bajó de 174 a 90 ms. En Scaleway probamos variantes del prototipo. **No medimos la versión 0.31.0 contra el prototipo en Scaleway.**

El prototipo partía de un árbol local con cambios sobre `2d89a12d`, anterior a la [distribución por app](../../adr/0027-each-app-has-one-folder-in-the-bucket.md). Guardaba el último tramo del WAL dentro de la cabecera cifrada de la base de negocio. Admitía hasta 128 KiB antes de comprimir y 16 KiB tras comprimir con Zstandard. Al superar un límite, subía el segmento por separado. El Kernel esperaba la confirmación de la cabecera en ambos casos.

## Cuánto cuesta el segundo PUT

[Las muestras de MinIO](confirmed-writes-minio-2026-12-27.jsonl) comparan dos binarios de depuración en cinco rondas alternas. El proxy añadió el retraso a cada PUT del segmento y de la cabecera de la app. Cada fila resume 50 peticiones individuales.

| Retraso por PUT | Publicación | PUT de la app | Mediana | p95 |
| --- | --- | ---: | ---: | ---: |
| 0 ms | Segmento separado | 100 | 9,56 ms | 10,82 ms |
| 0 ms | Tramo en cabecera | 52 | 9,54 ms | 13,36 ms |
| 75 ms | Segmento separado | 100 | 173,55 ms | 181,22 ms |
| 75 ms | Tramo en cabecera | 51 | 89,60 ms | 97,72 ms |

Sin retraso añadido las medianas coincidieron dentro de la variación de las rondas. Con 75 ms, 49 de las 50 peticiones del prototipo evitaron el segundo PUT.

## Qué ocurrió en Scaleway París

El cliente y el Kernel compilado en `release` corrieron en el mismo Mac ARM64. El Kernel usó HTTPS, dos hilos de Tokio, una concesión de escritura de 60 segundos y una ventana de verificación de 5 segundos. El cliente midió desde la petición HTTP autenticada hasta la respuesta completa. La app insertó una fila pequeña por petición con una clave única. El tiempo excluye la red entre un usuario y el servidor de producción.

En [las muestras por petición](confirmed-writes-2026-12-27.jsonl), `current` designa el prototipo con el tramo en la cabecera y sin espera añadida. En las tres series, sus 300 escrituras individuales dieron una mediana de 88 ms y un p95 de 231 ms. Las 720 peticiones en ráfagas dieron 253 y 518 ms. Las 390 consultas posteriores dieron 5,8 y 7,5 ms.

| Serie | Variante | Individual p50 / p95 | En ráfaga p50 / p95 |
| --- | --- | ---: | ---: |
| 1 | Prototipo | 112 / 245 ms | 308 / 558 ms |
| 1 | Espera de 3 ms | 86 / 244 ms | 161 / 389 ms |
| 1 | Límite de 256 KiB | 78 / 212 ms | 211 / 456 ms |
| 2 | Prototipo | 83 / 187 ms | 215 / 424 ms |
| 2 | Espera de 3 ms | 87 / 212 ms | 223 / 414 ms |
| 3 | Prototipo | 82 / 236 ms | 250 / 518 ms |
| 3 | Espera de 10 ms | 104 / 237 ms | 214 / 386 ms |

Cada serie alternó el orden de las variantes durante cinco rondas. Cada variante recibió 20 escrituras individuales y seis ráfagas de ocho por ronda. El p95 usa la muestra de posición `ceil(0,95 × n)` en orden ascendente. Las ocho respuestas pueden compartir una confirmación. El cliente comparó las claves tras cada escritura individual o ráfaga. Otra cuenta leyó cero filas al final. Las 2380 escrituras medidas terminaron sin errores.

Para repetir el cálculo, selecciona los registros `s3-1`, `s3-2` o `s3-3` de `run` y excluye el calentamiento `trial: 0`. Agrupa por `side`. Cada lista `ms` contiene una u ocho duraciones. `read` mide la consulta posterior. `grouped` y `window10` añaden 3 y 10 ms al inicio del primer lote. `larger` duplica el límite sin comprimir. Excluye `control`, que mide PUT directos desde otro cliente, y los ensayos locales `minio` y `local10`.

## Qué conservamos

La ventaja de 3 ms desapareció al repetir con conexiones nuevas y el orden inicial invertido. Con 10 ms, la petición más lenta de la ráfaga tardó menos en 25 de 30 pares. La mediana de la petición más rápida de cada ráfaga subió de 108 a 213 ms. También aumentó la espera de quien guardó una sola fila. El límite de 256 KiB permitiría escribir cabeceras que el lector del prototipo de 128 KiB rechaza. Ninguna de estas variantes cambia los valores predeterminados del Kernel.

En la primera serie, el control de recuperación buscó SQLite antes de abrir la app y no llegó a verificar las filas. En la tercera, tras parar ambos procesos y dejar caducar las concesiones, cada binario abrió su app desde S3 en un directorio vacío con `kernel rebuild --app probe --sources-out <directorio-nuevo>`. Los dos recuperaron las 341 filas, incluida la de calentamiento. SQLite devolvió `ok` en `PRAGMA integrity_check`. Al terminar comprobamos que los prefijos de prueba no contenían objetos ni versiones.

En MinIO, seis restauraciones de copias clásicas y v3 recuperaron las tres filas del momento elegido y excluyeron las posteriores. El lector anterior solo se probó tras cerrar el tramo activo. Una cabecera activa con el formato nuevo impide volver directamente al lector anterior. Estas pruebas no cubren los [puntos de restauración del diseño actual](../../adr/0028-a-restore-point-names-what-the-bucket-already-holds.md). Los [pasos de integración](../durable-database.md#reduce-the-cost-of-a-confirmed-write) incluyen la vuelta atrás, el barrido y la verificación sin escrituras.
