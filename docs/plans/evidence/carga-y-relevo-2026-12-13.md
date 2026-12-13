# Lecturas durante escrituras y cambios de proceso

El 13 de diciembre de 2026 probé un binario optimizado en macOS, con dos hilos de Tokio para la prueba de carga y MinIO local. El intermediario añade 30 ms por operación S3 durante la carga y el reinicio. El SHA-256 del candidato fue `d4984fb8a3dba09ef895bec1310624d92512cb83813e752bc5bd4afb26f531bc`.

## Cuánto esperó la segunda app

La primera app escribe o transfiere archivos privados de 32 KiB y 1 MiB. La segunda recibe 500 lecturas autenticadas por fase, una cada 25 ms. El tiempo empieza cuando toca enviar la petición. Cada escala tuvo una ejecución y ninguna superó el límite de retraso del generador. Todas las cifras de la tabla son milisegundos.

| Apps adicionales | Actividad de la primera app | p50 | p95 | p99 | Máximo |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | En reposo | 1,162 | 6,445 | 20,193 | 38,991 |
| 1 | Un escritor | 4,856 | 6,365 | 7,336 | 10,713 |
| 1 | Ocho escritores | 3,754 | 5,752 | 6,366 | 9,727 |
| 1 | Subidas y descargas | 2,770 | 5,920 | 6,467 | 7,183 |
| 100 | En reposo | 5,649 | 7,265 | 8,744 | 45,446 |
| 100 | Un escritor | 4,998 | 6,666 | 8,868 | 15,982 |
| 100 | Ocho escritores | 2,432 | 6,035 | 7,257 | 35,185 |
| 100 | Subidas y descargas | 2,277 | 6,078 | 7,125 | 15,130 |

El control optimizado con SHA-256 `da3023c657f921634b4af0bd981ea1512084449387e48b6342620cc2cc343004` también cumplió el límite de p95 en su última ejecución con una app adicional. El p99 permitió distinguir las esperas largas. Con un escritor, ocho y transferencias, el control midió 50,673, 35,466 y 42,297 ms. El candidato midió 7,336, 6,366 y 6,467 ms. La comparación de una ejecución por binario no estima la variación entre tandas.

En el ensayo instrumentado anterior, el p99 de la comprobación final con un escritor alcanzó 41,330 ms. Al anticipar la comprobación en las apps con tráfico, esa fase midió 0,166 ms con una app adicional y 0,217 ms con cien. [La decisión de almacenamiento](../../adr/0018-s3-holds-the-confirmed-sqlite-history.md) explica cuándo se conserva el plazo original.

## Qué ocurrió al reiniciar

Los tiempos parten del inicio del proceso y son acumulados. La prueba compara todas las filas por usuario antes y después del reinicio y cuenta los intentos por clave para detectar repeticiones.

| Apps adicionales | Proceso listo | Primera lectura | Ambas apps leídas | Escrituras confirmadas | GET de S3 | Bytes enviados en PUT |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 740 ms | 1.183 ms | 1.640 ms | 394 | 32 | 52.291 |
| 100 | 964 ms | 1.416 ms | 1.859 ms | 411 | 32 | 1.080.885 |

En ambas ejecuciones hubo cero peticiones a las apps dormidas y cero descargas de instantáneas, segmentos o adjuntos durante la reapertura y verificación. Crecieron los bytes enviados a S3 en ese intervalo. El recuento de peticiones por sí solo no mide el coste de aumentar el catálogo.

## Qué cubrió el relevo

En 30 cambios del mismo binario con puerto heredado hubo 135 lecturas y 61 escrituras confirmadas, incluidas 30 enviadas entre procesos. Desde el inicio del cierre hasta comprobar la escritura en cola y la lectura autenticada, el p95 fue de 1.896 ms y el máximo de 2.843 ms. La lectura más lenta tardó 2.542 ms y la escritura más lenta, 2.682 ms.

En una prueba aparte, el binario de control, el candidato y de nuevo el control escribieron una fila cada uno. Las dos transiciones conservaron la sesión. Los tres pasos comprobaron las páginas, los permisos del adjunto y las filas previas.

Para repetir la prueba, sigue [la guía de carga](../../operate.md#measure-two-apps-on-the-same-writer) con `--enforce` y los dos valores de `--dormant`. Para los relevos, usa [traffic-restart.py](../../../tests/smoke/traffic-restart.py) con `--cycles 30` dentro de `with-minio.py`. La promoción requiere [el ensayo de las imágenes instaladas](../../operate.md#supervise-a-kernel-update), las repeticiones a tres escalas y la prueba del supervisor y el proxy reales. Estas mediciones locales no autorizan un despliegue.
