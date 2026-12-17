# Por qué salió cada worker durante la prueba de KF-06

En 45 segundos con 12.000 llegadas/s, los doce procesos de Konae conservaron sus PID. Los 247.010 rechazos HTTP 503 ocurrieron con todos los workers vivos. El supervisor cerró los doce por inactividad al retirar la carga. Configuramos cinco segundos de inactividad para observar ese cierre.

Acortamos el plazo de petición en otra tanda para provocar cancelaciones sin detener procesos. Con 50 ms de plazo, el supervisor conservó el proceso en 19 invocaciones que agotaron su tiempo. En 17 tuvo que esperar un mensaje terminal, que llegó dentro de los 100 ms de gracia. En las otras dos ya estaba sincronizado. Los 41 HTTP 504 cuentan peticiones, incluidas las que pueden agotar el plazo antes de invocar al worker. El registro del supervisor solo cubre la ejecución en el proceso.

El [PID 1366](events.tsv) reprodujo la carrera de [KF-05](../recovery/README.md) con tráfico de k6. Mientras esperaba la confirmación, el supervisor recibió una operación y un milisegundo después recibió la cancelación. El mismo PID intervino en otra cancelación seis milisegundos más tarde. Solo se retiró al quedar inactivo. Este caso confirma que la carrera existe en carga sin pausas. Los datos históricos carecen de la traza necesaria para saber cuántas bajas tuvieron esa causa.

| Plazo | Duración | HTTP 200 correctos | HTTP 503 | HTTP 504 | Sin iniciar | Bajas en carga | Última de seis lecturas tras la carga |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 s | 45 s | 283.431 | 247.010 | 0 | 9.564 | 0 | 4,41 ms |
| 50 ms | 20 s | 112.648 | 121.972 | 41 | 5.344 | 0 | 2,75 ms |

Las [mediciones por app](load.tsv) cuentan desde el lanzamiento paralelo de seis lecturas públicas tras terminar k6 y cuadrar Usage. Incluyen el coste de arrancar los hilos del cliente. El banco verificó las 20 filas de cada respuesta y rechazó el acceso privado sin sesión. Usage registró exactamente las 530.441 y 234.661 peticiones enviadas. No hubo filas incorrectas ni retiradas por memoria o protocolo.

## Control con pausas

Repetimos el ensayo de recuperación de KF-05 con la traza activa, 24 clientes y un segundo de plazo. Una pausa del Kernel de 1,08 s produjo 15 HTTP 504 sin bajas. Cada app registró un éxito en los primeros 16 ms tras reanudar el Kernel. Al detener los doce workers durante 1,35 s, los doce agotaron el plazo de confirmación y el supervisor los sustituyó. Hubo 24 HTTP 504. Los doce sustitutos ya estaban presentes antes de reanudar los PID originales. Las seis apps registraron un éxito en el primer milisegundo tras la señal. Este intervalo no mide el tiempo de arranque de los sustitutos.

## Reproducción en Linux

El [parche de diagnóstico](trace.patch) se aplica en una copia de la PR en `ae634df6`. Registra hora en milisegundos, PID, tipo de evento y una causa de una lista fija. Las pruebas de rendimiento utilizan binarios sin este parche. La causa `memory_limit` recoge el rechazo del supervisor por RSS o por el contador de memoria del cgroup. Un fallo de lectura del proceso sin evidencia de falta de memoria queda como `worker_io`.

Compila el Kernel de diagnóstico en modo release y móntalo en `/bench/trace` junto a los binarios Linux del [banco de k6](../README.md). Coloca el preparador y el runner en `/bench/cmpRelease` y la biblioteca de mimalloc en `/probe/libmimalloc.so.2`. Dentro del contenedor sin red, usa el mismo usuario y permisos del banco. Monta esta carpeta en `/turnover` y el directorio de los scripts de k6 en `/probe`. El primer ensayo prepara las seis apps si faltan en `/tmp/test`.

```sh
export PYTHONPATH=/probe
python3 -B /turnover/turnover.py normal 1000 45 /bench/trace /bench/cmpRelease
python3 -B /turnover/turnover.py tight 50 20 /bench/trace /bench/cmpRelease
python3 -B /turnover/check.py /results /results
```

El verificador reconstruye los PID vivos a partir de cada alta y baja y compara el conjunto con Linux después del calentamiento, la carga, las seis lecturas y la espera en reposo. También contrasta los contadores de k6 y Usage por aplicación.
