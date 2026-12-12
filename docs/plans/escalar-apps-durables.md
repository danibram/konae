# Escalar las apps durables de Konae

Propuesta del 11 de diciembre de 2026, revisada el 12 de diciembre sobre `2d89a12d`. El primer objetivo es que añadir apps sin tráfico cueste espacio en el catálogo y en S3, pero ningún escritor SQLite residente ni renovación periódica por app. El segundo es poder recuperar una de esas apps, incluso después de perder el disco. Repartir las apps entre nodos viene después, cuando la carga de las activas lo justifique.

El cierre por inactividad cubre el modo local y el almacenamiento de instalación con `KONAE_STORAGE_*`. La unidad de trabajo es una app con sus cuatro bases, sus archivos y la revisión publicada. La instalación conserva `konae.sqlite`, su configuración y sus credenciales. Exportar e importar siguen llevando las cuentas, las filas y las reglas de acceso de la carpeta con las exclusiones de seguridad de ADR-0008. Las decisiones siguientes son propuestas para enmendar los ADR antes de implementarlos. [Exportación](../adr/0008-an-app-leaves-by-export-and-returns-by-import.md) · [Historia confirmada](../adr/0018-s3-holds-the-confirmed-sqlite-history.md) · [Apertura bajo demanda](../adr/0018-s3-holds-the-confirmed-sqlite-history.md#open-apps-on-demand) · [Copias](../adr/0021-historical-copies-run-per-app-in-object-storage.md) · [Nodos](../adr/0022-control-plane-and-sharded-kernel-nodes.md)

## Estado y orden de ejecución de la revisión

**Una app sin trabajo queda guardada como archivos.** La instalación conserva
los datos de encaminamiento y un único temporizador de limpieza. Pasados
`KONAE_APP_IDLE_SECONDS` (60 segundos por defecto) sin uso, el siguiente
repaso libera los recursos ociosos. Se comprueba cada cinco segundos como
máximo en condiciones normales. Una operación en curso conserva su acceso.
Una visita, una tarea vencida o una operación del owner puede despertar la app.

| Modo | Qué persiste | Qué se libera |
| --- | --- | --- |
| Disco local | Carpeta de la app, cuentas, reglas, SQLite, archivos y build | Conexiones de datos, Functions e identidad devueltas al pool. Los workers inactivos y los descriptores del código preparado también caducan. |
| Instalación con S3 | Cuatro historias SQLite confirmadas, corte de la app, fuentes y objetos. El build puede requerir reconstrucción. | Tras acabar la última operación se drena Usage, se cierran los cuatro escritores y se liberan los leases propios. Dormir conserva la caché en disco. |
| Instalación compartida | Catálogo, servicios y próximos vencimientos | El temporizador recorre recursos residentes. No consulta cada app dormida ni renueva sus leases. Las copias programadas sí leen los objetos necesarios. |

### Caché de SQLite con S3

SQLite trabaja en disco mientras la app está activa. Cada escritura se confirma
en S3 durante la operación. Al cerrar limpiamente, Konae mueve las bases
cerradas a un directorio privado y autentica la huella de cada imagen junto
con la historia confirmada. La caché incluye datos sensibles. El índice se
reconstruye una vez al arrancar y se actualiza al retirar o devolver una base.

| Al despertar | Trabajo necesario |
| --- | --- |
| Misma instantánea y mismo tramo final del WAL | Verificar la huella local y la cabeza remota. Abrir sin descargar la historia SQLite. |
| Misma instantánea y WAL posterior | Seguir los segmentos hasta el objeto exacto de la última confirmación local. Aplicar los nuevos en orden sobre una imagen temporal. |
| Base ausente, alterada, historia divergente o instantánea nueva | Reconstruir esa base desde la instantánea y los segmentos de S3. |
| S3 inaccesible o sin cabeza confirmada | Mantener la app fuera de servicio hasta poder verificar la revisión. |

En una reapertura ordinaria, si coincide también el corte publicado, se
comprueban los archivos, el build, los permisos y el esquema antes de reutilizar
la carpeta. Las cuatro bases se verifican por separado. Las lecturas de
metadatos y la verificación de adjuntos pueden seguir generando tráfico.

`KONAE_STORAGE_CACHE_BYTES` limita las imágenes cerradas y sus comprobantes
a 20 GiB por instalación de forma predeterminada. Se descartan primero las
bases que llevan más tiempo cerradas. Con `0` se descartan todas al cerrar.
Quedan fuera las bases activas, la instalación, los builds, adjuntos,
temporales y cuarentenas. Sin almacenamiento de instalación S3 se conserva
la carpeta completa. `KONAE_APP_IDLE_SECONDS=0` desactiva el cierre por
inactividad. El modo antiguo `KONAE_DURABILITY_*` conserva su política de escritor.

La prueba de 129 apps demuestra la
lectura de puntos v3 y la restauración de instalaciones sintéticas. Para
validar la pérdida de todo el volumen queda por probar ese recorrido con apps inscritas en
`KONAE_STORAGE_*`, dormidas al arrancar y sin sus carpetas locales. Los
resultados de la primera entrega al final del documento son históricos.

| Orden | Cambio | Condición de aceptación |
| --- | --- | --- |
| 1 · P0 | Separar app dormida, inscripción pendiente, apertura en curso, disponible, fallo temporal, fallo permanente y borrado. | Una app dormida permite capturar historia remota y rechaza accesos SQLite locales. Una inscripción interrumpida solo se reanuda desde el origen verificado. |
| 2 · P0 | Compartir la apertura y los permisos de actividad. Distinguir evicción, apagado y borrado. | Cancelar la primera visita o una copia en espera no pierde la apertura ni deja referencias huérfanas. Un fallo S3 transitorio se recupera sin reiniciar. Cerrar y volver a entrar conserva la sesión. |
| 3 · P0 | Autorizar al owner, resolver proyecto y Deployment, abrir la app y comprobar la operación solicitada. Borrar sin esperar al propio handle. | Probar una escritura MCP en frío, `release_apply` por plan, denegación sin apertura, y copia simultánea con borrado. Cada prueba comprueba el efecto por la misma interfaz. |
| 4 · P0 | Inventariar desde el catálogo y copiar las cuatro historias y los archivos de una app dormida sin abrirla. | Reiniciar, borrar solo la caché del entorno de prueba, copiar sin visitas y restaurar sobre volumen vacío. Rechazar altas pendientes, borrados y cortes incompletos sin firmar un punto parcial. |
| 5 · P1 | Liberar por CAS las cabezas propias, acotar aperturas frías y diferir la preparación de Functions. | Cero PUT al cerrar una lectura. Un sucesor puede adquirir tras cierre limpio. Si se pierde la respuesta, comprobar la revisión exacta. Saturar aperturas sin bloquear las apps ya abiertas. |
| 6 · P1 | Separar los trabajos de copia, conservar referencias exactas y reanudar vencimientos tras reinicios frecuentes. | Una app fallida se identifica por ID. Los puntos sanos progresan y el último punto completo permanece restaurable. La poda concurrente respeta los puntos elegidos. |
| 7 · P1 | Eliminar descargas de fuentes e inventarios lineales en la ruta habitual. Medir un nodo con el proveedor S3 real. | Al arrancar sin trabajo, medir por separado cabezas, fuentes, listados y bytes. Probar editor, Functions, FTPS y reconstrucción tras pérdida de volumen antes de retirar la materialización que necesiten. |
| 8 · P1 | Ensayar evicción, restauración, retorno al modo residente y portabilidad. | Tras ciclos de cierre y reapertura, los recursos se estabilizan. Exportar a otro Kernel conserva cuentas, filas y denegaciones. Medir revocación desde otro proceso. |
| 9 · P2 | Medir presión de la base de instalación y evaluar distribución. | Identificar un recurso saturado bajo carga activa antes de iniciar la fase 5. |

### Decisión tras la revisión de los seis cambios

Los puntos 1 a 6 tienen implementación local y pruebas parciales. La
[revisión por agente](evidencia-apps-durables.md#revisión-del-12-de-diciembre-de-2026)
separa el resultado de cada cambio de los ensayos pendientes. La limpieza por espacio solo afecta a las imágenes SQLite cerradas de la caché privada.
Antes de extenderla a carpetas completas o desplegar a gran escala quedan tres ensayos.

1. **Recuperación y permisos.** Con una app publicada, una con borrador
   posterior a su publicación y un proyecto sin publicar, detener el Kernel,
   retirar solo la caché desechable y arrancar sin visitas. Obtener una copia
   y restaurarla dos veces, por instalación y por app. Comparar las cuatro
   bases, usuarios, permisos, fuentes publicadas y en edición, ficheros
   privados y denegaciones. Una copia que omite el build solo se acepta con
   un corte autenticado que lo declara y fuentes verificadas. Comprobar que
   no se sirve código hasta reconstruir la versión publicada.
2. **Concurrencia y fallos.** Con MinIO, forzar relevo del escritor,
   respuesta perdida y caída durante el borrado. Combinar copia, poda,
   operación de owner y worker en curso. Comprobar que el punto anterior
   sigue siendo restaurable y que una app eliminada nunca vuelve a servir.
   Confirmar la reanudación de la limpieza pendiente antes de darla por hecha.
3. **Capacidad y vuelta atrás.** Medir la tabla de presupuestos, incluida
   la cantidad de reservas simultáneas al firmar el punto de instalación.
   Ensayar primero el cierre explícito en un conjunto pequeño y comparar con
   el modo residente. Ante pérdida de datos, permisos, sesiones ordinarias
   o progreso de otras apps, parar los cierres y conservar los volúmenes
   para diagnóstico. No iniciar la fase 5 sin medir saturación.

### Invariantes de ejecución

- El catálogo identifica qué apps pertenecen a la instalación. Una app puede
  carecer de directorio local. Los borradores del owner conservan sus fuentes
  aunque carezcan de Deployment. Una incidencia en una app tiene diagnóstico
  propio y las demás siguen atendiendo peticiones.
- Al iniciar una apertura, reservar un turno por app. Ensayar cuatro aperturas
  frías simultáneas por Kernel y dos segundos de espera de admisión. Los
  reintentos de errores temporales esperan un intervalo exponencial acotado con
  variación aleatoria. Un fallo de integridad necesita diagnóstico y reparación.
- Para copiar, adquirir la barrera de actividad de la app antes de leer la
  publicación. Para borrar, verificar permisos y nombre, guardar la marca de
  borrado y soltar los bloqueos que puedan necesitar los trabajos admitidos.
  Tras el drenaje, volver a tomar los bloqueos de limpieza. Una cancelación
  debe liberar cada reserva y un reinicio debe reanudar la limpieza pendiente.
- Al cerrar una generación, vaciar Usage, descartar lectores locales y esperar
  el cierre de las cuatro bases, aun si una falla. La reapertura ordinaria
  conserva las sesiones y los tickets vigentes. La recuperación de proceso,
  pérdida de volumen y restauración histórica mantienen sus propias reglas de
  invalidación. Si una cabeza cambia, detener la generación antigua y verificar
  la nueva antes de volver a servir.
- Un punto de instalación nuevo enumera los IDs exactos de los puntos de app.
  Proteger cada ID verificado hasta la firma y durante toda su retención.
  Permitir la selección por fecha solo para manifiestos antiguos sin IDs.
  Un punto combinado corrupto debe producir un error explícito. Registrar
  el próximo vencimiento para que reiniciar con frecuencia no aplace las
  copias indefinidamente.

### Presupuestos y ensayos para validar la caché a escala

Los siguientes valores son hipótesis para el VPS compartido de 2 vCPU y
4 GiB. La línea base y cada candidato se ejecutan sobre el mismo historial,
primero en MinIO y luego con el proveedor de despliegue. Registrar commit,
configuración, tamaño de app, tráfico y latencia de red junto a cada resultado.

| Medición | Objetivo inicial |
| --- | --- |
| Apps instaladas y activas | 1, 128, 1.000 y 10.000 instaladas, hasta 32 activas fijas |
| Reposo tras migración, sin vencimientos | Cero GET y PUT periódicos por app, cero aperturas SQLite de apps |
| Arranque ordinario | Cero descargas de fuentes de apps inactivas como objetivo final. Medir aparte migración, pérdida de volumen y reconstrucción. |
| RAM y disco | Kernel en reposo por debajo de 256 MiB y apps residentes por debajo de 1 GiB de RAM. Medir RSS de runners, descriptores, WAL, temporales, cuarentenas y builds únicos por separado. |
| Latencia p95 | Lectura caliente por debajo de 10 ms y apertura fría de app pequeña por debajo de 1 s. Publicar también p50 y p99. |
| Copias | Pausa global inferior a 100 ms. Con 15 apps modificadas de 10.000 medir bytes nuevos, bytes releídos, descargas de verificación y antigüedad máxima por app. |
| Integridad | Cero pérdidas de escrituras confirmadas, repeticiones de slots SQL y accesos con credenciales invalidadas tras el límite de frescura. |

Para llegar al objetivo de copias, comparar referencias de contenido antes de
descargar datos, separar las auditorías exhaustivas del camino incremental y
acotar el staging. Priorizar la copia en el proveedor cuando se pueda verificar
la identidad y el contexto de cifrado. Mantener el formato combinado durante
la transición y probar un restore con ambos formatos antes de retirarlo.
Limitar la caché también por RAM y descriptores. Retirar entradas sin referencias
y limitar la cuarentena solo después de garantizar que se puede reconstruir el
contenido. Ningún presupuesto autoriza borrar una copia local única.

## Línea base del Kernel anterior a la entrega

En el código revisado (`6774dbb7`), arrancar una instalación inscrita recupera en serie la base principal y las auxiliares de cada app. Un error propagado por esa ruta puede interrumpir todo el arranque. Después, cada escritor renueva su *lease* en S3 al llegar a media vida. Con cuatro bases por app y el plazo habitual de 15 s, el orden de magnitud en reposo es `(4N + 1) / 7,5` renovaciones por segundo. Es una estimación del protocolo. El tráfico de la base de instalación, las copias programadas y los trabajos con vencimiento se medirán por separado. [Arranque](../../kernel-rs/kernel/src/server/startup.rs) · [Bucle del escritor](../../kernel-rs/backup/src/database_log/database.rs) · [Renovación](../../kernel-rs/backup/src/database_log/writer.rs)

La copia actual abre lectores bajo una barrera de instalación, con un presupuesto de pausa de 1,85 s, hasta 512 lectores por defecto, 60 s para materializar las vistas y 4 MiB para el manifiesto. Unas 127 apps con cuatro lectores cada una dejan poco margen para los almacenes de instalación. El umbral efectivo depende de los ficheros presentes. El catálogo de apps inscritas, además, guarda el ID y carece de la información necesaria para enrutar o despertar una app en un disco vacío. [Captura](../../kernel-rs/kernel/src/copies/cut.rs) · [Formato](../../kernel-rs/backup/src/lib.rs) · [Catálogo actual](../../kernel-rs/kernel/src/app_recovery/storage.rs)

## Resolución de los diez puntos de revisión

| Punto | Propuesta que entra en el plan | Prueba que decide su aceptación |
| --- | --- | --- |
| 1. Propiedad y confirmación | Conservar el `Head` por base. Adquirir al escribir y confirmar datos y plazo con el mismo `PUT If-Match`. Evitar un `lease.json` compartido, como explica el ADR-0018. | Un escritor pausado pierde la precondición tras un relevo. Un timeout permite identificar el resultado de esa operación concreta. |
| 2. Catálogo y trabajo pendiente | Persistir rutas, revisión, schedules y crons, más un índice de próximo vencimiento con reparación tras caída. | Un Call se entrega con la app dormida, incluso si el proceso muere entre las dos escrituras. |
| 3. Cierre y reinicio | Compartir el drenaje entre evicción, apagado ordenado y traslado. Identificar de forma estable al nodo y distinguir cada generación del escritor. | Una app abierta solo para lectura se cierra con cero escrituras de lease. Un proceso ajeno respeta un lease vigente. |
| 4. Usage | Diferir contadores y tiempos. Confirmar Signals y estado de schedules/crons de forma síncrona. | Una caída conserva toda Signal reconocida y el estado de ejecución confirmado. La generación siguiente descarta la telemetría vieja. |
| 5. Apertura y recuperación | Recuperar cada base desde su propia cabeza en archivos temporales. Verificar identidad del fichero al reutilizar conexiones. | Una evicción conserva la sesión. Una restauración invalida las credenciales correspondientes. Un cambio de inode descarta la conexión anterior. |
| 6. Frescura | Revalidar por base usada, con ETag o `revision`, también cuando cambia solo el `app_cut`. Probar 5 s como valor inicial. | Tras vencer el plazo, la siguiente lectura observa el cambio o falla antes de servir datos. Una app sin actividad no consulta S3. |
| 7. Borrado | Confirmar en el catálogo una marca persistente de borrado antes de retirar rutas, recursos y datos de trabajo. | Un open en espera y un reinicio a mitad de borrado respetan la marca. La copia histórica sigue siendo restaurable por el operador. |
| 8. App dormida | Conservar la inscripción como estado explícito `Dormant` al cerrar el último handle. | Una consulta de owner, una operación de mantenimiento y una subida a una app dormida pasan por la protección durable. |
| 9. Copias antes de evicción | Probar la copia por app y la restauración desde S3 con el disco vacío antes de ampliar la limpieza a carpetas completas. | Se recuperan las cuatro bases, el corte publicado, las fuentes y los archivos privados. |
| 10. Trabajo asíncrono | Abrir antes de `allow_store_change` y mantener una referencia activa hasta confirmar el resultado o registrar su desenlace incierto. | Un intento de evicción durante HTTP, correo, Documents, Functions o FTPS espera al trabajo en curso. |

## 1. Confirmar escrituras y acotar lecturas

En un solo nodo, separar la recuperación de solo lectura de la adquisición del escritor. Mantener en cada cabeza `owner`, `epoch`, `revision`, `until_ms` y la referencia a los datos confirmados. Subir primero los objetos inmutables. El reemplazo condicional de **esa misma cabeza** publica el resultado y extiende el plazo. Un chequeo posterior de un lease en otra clave permitiría que un escritor antiguo publicase entre ambos pasos. Conservar el guard de lectura local, el group commit de hasta ocho mutaciones elegibles y sus exclusiones. Cubrir también snapshots, operaciones largas y publicaciones que cambian solo el app cut. [Repositorio WAL](../../kernel-rs/backup/src/database_log/repository.rs) · [Escritor](../../kernel-rs/backup/src/database_log/writer.rs)

Si se pierde la respuesta de S3, releer la cabeza y contrastar la identidad de la publicación propuesta, incluidos epoch, revisión y referencia al contenido. Dos propuestas pueden tener la misma secuencia. Si el resultado sigue siendo incierto, cercar el escritor y devolver el fallo de confirmación antes de admitir otra escritura. En un reinicio local, solo adelantar el epoch con el mismo ID de nodo acreditado y el bloqueo exclusivo de su volumen. Una máquina de reemplazo tiene otra identidad y espera a la liberación o al vencimiento.

Para las lecturas, amortizar la comprobación de cada cabeza entre peticiones concurrentes. Si cambia el ETag, leer y validar la cabeza, invalidar la generación y reconstruir lo necesario antes de servir. Una publicación puede cambiar archivos, permisos o rutas sin añadir WAL. Con S3 inaccesible y la comprobación vencida, fallar la lectura protegida. **5 s es un valor propuesto**, con una ventana explícita para sesiones revocadas y secretos rotados. Compararlo con 2 y 15 s midiendo exposición, peticiones S3 y latencia p95. Los 2 s de ADR-0018 son el margen antes de vencer un lease, una magnitud distinta.

El cambio afecta a la adquisición de los escritores de apps. La recuperación y coordinación de `konae.sqlite` siguen la política de la instalación. Durante la actualización, impedir que un binario anterior con toma de propiedad incondicional arranque contra las mismas cabezas mientras el nuevo sirve. Ensayar el retorno con parada completa y un formato que pueda leer el binario de destino.

**Salida.** Ensayar escritor pausado, respuesta perdida antes y después del cambio de cabeza, cambio de app cut con la misma secuencia y fallo de S3 al revalidar. Medir por prefijo que las apps quietas no generan renovaciones. Extender los [casos de SQLite durable](../../kernel-rs/backup/tests/durable_sqlite.rs).

## 2. Despertar a la app correcta

En `konae.sqlite`, ampliar el catálogo por app con inscripción, estado de borrado, direcciones, revisión publicada, referencia al app cut, horarios y próximo trabajo pendiente. Actualizarlo al publicar, cambiar una dirección, importar, restaurar o borrar. Mantener la unicidad de dominios y paths. Preparar un cambio de catálogo recuperable antes de modificar la publicación y hacerlo visible al confirmar el cut. Tras una caída, reconciliar las operaciones pendientes contra el cut confirmado. Para instalaciones existentes, poblar y verificar el catálogo una sola vez mientras la ruta actual aún funciona. [Registro de Deployment](../../kernel-rs/kernel/src/deployments/records.rs) · [Recuperación](../../kernel-rs/kernel/src/app_recovery.rs)

El Kernel recupera la instalación al arrancar. Los índices le permiten resolver una ruta o buscar los vencimientos sin recuperar ninguna base de app. Leer todas las entradas de catálogo todavía costaría O(N). El criterio de salida es **cero aperturas de bases de app durante un arranque sin trabajo vencido**. Preparar Functions, recuperar FTPS y materializar fuentes por app cuando corresponda.

Schedules y crons se despiertan según la declaración publicada. Las colas de Calls, avisos, recibos de correo, Documents y File intake necesitan una fecha de despertar aun cuando nadie vuelva a entrar. Las filas de la app siguen siendo la autoridad sobre el trabajo. Para abrir o adelantar un vencimiento, registrar primero una intención durable en el catálogo, después confirmar la fila y por último ajustar `next_wake_ms` al primer trabajo pendiente. Serializar el productor y la reconciliación por app y generación. Al reiniciar, reconciliar las intenciones incompletas aunque la app no reciba visitas. Un despertar de más se puede resolver leyendo la cola. Una fila confirmada sin un despertar duradero dejaría el envío parado. Agrupar actualizaciones que ya cubra un despertar anterior. [Calls](../../kernel-rs/kernel/src/integrations/calls.rs) · [Avisos](../../kernel-rs/kernel/src/notify/outbox.rs) · [Schedules](../../kernel-rs/kernel/src/schedule.rs)

Separar telemetría diferida por generación de las transacciones que confirman Signals o `schedule_state`. Vaciar los contadores por edad, tamaño y cierre. Un page view puede sumar en memoria. El recibo de una Signal espera la confirmación remota y conserva el error actual si su fila de negocio ya confirmó. Un cron reclama su slot antes de ejecutar. La mutación programada hoy actualiza el cursor en Usage **después** de confirmar el SQL de negocio. Para impedir que un reinicio la repita en ese intervalo, registrar la identidad del slot con el efecto en la misma transacción de negocio y reconciliar el cursor de Usage al recuperar. Conservar la política de reintentos de los fallos. [Recibos de Signals](../../kernel-rs/kernel/src/usage.rs) · [Cursores y resultados](../../kernel-rs/kernel/src/usage/store.rs)

**Salida.** Interrumpir cada paso de publicación, alta de trabajo y registro de slot. Avanzar el reloj sin visitas y comprobar que se sirve la revisión confirmada, que se despierta la cola y que el mismo slot no repite su mutación. Conservar el tratamiento actual de entregas externas de resultado desconocido.

## 3. Abrir, drenar y cerrar una app

Una app inscrita pasa de dormida a abriéndose y después a disponible. Las peticiones concurrentes comparten la apertura. Un fallo deja solo esa app indisponible, con diagnóstico y 503 para su tráfico. Usar la misma entrada en HTTP, App MCP, herramientas del owner, temporizadores y workers. Reservar una referencia durante apertura, trabajo activo y confirmación, incluidos el HTTP saliente de un Call, el recibo de correo, el render de un documento, el consumo de File intake, una Function y la transferencia FTPS. Empezar a contar el tiempo de inactividad al liberar la última referencia.

Materializar snapshot y WAL contiguo de cada base en un directorio temporal, comprobar integridad, cerrar conexiones y aislar los antiguos SQLite, WAL y SHM antes del intercambio. Conservar el origen de una inscripción pendiente y aplicar sus comprobaciones. Una auxiliar inscrita cuya cabeza falta queda indisponible. Distinguir reapertura ordinaria de recuperación del proceso o del volumen y de restauración histórica. La primera conserva sesiones confirmadas. La recuperación mantiene las invalidaciones y el retiro de publicaciones, entregas inciertas y subidas interrumpidas que correspondan, una vez por episodio. Tras pérdida de disco, recuperar `dist/` y `server/` desde caché verificada o reconstruir en paralelo acotado desde **la revisión publicada**. Verificar los digests antes de servir. Si faltan herramientas o difieren los bytes, mantener disponible el diagnóstico y la vía de `kernel rebuild`. [Auxiliares](../../kernel-rs/kernel/src/app_recovery/auxiliary.rs) · [Rebuild](../../kernel-rs/kernel/src/deployments/rebuild.rs) · [Build publicado](../adr/0006-dist-is-the-publishing-contract-and-the-editor-builds-in-the-browser.md#managed-builds)

Antes de liberar espacio, clasificar qué bytes puede volver a obtener esta instalación. En un Kernel sin builder ni caché remota, conservar en disco los artefactos publicados que aún sean su única copia verificada. Contabilizarlos aparte del presupuesto de SQLite. La primera visita a una app evictada debe poder servir la revisión que ya funcionaba.

Sustituir el hilo de sistema por operación por ejecución acotada que permita progresar al escritor incluso con todos los lectores ocupados. Reutilizar conexiones y sentencias solo para el mismo fichero y generación. Reinstalar hooks y guardas al prestar cada conexión y descartarla tras fallo, restore o reemplazo. Probar saturación y renombrado con una consulta en curso. [Conexiones](../../kernel-rs/kernel/src/app_data/connection.rs) · [Puente síncrono](../../kernel-rs/kernel/src/app_recovery.rs)

Para cerrar, detener la admisión, esperar las referencias activas, vaciar Usage, liberar con CAS solo las cabezas propias y cerrar handles, tareas y cachés. Al perder el cerco, descartar el lote viejo. Para borrar, confirmar primero la marca en el catálogo bajo exclusión por app. El open encolado vuelve a comprobarla antes de instalar sus handles. Retirar las rutas y el registro del file store, y reanudar una limpieza interrumpida al arrancar. La retención de objetos históricos la gobiernan las copias. [Borrado de proyecto](../../kernel-rs/konae/src/mcp/mod.rs)

**Salida.** Competir con aperturas simultáneas, un worker lento, un borrado y un reinicio. Verificar que sigue habiendo una sola apertura, que ninguna herramienta usa SQLite local por error, que otra app responde y que los handles vuelven al nivel de partida. Ensayar el cierre en ambos modos. La limpieza de carpetas completas se evalúa en la fase 4.

## 4. Restaurar desde S3 antes de descartar carpetas completas

Crear un flujo de copias históricas por app y otro para `konae.sqlite`, configuración y referencias de instalación. Capturar por app un punto coherente de las cuatro cabezas, el app cut, fuentes publicadas y borradores correspondientes, archivos privados y bloques referenciados. Excluir operaciones entre almacenes aún pendientes. Fijar las referencias bajo una barrera breve de esa app y protegerlas frente a poda hasta publicar el manifiesto firmado. Una app dormida se copia desde la historia confirmada sin crear una copia SQLite local. Reutilizar datos inmutables solo cuando puedan descifrarse y verificarse desde el destino con sus claves y contexto de recuperación.

Copiar los objetos dentro de S3, comprobar tamaño, digest e identidad de los objetos ya presentes y publicar el manifiesto al final. Verificar las precondiciones de origen y destino en cada proveedor soportado. Identificar los cambios por el contenido de las cuatro historias y del app cut, incluidos los cambios de fuentes. Una renovación o liberación por sí sola no justifica duplicar datos. Repartir los inicios en el tiempo y acotar la concurrencia. Aplicar retención por app, proteger puntos referenciados y limpiar copias interrumpidas. Exponer antigüedad de la última copia, apps fallidas y estado de la copia de instalación en salud. [Semántica de CopyObject en S3](https://docs.aws.amazon.com/AmazonS3/latest/API/API_CopyObject.html) · [Copias y revocaciones](../adr/0021-historical-copies-run-per-app-in-object-storage.md)

Restaurar una app bajo exclusión, con punto previo de seguridad, registro reanudable y aplicación del registro de revocaciones antes de abrir. En una restauración completa, fijar el catálogo y documentar el punto completo elegido para cada app a la fecha objetivo. Comprobar la correspondencia de proyectos, fuentes y configuración con esos puntos. Si falta uno requerido, detener la activación con el ID afectado. Invalidar sesiones y credenciales transitorias en el ámbito restaurado, conservar las API keys vigentes y comprobar que las revocadas siguen rechazadas. En disco local, acotar lectores y pausa por app, conservando la lectura de copias antiguas y señalando el alcance temporal del nuevo formato. [Restauración actual](../../kernel-rs/kernel/src/installation/historical_restore.rs) · [Ensayo de recuperación](../recovery-drill.md)

**Salida y activación.** Ejecutar en paralelo la copia actual y la nueva en una instalación de prueba con más de 128 apps. Interrumpir copia, poda y restore. Restaurar una sola app en volumen vacío y después la instalación completa. Comparar filas, identidad, acceso privado, fuentes, hashes y revocaciones. Medir por separado la caché LRU de SQLite y el espacio de las carpetas restantes. Si todas están ocupadas, aplicar admisión acotada hasta liberar espacio. Conservar una vía probada de regreso al modo residente que rematerialice las apps desde S3 antes de volver a usar copias de directorio.

## 5. Repartir apps entre nodos cuando lo exija la carga activa

Medir primero tiempo de espera por un turno SQL, cola de Functions, latencia de workers, CPU y presión sobre el escritor de instalación. Si un nodo cumple los objetivos con las apps activas, la entrega termina en la fase 4. Si la saturación persiste, Konae conserva cuentas de owner, proyectos, builds, unicidad de direcciones y el catálogo de asignación. El router resuelve host, dominio y path. Envía el tráfico al Kernel asignado y refresca su caché ante un cambio de nodo. Las herramientas de owner que tocan una app y sus workers siguen la misma asignación. Separar correo y conversaciones del catálogo si las mediciones muestran contención. Cada app sigue decidiendo quién entra y qué filas puede leer. [ADR de nodos](../adr/0022-control-plane-and-sharded-kernel-nodes.md)

El cerco por base evita que dos escritores confirmen contra el mismo ETag. Por sí solo permitiría que dos nodos se repartieran accidentalmente las cuatro bases. Para mover una app, reservar en el catálogo una generación de traslado, retirar la admisión y los timers del origen, drenar y liberar. El destino completa una transición recuperable que cerca **las cuatro cabezas** antes de admitir trabajo. Vincular cada adquisición a la generación asignada y hacer que una generación antigua solo pueda intentar un CAS contra su última versión autorizada. Si cae un nodo a mitad del traslado, el elegido reanuda el registro pendiente, respetando plazos extranjeros vigentes. Mantener cerrada la app mientras la propiedad esté repartida. El router por sí solo no puede garantizar esto ante un worker pausado.

**Salida.** Ensayar traslado planificado, caída después de cambiar solo dos cabezas, ruta obsoleta y retorno de un proceso pausado. Verificar un único nodo autorizado para las cuatro bases y sus jobs. Exportar desde la instalación distribuida e importar en un Kernel independiente. Entrar como app user, ejecutar una acción permitida, probar una denegada y comprobar las mismas filas y reglas. El binario único sigue siendo la configuración por defecto.

## Secuencia original y evidencia histórica

La evidencia ejecutada y los SHA locales de esta entrega se mantienen en
[evidencia de apps durables](evidencia-apps-durables.md).

1. Incorporar las decisiones revisadas a los ADR propuestos y tomar la línea base con el Kernel actual. Usar escenarios de 1, 128 y 1.000 apps con el mismo subconjunto activo. Registrar peticiones S3 por tipo y prefijo, aperturas al arrancar, handles, uso de disco, hilos y latencia p50/p95 de apertura, lectura y confirmación.
2. Entregar las fases 1 y 2 primero en un nodo. Con el catálogo disponible, desarrollar el ciclo de vida de la fase 3 y la copia de la fase 4. Probar migración desde instalación ya inscrita, inscripción interrumpida y compatibilidad de restore antiguo antes del despliegue gradual.
3. Activar por instalación tras el ensayo de restore. Comparar tráfico en reposo, coste del primer acceso y consumo con la línea base. Registrar el valor elegido de revalidación y las condiciones de vuelta al modo residente en la guía de operación.
4. Abrir la fase 5 únicamente con una medición que identifique el recurso agotado. Conservar como pruebas de regresión los ensayos de fencing, trabajo sin visitas, portabilidad y restore. [Ensayo de pérdida de disco](../../tests/smoke/app-recovery.py) · [Ensayo de capacidad](../../tests/smoke/recovery-capacity.py) · [Compatibilidad de copias](../../kernel-rs/backup/compatibility.py)


## Evidencia de la primera entrega

Con una app publicada sobre MinIO local y una ventana de 20 s después del
trabajo de arranque, el binario de referencia envió ocho PUT de cabezas de
app. El binario actualizado envió cero. Ambos enviaron dos PUT de la cabeza
de instalación. Se comprobó que un usuario existente podía entrar y que
20 mutaciones seguidas devolvían las filas esperadas.

Con 128 apps y el mismo conjunto activo, las escrituras de cabezas de app
en reposo bajaron de 1.116 a cero. Los descriptores abiertos bajaron de
2.597 a 1.456. El arranque pasó de 24,3 a 32,6 s en estas ejecuciones
locales. El arranque todavía recupera las apps en serie y comprueba
trabajo pendiente. Separar el trabajo posterior al arranque de la ventana
de reposo evita atribuir las copias a las renovaciones.

La primera prueba de 1.000 apps agotó los puertos de loopback durante
la publicación con el proxy de medición. En la repetición directa contra
MinIO, el binario de referencia arrancó en 235,2 s con 9.998 descriptores
abiertos. El p95 de lectura fue de 4,17 ms y el de confirmación de
25,50 ms. La repetición directa carece de conteo S3 por prefijo.

El arranque aún materializa las apps inscritas. Abre las bases confirmadas
sin reclamar sus cabezas hasta la primera escritura. La recuperación de
credenciales abre el escritor de Identity o Secrets si encuentra algo que
invalidar. Una comprobación que detecta un corte distinto bloquea la lectura
hasta recuperar la app.

La mutación programada registra su slot junto con sus filas. El ensayo
mata Konae después de confirmar la mutación y antes del PUT de Usage. Al
reiniciar sobre el mismo volumen, el Kernel recupera el cursor y la tabla
de negocio conserva una sola fila. Usage
agrupa la telemetría durable por generación durante dos segundos o hasta
el límite de lote. Las Signals que esperan recibo conservan su confirmación
síncrona. En 134 lecturas durante 34 s, las ventanas de 2, 5 y 15 s
produjeron 69, 25 y 9 GET de cabezas de app respectivamente. En cada caso
se observaron 17 PUT de auxiliares. La ventana elegida para esta entrega
es de 5 s. Falta medir el intervalo hasta una revocación observada desde
otro proceso.

El catálogo de rutas y vencimientos, el drenaje y las copias por app siguen
pendientes. La fase 5 continúa supeditada a una medición de saturación.

## Avance del catálogo y los vencimientos

`konae.sqlite` conserva las direcciones reservadas, la revisión y la referencia
al cut de publicación. Las direcciones candidatas se reservan antes de cambiar
la cabeza y se hacen visibles al confirmar. La recuperación contrasta la
proyección con el cut autenticado. Al reanudar un import, el mismo commit que
retira su registro pendiente actualiza el catálogo y deja vencimientos para las
colas importadas. La restauración histórica existente vuelve a construir estas
proyecciones.

Schedules y crons consultan índices de vencimientos. Un slot SQL que todavía
necesita reintento conserva su vencimiento. Un cron deja abierta la posibilidad
de reconciliar su slot del minuto en curso con el recibo de Usage. Calls,
avisos, Documents y File intake confirman un vencimiento antes de insertar
trabajo. La cola de la app determina el próximo vencimiento. El productor
y la lectura que retira o adelanta el vencimiento comparten exclusión por
app y recurso. Los recibos de correo siguen su cola durable de instalación.

El [ensayo de rutas y Calls](../../tests/smoke/durable-catalog.py) migra una
publicación anterior y corta el proceso antes y después del PUT de la cabeza.
Sirve la ruta anterior si el PUT quedó sin confirmar y la nueva si confirmó.
Una intención de Call sin fila se retira en el siguiente arranque. Una fila
confirmada recibe un único intento sin visitas a la app. También pasaron el
import interrumpido y el restore histórico existente en MinIO, además del
ensayo del slot SQL con SIGKILL y cero mutaciones duplicadas.

### Lecturas durante el arranque

La recuperación de solo lectura comprueba la cabeza tras reproducir snapshot
y WAL. La recuperación de la app también verifica después de materializar los
blobs y antes de abrir el escritor local. Esas comprobaciones usan GET donde
algunos pasos del camino con lease usaban PUT. En las auxiliares, la
comprobación de existencia y las verificaciones de la imagen recuperada
ocurren antes de registrar la base. Las lecturas posteriores de credenciales,
Calls y workers pueden volver a validar al vencer la ventana de cinco
segundos. La recuperación de apps sigue en serie.

En un ensayo pareado de 128 apps, cada arranque recibió una copia del mismo
volumen y del mismo historial de MinIO. Los GET de historia de instalación
coincidieron entre binarios. De ellos, 385 fueron segmentos, 257 fueron objetos
de fuentes y 2 fueron objetos de snapshot. Los segmentos y el snapshot se leen
al recuperar `konae.sqlite`. La restauración de las fuentes guardadas lee sus
objetos después de recuperar las apps. El ensayo original de 24,3 frente a
32,6 s creó los historiales por separado. Su diferencia de 370 a 762 GET de
historia es observacional.

Con el historial fijado, la referencia hizo 512 GET de cabezas de app y
1.536 de auxiliares. La primera entrega hizo 744–745 y 1.921
respectivamente, con solo dos PUT de cabezas auxiliares. Los cuatro arranques
dieron 26,0 y 45,4 s para la referencia y 25,9 y 25,1 s para la primera
entrega. La variación de la referencia muestra que este ensayo local no
estima con precisión la diferencia de latencia. Sí reproduce el cambio de
mezcla de GET y PUT con la misma historia.

Un segundo ensayo pareado probó omitir las reinscripciones ya confirmadas.
Las ejecuciones de control tardaron 20,3 y 21,0 s. Las modificadas tardaron
21,4 y 20,6 s. Los GET de historia de instalación se mantuvieron en 349
en las cuatro ejecuciones. El cambio se retiró.

### Pendientes identificados al finalizar la fase 2

En ese punto, el arranque aún materializaba todas las apps inscritas. Falta demostrar cero
aperturas de bases de app cuando no hay trabajo vencido y probar interrupciones
equivalentes para avisos, Documents, File intake y cron; esos límites de fase 3
siguen expresamente pendientes. La fase 4 aportó después evidencia de copia y restore
por app, restore completo de 129 apps en volumen vacío, reanudación y retención
MinIO (véase [la evidencia](evidencia-apps-durables.md)). En aquellas pruebas el descarte de imágenes SQLite
estaba desactivado. La fase 5 sigue supeditada a evidencia de saturación de tráfico
activo.
