# Evidencia de apps durables

## Revisión del 12 de diciembre de 2026

Cambios locales sobre `2d89a12d` en `feat/durable-app-phases-verified`.
La [secuencia del plan](escalar-apps-durables.md#decisión-tras-la-revisión-de-los-seis-cambios)
activa el cierre por inactividad y limita la caché de bases cerradas en instalaciones S3. Los resultados históricos de
otras ramas que figuran después de esta sección corresponden a sus propias
versiones y entornos.

| Sol y código revisado | Hallazgo y corrección | Verificación y límite |
| --- | --- | --- |
| [Ciclo de vida](../../kernel-rs/kernel/src/app_lifecycle.rs) | Una segunda adquisición de la misma app podía esperar detrás de una copia que a su vez esperaba al primer handle. File intake, Documents y SMTP reutilizan el permiso de actividad. Una apertura iniciada termina aunque el cliente se desconecte. | Pasan 16 casos de concurrencia, cancelación, drenaje y reintento. Falta medir la cola con tráfico y el crecimiento de las entradas por app. |
| [Arranque](../../kernel-rs/kernel/src/server/startup.rs) | Una inscripción pendiente necesita su origen verificado. La reapertura ordinaria conserva sesiones y tickets. FTPS comprueba la app antes de abrir y vuelve a resolver las credenciales después. | El arranque del catálogo de prueba deja cero aperturas y lecturas de cabezas de app. Todavía materializa fuentes. Queda el ensayo de sesiones con MinIO. |
| [MCP de owner](../../kernel-rs/konae/src/mcp/mod.rs) | Se resuelve la app desde el proyecto o plan autorizado. Borrar evita esperar al propio handle y suelta el bloqueo del proyecto durante el drenaje. Se aplaza la marca local de limpieza para que un fallo al persistir el borrado no deje una operación fantasma. | Pasan las pruebas de ámbito, planes y borrado concurrente. Falta interrumpir el proceso en cada paso y comprobar la limpieza tras reiniciar. |
| [Escritores](../../kernel-rs/backup/src/database_log/writer.rs) | El cierre libera solo la cabeza propia mediante `If-Match`. Si se pierde la respuesta exige la propuesta exacta. El apagado incluye escritores inscritos antes de la primera visita. | Compilan los casos de relevo inmediato, respuesta perdida y escritor reemplazado. Su ejecución requiere S3. Las pruebas locales de la biblioteca cubren WAL y copias. |
| [Captura y restauración](../../kernel-rs/kernel/src/copies/cut.rs) | El inventario sale del catálogo. La restauración completa ahora reproduce las cuatro historias, comprueba los archivos antes de reemplazar bases auxiliares y recupera [borradores sin Deployment](../../kernel-rs/kernel/src/copies/portable.rs). El orden de respuesta de S3 ya no altera la lista de bases firmada. | Pasan los rechazos de inventario, cambios de referencias, adjuntos incoherentes y la recuperación local de un borrador. Falta restaurar una publicación real sin build desde MinIO. |
| [Programación y retención](../../kernel-rs/kernel/src/copies/blocks.rs) | Los vencimientos sobreviven a reinicios. Se conservan las reservas de lectura hasta firmar el punto padre. La poda vuelve a comprobar referencias bajo exclusión. Un fallo de publicación por app deja progresar a las demás. | Pasan la selección exacta, el rechazo de corrupción y el fallo aislado en directorio. La preparación aún es compartida. Medir descriptores por punto retenido y probar poda remota concurrente. |

### Pruebas de esta revisión

Desde `kernel-rs`, con `RUST_MIN_STACK=16777216`, Cargo en modo
`--offline --locked` y `--test-threads=1`. El tamaño de pila por defecto
también produjo un desbordamiento en el binario de MCP anterior al cambio.

| Selección | Pasan | Ignoradas por la suite |
| --- | ---: | ---: |
| Kernel, ciclo de vida, recuperación, catálogo, fuentes, activación, copias, HTTP, FTPS, workers y schedules | 135 | 7 |
| Binario Konae con filtro `mcp::` | 43 | 0 |
| `konae-backup --features s3 --lib --test durable_sqlite` | 12 | 29 |

La selección final excluyó dos pruebas de escucha TCP y una de renderizado
Typst que devolvieron `Operation not permitted` en este entorno. Las pruebas
ignoradas requieren servicios o ejecutables externos. El entorno impidió
abrir sockets locales para MinIO. La recuperación de las cuatro bases desde
S3, la liberación condicional y los objetivos de 10.000 apps quedan sin
certificar en esta revisión.

En el árbol aislado pasaron también las 279 pruebas de Bun de inventario,
contrato SDK, esquema reservado, Gate y Actions. La revisión añadió la
clasificación de la caché y del índice de puntos v3 y alineó la guía generada
con el protocolo IPC 7 del ejecutor.

### Cierre por inactividad en disco y S3

El temporizador compartido revisa conexiones devueltas, workers y apps con
escritores residentes. Por defecto aplica 60 s de inactividad. Un repaso
normal ocurre como máximo cada 5 s. Si la app conserva un handle, una copia
o un bloqueo de publicación, espera al siguiente repaso. No crea una tarea
por app dormida ni necesita abrir las bases para averiguar si están en uso.

- En disco se probó el cierre por temporizador sin una petición posterior,
  la continuidad de un lector ocupado y la lectura de la misma fila al
  reabrir. También se probó el cierre de lectores de identidad.
- En Functions se comprobó que un worker ocupado conserva su reserva y un
  error de preparación sigue bloqueando la ejecución.
- En instalación con S3 se probó localmente el cómputo desde la última
  referencia, la exclusión durante una copia y la detección de un build
  cambiado. La verificación de una carpeta reutilizada rechaza permisos distintos.

### Caché local con historia confirmada en S3

La [prueba de recuperación](../../kernel-rs/backup/tests/durable_sqlite/cache.rs)
usa SQLite y el SDK de S3 con transporte HTTP en memoria. En la base de prueba,
el contador excluye las consultas de la cabeza y mide las descargas de objetos
del historial. Una base al día necesitó cero descargas y una base con un
segmento nuevo necesitó una. Modificar las filas locales o cambiar la
instantánea obligó a recuperar la base completa. Al eliminar la cabeza remota,
la apertura falló. También se comprobó la validación del corte antes de abrir.

Las [pruebas de disco](../../kernel-rs/kernel/src/app_recovery/cache.rs)
cubren la reutilización, el orden LRU tras arrancar, el límite cero, imágenes
demasiado grandes, borrado de las cuatro bases, escrituras interrumpidas y
enlaces simbólicos. Falta medir latencias y tráfico de adjuntos con S3 real.

Para ejecutar las siete pruebas contra un MinIO desechable desde la raíz del
repositorio, con Docker y Cargo disponibles, usar
`python3 tests/smoke/durable-apps-docker.py`. El [script](../../tests/smoke/durable-apps-docker.py)
publica un puerto de loopback y crea un bucket por caso. Incluye la liberación
de leases, sesiones al reabrir, captura y restauración de cuatro bases y
puntos divididos, además de la recuperación desde caché. Se comprobó que
cada filtro selecciona una prueba en los binarios compilados. Docker denegó el
acceso a su socket, así que estos resultados no certifican MinIO.

## Evidencia anterior

Rama local: `feat/durable-app-phases-delivery`. No se hicieron push, publicación,
PR ni rollout. La evicción sigue desactivada. Las pruebas MinIO usan buckets y
volúmenes sintéticos desechables.

## Fase 2: catálogo, intenciones y vencimientos

Base conservada: `0cd4e085`. El commit final de fase 2 es
`e9c60f5c2a59e293b071065d8fc4897cc401ee73`. Contiene el catálogo de rutas,
reserva de direcciones candidatas, reconciliación contra el cut autenticado,
deadlines de queues, reservas previas al commit, migración para imports/restores
y las pruebas de corte aportadas por el verificador. El checkpoint externo
`53111a7b` y su worktree permanecen intactos.

Comandos y resultados ejecutados en este worktree:

| Comando | Resultado observado |
| --- | --- |
| `cargo test -p kernel --lib installation::app_catalog -- --test-threads=1` | 1 passed. |
| `cargo test -p kernel --lib functions::cron::tests -- --test-threads=1` | 7 passed, 1 ignored (requiere runner JavaScript externo). |
| `cargo test -p kernel --lib schedule:: -- --test-threads=1` | 12 passed. |
| `cargo test -p kernel --lib integrations::calls::tests -- --test-threads=1` | 33 passed. |
| `cargo test -p kernel --lib documents::tests -- --test-threads=1` | 7 passed. |
| `cargo test -p kernel --lib file_intake::tests -- --test-threads=1` | 6 passed, 2 ignored (requieren runner/Typst/Poppler). |
| `cargo test -p kernel --lib execution::tests -- --test-threads=1` | 7 passed. |
| `cargo test -p kernel --lib app_folders::import::durable::tests::partial_import_resumes_from_remote_control_after_disk_loss -- --ignored --exact --test-threads=1` vía `tests/smoke/with-minio.py` | 1 passed en 17,37 s. |
| `cargo test -p kernel --lib installation::historical_restore::tests::interrupted_restore_survives_disk_loss_and_replaces_latest_heads -- --ignored --exact --test-threads=1` vía `tests/smoke/with-minio.py` | 1 passed en 49,41 s; recuperó stores después de perder el volumen. |
| `cargo test -p konae-backup` | 7 passed. |
| `tests/smoke/with-minio.py python3 tests/smoke/durable-catalog.py kernel-rs/target/debug/konae --bootstrap-binary /private/tmp/konae-durable-minio/konae-phase1` | Exit 0. Read-back: upgrade migró ruta existente; SIGKILL antes del PUT mantuvo `old-route`; tras el PUT sirvió `new-route`; el wake de Call abandonado se retiró y el Call confirmado quedó con un intento `failed / app-not-found`, cero visitas y wake retirado. Véase [salida JSONL](evidence/phase2-routes-calls.jsonl). |

El primer `cargo test -p kernel -p konae-backup` sin permisos de loopback tuvo
847 passed, 96 failed por `EPERM` al abrir sockets/servicios y 33 ignored. No
se usa como señal de regresión; las suites de los módulos afectados y los
smokes loopback se repitieron con permisos de red local.

Las pruebas aportadas por el verificador se incorporaron localmente desde
`52d93723` y `bd29eadb`; el worktree verificador no se modificó. Las seis
corridas MinIO de Notices antes/después, Documents antes/después y File intake
antes/después terminaron con exit 0. La [matriz conservada](evidence/phase2-wakes-final/matrix.json)
recoge los comandos disponibles. Se ejecutaron con `python3 tests/smoke/with-minio.py python3
tests/smoke/durable-wakes.py ... --case <caso>`. Calls y rutas pasaron en
`durable-catalog.py`; su salida está en
[evidence/phase2-routes-calls.jsonl](evidence/phase2-routes-calls.jsonl).

El smoke cron mostró un defecto real al finalizar un slot: el código calculaba
el slot final con la hora de finalización, no con el slot reclamado. Se corrigió
guardando el slot reclamado antes de invocar la Function; el test unitario
`functions::cron::tests::an_unavailable_runner_still_uses_the_minute_once_across_a_restart`
pasa. La repetición MinIO del caso cron sigue devolviendo HTTP 503 durante el
corte tras el reinicio, cuando la copia inicial coincide con el trabajo cron.
Los logs y eventos están en `evidence/phase2-wakes-final/cron.log`,
`cron.jsonl`, `evidence/phase2-wakes-cron-retry.jsonl` y el directorio de
corrida citado ahí. Por tanto, la matriz completa aún no se declara pasada.

## Fases 3 y 4

La fase 3 depende del catálogo y sus deadlines: abrir bajo demanda, una sola
apertura concurrente, aislamiento 503, drenaje, handles y tombstone duradero.
La fase 4 depende de las pruebas de esa interfaz y añade copias/restores por
app. La evicción permanece apagada. Fase 5 queda pendiente de evidencia de
saturación de tráfico activo.

Los SHA de fases 2 y 3 son `e9c60f5c` y `f718cc3e`. El punto de cierre previo
de fase 4, `2ae08cec`, se conserva como checkpoint local; el SHA actualizado de
su commit de cierre se comunica al terminar esta verificación.

## Fase 3: apertura bajo demanda y ciclo de vida

Commit de fase 3: `f718cc3e`. El smoke comparativo integrado actualizado está en
`/private/tmp/konae-phase3-startup-smoke-20261211-final/phase3-delivery-copy-preopen/`.
Comando repetible desde este worktree:

```sh
PATH=/private/tmp/konae-durable-minio:$PATH python3 tests/smoke/with-minio.py \
  python3 tests/smoke/durable-apps-startup.py \
  /private/tmp/konae-durable-minio/konae-baseline \
  "$PWD/kernel-rs/target/debug/konae" \
  --output-dir /private/tmp/konae-phase3-startup-smoke-20261211-final/phase3-delivery-copy-preopen
```

Resultado: `passed=true`; baseline `53111a7b` hizo 8 GET de heads de apps en
reposo; la migración inicial hizo 12 durante su trabajo explícito; tras el
backfill, el arranque sin trabajo hizo 0. Las cuatro marcas de migración
aparecieron. La copia histórica anterior completó cuando su intervalo venció,
con 12 GET de heads al abrir las dos apps dormidas antes de fijar el corte y
cero líneas de error. `eviction_enabled=false` en todas las corridas.

`tests/smoke/durable-catalog.py` pasó después de añadir reconciliación en
arranque solo para cambios de catálogo pendientes: antes de la corrección, el
corte tras confirmar la nueva ruta devolvía 404; después devolvió la nueva
ruta y mantuvo la anterior antes del commit. La intención de Call abandonada
se retiró y la confirmada quedó con un intento y cero visitas a la app.

Suites ejecutadas sobre la rama integrada: AppLifecycle 5/5; app catalog 3/3;
cron 7 passed, 1 ignored; Calls 34/34; File intake 6 passed, 2 ignored;
Documents 7/7; schedules 12/12; execution 7/7. `copies::cut::tests` pasa
9/9, con 1 test MinIO ignorado. `slow_durable_head_reads_leave_admission_open`
primero falló porque la copia abría la app durable bajo la barrera global. Se
movió la apertura antes de la barrera y se mantienen los handles hasta fijar el
corte. El test confirma que la escritura admitida durante la lectura lenta
entra en el corte posterior. Repetición:
`cargo test -p kernel --lib copies::cut::tests -- --test-threads=1`.

Repetición final sobre la rama ensamblada, incluido el commit de fase 4:

```sh
PATH=/private/tmp/konae-durable-minio:$PATH python3 tests/smoke/with-minio.py \
  python3 tests/smoke/durable-apps-startup.py \
  /private/tmp/konae-durable-minio/konae-baseline \
  "$PWD/kernel-rs/target/debug/konae" \
  --output-dir /private/tmp/konae-phase3-startup-smoke-20261211-final/phase3-delivery-commit-last
```

Resultado: `passed=true`, baseline `53111a7b` con 8 GET de heads, migración
explícita con 12, reposo posterior con 0 y mediciones de trabajo con 0. La copia
histórica abrió bajo demanda con 12 GET y cero errores. `eviction_enabled=false`.
El resumen está en
`/private/tmp/konae-phase3-startup-smoke-20261211-final/phase3-delivery-commit-last/summary.json`.

La matriz MinIO `phase2-wakes-lifecycle-final` pasó Notices (2), Documents
(2) y File intake (2). Cron se verificó después con las herramientas locales
del contenedor `konae-cron-verify`: `/tools/node_modules/@bytecodealliance/componentize-js`
es 0.21.0. El fixture no se modificó; el smoke forzó pérdida del build local,
extrajo las fuentes publicadas, ejecutó el builder soportado, instaló el digest
verificado `b08723f6dc749785e837eedc1b1dc60b32ef2024a3c073d6643a38c7a7969dd4`
y confirmó login, Deployment y las dos filas de factura después de recuperar.

Comando del smoke MinIO (scripts montados como `/smoke`, binarios construidos
en `/src/kernel-rs`, evidencia fuera del checkout en `/private/tmp`):

```sh
docker exec -e PATH=/tmp/minio-bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify \
  python3 /smoke/with-minio.py python3 /smoke/durable-wakes.py --case cron \
  --binary /src/kernel-rs/target/debug/konae \
  --kernel-cli /src/kernel-rs/target/debug/konae \
  --functions-runner /src/kernel-rs/functions-runner-wasm/target/release/konae-functions-runner-wasm \
  --functions-preparer /src/kernel-rs/functions-prepare/target/release/konae-functions-prepare \
  --starling-tools /tools --source-builder /evidence/konae-source --bun /tmp/bun \
  --typst /tmp/typst-0.14.2 --evidence /evidence/cron-final-verified.jsonl
```

Resultado: exit 0. Antes del claim, el corte tenía cero slots confirmados y
tras reiniciar reclamó una vez el slot `29950200`. En el corte antes del PUT de
head, la fila de negocio ya estaba una vez y el slot pasó de `completed=0` a
`completed=1` tras recuperar; las ejecuciones programadas pasaron de 2 a 3.
En el corte después de un PUT de head confirmado cuya respuesta se perdió,
también quedó una fila, el slot terminó en `completed=1`, y el contador pasó
de 3 a 4. Ambas recuperaciones conservaron build y ejecutaron en el mismo
minuto UTC. El log registró un replay idempotente `409` en el caso después del
head, sin duplicar la fila. JSONL íntegro:
`/private/tmp/konae-cron-minio-verify/cron-final-verified.jsonl`.

La modificación de fase 3 también evita ejecutar una copia S3 inmediatamente
al arrancar una instalación durable. El worker de copia abre cada app al
procesarla, y la evidencia muestra que la copia histórica anterior sigue
funcionando cuando vence el intervalo. La reconciliación de catálogo pendiente
abre solo las apps cuya publicación necesita comprobarse.

Revisión adicional de cierre y conexiones (11 dic. 2026): `AppState` ahora
vacía Usage después de detener admisión y drenar referencias, antes de cerrar
las bases al borrar o apagar; el apagado conserva además el drenaje final para
telemetría sin apps abiertas. `app_data::connection` prueba una consulta en
vuelo sobre el inode anterior mientras se renombra el reemplazo y que la
siguiente conexión lee el inode nuevo. Pasaron `app_lifecycle::tests` (6),
`app_data::connection::tests` (6), `app_recovery::tests` (3) y
`usage::tests::a_clean_stop_drains_usage` (1), con `--offline --locked` y
`--test-threads=1`.

La repetición del camino durable por HTTP, `tests/smoke/with-minio.py
python3 tests/smoke/app-recovery.py --binary "$PWD/kernel-rs/target/debug/konae"
--recovery`, pasó prevalidación HTTP (cuentas, filas, acceso privado y build),
pero MinIO rechazó la primera publicación durable con `XMinioStorageFull`.
El host tenía 1.8 GiB disponibles y el mínimo de espacio de MinIO es superior.
No se borraron datos ni fixtures. Por ello esta ejecución no mide singleflight
real, worker lento durante cierre, vaciado de Usage durable, CAS de liberación,
conteo de handles, competencia con borrado/reinicio ni tráfico de una app
hermana. La aceptación de lifecycle sigue abierta hasta repetirlo en un volumen
que supere el mínimo de MinIO; evicción continúa apagada.

## Fase 4 histórica, copia dividida v3 con instalaciones sintéticas

Commit de fase 4: commit único de cierre de esta rama; checkpoint previo
`2ae08cec` conservado localmente. Base: fase 3 `f718cc3e`.
La entrega publica puntos v3 separados para la instalación y cada
app desde un corte de SQLite compartido, y permite restaurar desde esos puntos
cuando faltan los puntos combinados. La prueba ampliada cubre copia anterior y
nueva para 129 apps y restore completo de ambas en volúmenes vacíos.

Prueba MinIO repetible:

```sh
PATH=/private/tmp/konae-durable-minio:$PATH python3 tests/smoke/with-minio.py \
  cargo test --offline --locked --manifest-path kernel-rs/Cargo.toml \
  -p kernel --lib \
  copies::tests::integrity::v3_split_streams_restore_required_apps_from_s3_when_the_combined_point_is_lost \
  -- --exact --test-threads=1
```

La prueba MinIO ampliada corrió 129 apps sintéticas y ambos formatos de backup
en una sola llamada a `run_copy`: `Target::Directory` y `Target::BlocksS3`.
Ambos restores completos empezaron en volúmenes vacíos y devolvieron 129 apps.
Después se quitó el punto combinado v3 y el último punto de instalación, dejando
puntos de app más recientes. El restore dividido eligió el corte anterior y
recuperó la fila `kept`. Resultado inicial: `1 passed` en 242,46 s.
La prueba inicial de dos apps pasó en 6,39 s; su log permanece en
`/private/tmp/konae-durable-minio/phase4-split-restore-20261211-a8/v3-split-restore.log`.
Compara una fila, fuentes y `dist` por SHA-256, bytes e índice de un archivo
privado, la política de lectura para visitante/owner/otro usuario, login de la
identidad restaurada, revocación de otro usuario y ausencia de recovery hold.
También comprueba que un stream requerido ausente se rechaza con el ID de app.

La revisión encontró que el restore podía elegir una copia de app posterior al
punto de instalación si faltaba el punto de instalación más reciente. Restore
ahora limita cada app al timestamp de instalación. Además, copia todos los
streams de app antes de publicar el punto de instalación firmado. Ese punto
marca un corte completo. Si falla un stream, la última instalación publicada
sigue apuntando a un corte anterior. La prueba con puntos posteriores de app y
sin el último punto de instalación recuperó la fila anterior: `1 passed` en
6,22 s. Tras cambiar el orden de publicación, repetimos el ensayo de 129 apps:
`1 passed` en 244,58 s. Log final:
`/private/tmp/konae-durable-minio/phase4-129-commit-last-20261211/v3-129-commit-last.log`.
El smoke conjunto de arranque también pasó con el binario final; su resumen está
en `/private/tmp/konae-phase3-startup-smoke-20261211-final/phase3-delivery-commit-last/summary.json`.

Comprobaciones de interrupción ya ejecutadas (cada una: `1 passed`):

- `cargo test --offline --locked --manifest-path kernel-rs/Cargo.toml -p konae-backup --lib blocks::tests::a_partial_directory_upload_retries_without_replacing_a_block -- --exact --test-threads=1` — reintento de una subida parcial sin reemplazar un bloque.
- `cargo test --offline --locked --manifest-path kernel-rs/Cargo.toml -p konae-backup --lib blocks::tests::write_fault::publication_after_a_short_write_or_failed_sync -- --exact --test-threads=1` — publicación ante escritura corta o fallo de sync.
- `cargo test --offline --locked --manifest-path kernel-rs/Cargo.toml -p kernel --lib copies::tests::activation::restart_refuses_a_volume_killed_between_two_moves -- --exact --test-threads=1` — el arranque detecta activación de restore interrumpida entre movimientos.

La aceptación final se amplió con el restore soportado de una app, el diario
reanudable, la reconciliación firmada de revocaciones y la retención concurrente
en MinIO. La captura aún toma un corte común de instalación. En el ensayo de
129 apps (518 bases y 388 lectores abiertos), dos pasadas admitieron escritores
en 614 ms y 560 ms; la materialización de vistas tardó 1.219 ms y 1.214 ms.
No se afirma una barrera independiente por app. La evicción sigue apagada.
Fase 5 sigue condicionada a saturación de tráfico activo medida.

### Inventario de historia confirmada: primer tramo de ADR-0021

`Repository::capture_confirmed_head` lee una cabeza autenticada una sola vez y
devuelve un token opaco de esa generación. `inventory_confirmed_head` recorre
esa cabeza sin volver a leerla: valida el descriptor y los bloques del snapshot,
la cadena WAL contigua, el app cut y los bloques de archivos. Cada referencia
conserva scope y clave AEAD, tamaño, SHA-256 y ETag para el copy condicional.
La huella de contenido omite el ETag, así que sigue estable al cambiar el lease
o al instalar el mismo ciphertext en otro almacén. Capturar e inventariar no
abre SQLite local, renueva ni escribe la cabeza.

Con almacenamiento durable, `run_copy` ahora captura las cuatro cabezas y las
referencias de fuentes bajo la barrera de la app. Después de soltarla valida y
guarda los sobres cifrados, fuentes verificadas y archivos del app cut en el
árbol de staging firmado del punto por app. El corte común descarta la base app
local y confirma bajo su barrera breve que las referencias de fuentes siguen
siendo las capturadas. El restore por app reconoce ese manifiesto, reinstala los
objetos durables sin cambiar sus cabezas, reconstruye las cuatro SQLite en
staging, verifica build y fuentes exactos y luego sigue con la invalidación de
sesiones y la reconciliación firmada existentes. Los objetos se guardan como
archivos cifrados dentro del punto por app; la copia lenta ocurre después de la
barrera por app. Falta probar este camino completo desde el punto publicado con
FileStore S3 y HTTP privado, además de sus interrupciones y reanudaciones.

Comandos MinIO ejecutados por separado:

```sh
docker exec -e PATH=/tmp/minio-bin:/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify python3 /smoke/with-minio.py cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p konae-backup --features s3 --test durable_sqlite confirmed_history_pins_one_authenticated_head_without_renewing_it -- --ignored --exact --test-threads=1 --nocapture
```

Resultado: `1 passed` en 0,18 s. Fijó la cabeza después de commits y una
renovación, renovó otra vez sin cambiar la huella, confirmó una escritura
posterior mientras inventariaba el token antiguo y leyó todos sus objetos. El
interceptor no observó PUT a `head` durante captura, inventario ni lectura.
Copió la historia por `CopyObject` a otro bucket y la reinstaló por PUT
condicional en un segundo bucket vacío; ambos restores recuperaron las dos
filas, materializaron el app cut y no escribieron cabezas.

```sh
docker exec -e PATH=/tmp/minio-bin:/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify python3 /smoke/with-minio.py cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p konae-backup --features s3 --test durable_sqlite confirmed_history_rejects_damaged_and_missing_wal_objects -- --ignored --exact --test-threads=1 --nocapture
```

Resultado: `1 passed` en 0,07 s. Alteró un WAL re-cifrándolo con el scope AEAD
correcto y el lector rechazó su SHA-256; después lo eliminó y el lector rechazó
la referencia ausente. No se ha ejecutado una verificación nueva de los límites
de frescura/revocación de fase 3 ni del catálogo de vencimientos en este tramo.
La prueba siguiente verifica la barrera por app para las cuatro cabezas.

```sh
docker exec -e PATH=/tmp/minio-bin:/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify python3 /smoke/with-minio.py cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p kernel --lib copies::cut::tests::confirmed_app_histories_pin_four_heads_without_local_sqlite_or_sibling_pause -- --ignored --exact --test-threads=1 --nocapture
```

Resultado: `1 passed` en 38,95 s. Creó cuatro cabezas de 32 MiB, un app cut con
archivo de build, índice y dos source refs. La captura esperó a que terminara
el handle del app elegido, fijó sus cuatro referencias y fuentes; después
guardó los sobres cifrados, las fuentes y un blob de FileStore S3 verificado en
el staging activo de `run_copy`; el índice coincidió con el de su app cut y el
blob mantuvo su tamaño y SHA-256. El restore portable reconstruyó las cuatro
bases y verificó las filas de cada una, el build y el índice exactos, las
fuentes y la limpieza de los sobres temporales. No existió
`apps/<id>/data/database.sqlite` local. Dos escrituras confirmadas en una app
hermana progresaron mientras la captura esperaba y durante la validación S3 de
128 MiB. Invertir el orden de las cuatro referencias conserva la huella del
conjunto.

La repetición amplió el mismo ensayo: interrumpió el publicador v3 antes del
punto de instalación firmado y comprobó que ese corte no era seleccionable;
reintentó la publicación, leyó la referencia exacta de app desde el manifiesto
firmado y restauró desde MinIO ese app point, no desde el árbol local de
staging. La restauración comprobó nuevamente las cuatro bases, el build, el
blob de FileStore S3 y el alcance de una sola app. Una ejecución previa de esta
variante terminó con `disk I/O error` sin contexto; dos repeticiones idénticas
pasaron (45,41 s, 39,11 s y 38,95 s) y no reprodujeron el error. El índice
preservó `visibility=private`, `ownerId`, tamaño y SHA-256; la prueba histórica
separada sigue comprobando el acceso HTTP privado (401/200/404) sobre el
FileStore S3 recuperado.

```sh
docker exec -e PATH=/tmp/minio-bin:/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p kernel --lib copies::cut::tests::confirmed_app_history_refuses_a_pending_cross_store_import -- --exact --test-threads=1 --nocapture
```

Resultado: `1 passed` en 0,01 s; se negó a capturar mientras la app tenía un
import entre almacenes pendiente.

La barrera por app usa un `RwLock` por identidad: operaciones admitidas retienen
un guard de lectura y el capturador toma el de escritura solo mientras fija las
cuatro cabezas y lee las referencias de fuentes. El recorrido S3 de descriptores,
bloques y archivos ocurre después de soltarlo. Al auditar las llamadas anidadas
se detectó que FTPS conservaba un handle de sesión y volvía a abrir la app al
aceptar cada carga. FTPS ahora abre el handle durante la aceptación y pasa ese
guard a los consumidores internos, sin reabrirlo; los entrypoints normales
conservan su propia adquisición. Así la captura puede cerrar admisión y drenar
una operación sin bloquear una reapertura de la misma tarea.
`ConfirmedAppHistorySet::fingerprint` también ordena las cuatro historias por
identidad y mezcla las fuentes; el ensayo comprobó que invertir el orden de
captura no cambia la huella.

Comandos de regresión ejecutados en el contenedor local:

```sh
docker exec -e PATH=/tmp/minio-bin:/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p kernel --lib app_lifecycle::tests::copy_barrier_drains_one_app_and_keeps_sibling_admission_open -- --exact --test-threads=1
docker exec -e PATH=/tmp/minio-bin:/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p kernel --lib files::tests -- --test-threads=1
docker exec -e PATH=/tmp/minio-bin:/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p kernel --lib file_intake::tests -- --test-threads=1
docker exec -e PATH=/tmp/minio-bin:/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p kernel --lib integrations::calls::tests::call_worker_schedules_the_lease_expiry_of_a_processing_continuation -- --exact --test-threads=1
docker exec -e PATH=/tmp/minio-bin:/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p kernel --lib schedule::tests -- --test-threads=1
```

Resultados: barrera `1 passed`; `files::tests` `26 passed`; `file_intake::tests`
`6 passed, 2 ignored` (requieren worker/Typst/Poppler); Calls `1 passed`;
`schedule::tests` `12 passed`. El test de cron con worker real quedó ignorado por
no estar definido `KONAE_TEST_FUNCTION_WORKER`; no se cuenta como ejecución.
La prueba MinIO de cuatro cabezas volvió a pasar (`1 passed`, 23,62 s) y el
rechazo de import pendiente pasó (`1 passed`, 0,01 s).

El camino está conectado a `run_copy` y al restore por app: el manifiesto
firmado del punto contiene la historia portable y sus sobres cifrados. La
prueba MinIO publica un punto v3 firmado, interrumpe y reintenta esa
publicación, y lee/restaura la referencia exacta de app. El ensayo de restore
por app usa ese punto dividido con la historia portable, verifica la copia
previa de seguridad, interrumpe y reanuda el diario, y comprueba FileStore S3,
fuentes, identidad, sesiones, API keys y HTTP privado. Junto al restore de 129
apps en volumen vacío y los ensayos de poda y concurrencia, esto cierra la
aceptación de fase 4. La fase 3 conserva expresamente sus límites de frescura
y revocación pendientes; la evicción permanece apagada y la fase 5 sigue
supeditada a evidencia de saturación de tráfico activo.

Repetición del smoke MinIO de cron con el rebuild soportado. El contenedor
contiene `/tools/node_modules/@bytecodealliance/componentize-js` versión
`0.21.0`; `--starling-tools /tools` provee ese runtime aunque no haya un
ejecutable `starling` en `PATH`. El ensayo no reutilizó el fixture anterior y
escribió su evidencia en `/evidence/cron-retry-20261211.jsonl`.

```sh
docker exec -e PATH=/tmp/minio-bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify \
  python3 /smoke/with-minio.py python3 /smoke/durable-wakes.py --case cron \
  --binary /src/kernel-rs/target/debug/konae \
  --kernel-cli /src/kernel-rs/target/debug/konae \
  --functions-runner /src/kernel-rs/functions-runner-wasm/target/release/konae-functions-runner-wasm \
  --functions-preparer /src/kernel-rs/functions-prepare/target/release/konae-functions-prepare \
  --starling-tools /tools --source-builder /evidence/konae-source --bun /tmp/bun \
  --typst /tmp/typst-0.14.2 --evidence /evidence/cron-retry-20261211.jsonl
```

Resultado: `exit 0`, `failures: []`. El rebuild soportado extrajo fuentes
publicadas, reconstruyó `dist/`, instaló el artefacto con digest
`b08723f6dc749785e837eedc1b1dc60b32ef2024a3c073d6643a38c7a7969dd4`, borró
`rebuild-pending`, y el login posterior devolvió ambas filas de factura. Antes
del claim, MinIO confirmó cero slots; tras recuperar hubo una ejecución y una
fila. En el corte antes del PUT de cabeza, la fila de negocio ya estaba
confirmada, el slot seguía en `completed=0`, el PUT de segmento respondió 200 y
el PUT de cabeza quedó sin respuesta; tras recuperar pasó a `completed=1` y las
ejecuciones fueron de 2 a 3. En el corte después del PUT de cabeza, la respuesta
200 se perdió; la fila siguió única, el slot terminó en `completed=1` y las
ejecuciones fueron de 3 a 4. Ambas recuperaciones permanecieron en el mismo
minuto UTC y esperaron los 17 s del lease sin relajar el fencing. El JSONL
contiene las filas, lecturas de rutas, PUT de segmentos/cabezas y logs de cada
restart.

### Seguimiento de referencias exactas y protección frente a poda

El punto de instalación firmado ahora contiene
`.konae/copy-v3-app-points.json`: el ID exacto de cada punto de app que compone
ese corte. El restore valida versión, identidad y orden temporal, exige que
las referencias coincidan con el catálogo y abre esos IDs exactos. Los puntos
v3 antiguos sin el archivo conservan la selección compatible por timestamp.
Antes de publicar puntos nuevos, la copia lee las referencias de todos los
puntos de instalación aún retenidos; la poda por app preserva esos puntos y
falla si alguno referenciado ya falta.

Evidencia reproducible:

```sh
cargo test --offline --locked --manifest-path kernel-rs/Cargo.toml -p konae-backup --lib \
  blocks::tests::pruning_keeps_points_referenced_by_a_retained_parent_manifest \
  -- --exact --test-threads=1
PATH=/private/tmp/konae-durable-minio:$PATH python3 tests/smoke/with-minio.py \
  cargo test --offline --locked --manifest-path kernel-rs/Cargo.toml -p kernel --lib \
  copies::tests::integrity::v3_split_streams_restore_required_apps_from_s3_when_the_combined_point_is_lost \
  -- --exact --test-threads=1
```

Resultados: protección de retención `1 passed`; MinIO con 129 apps y dos
cortes `1 passed` en 247,63 s. La integración lee el manifiesto exacto, verifica
129 referencias, confirma el punto nuevo de una app y el punto anterior de una
app sin cambios, restaura desde S3 y rechaza el punto de una app eliminado con
el ID afectado en el error.

Comandos de cierre de fase 4 y resultados:

| Ensayo | Comando | Resultado |
| --- | --- | --- |
| Restore por app desde punto dividido con copia de seguridad e interrupción | `docker exec -e PATH=/tmp/minio-bin:/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify python3 /smoke/with-minio.py cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p kernel --lib installation::historical_restore::tests::interrupted_restore_survives_disk_loss_and_replaces_latest_heads -- --ignored --exact --test-threads=1 --nocapture` | `1 passed` en 53,25 s. El ensayo llama el restore por app soportado desde un punto v3 firmado con historia portable, verifica el punto previo de seguridad, interrumpe después del primer store y reanuda el diario. Las cuatro bases regresan al punto seleccionado; usuarios permanecen, sesiones se invalidan, la API key vigente sigue activa y la revocada sigue revocada. Confirma fuentes exactas, digest de build, FileStore S3 y app vecina sin cambios. HTTP privado: anónimo y sesión antigua 401, propietario 200 con bytes/hash correctos, otro usuario 404. |
| Copia dividida interrumpida antes de firmar el punto de instalación | `docker exec -e PATH=/tmp/minio-bin:/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify python3 /smoke/with-minio.py cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p kernel --lib copies::tests::integrity::interrupted_split_publication_retries_without_signing_a_partial_installation_point -- --ignored --exact --test-threads=1` | `1 passed`; el punto de instalación anterior siguió siendo el último tras fallar, y el reintento publicó un corte completo que restauró la fila nueva. |
| Concurrencia, interrupción y retención v3 | `docker exec -e PATH=/tmp/minio-bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify python3 /smoke/with-minio.py python3 /smoke/block-retention.py --worker /src/kernel-rs/target/debug/deps/konae_backup-63400099074b6268 --mc /tmp/minio-bin/mc --require-s3 --report /evidence/phase4-block-retention.json` | Exit 0 para directory y S3: dos writers concurrentes; writer y collector muertos después del mark; restore offline con usuario MinIO read-only; retry de poda; 54/1.080 puntos y 56/1.083 objetos retenidos. JSON: `/private/tmp/konae-cron-minio-verify/phase4-block-retention.json`. |
| Guardas de restore por app | `docker exec -e PATH=/usr/local/rustup/toolchains/1.91.1-aarch64-unknown-linux-gnu/bin:/usr/local/bin:/usr/bin:/bin konae-cron-verify cargo test --offline --locked --manifest-path /src/kernel-rs/Cargo.toml -p kernel --lib copies::tests::app_restore_ -- --test-threads=1` | `2 passed`; evita caer al restore completo si falta almacenamiento y limita revocaciones a la app seleccionada. |
| Poda de referencias exactas | `cargo test --offline --locked --manifest-path kernel-rs/Cargo.toml -p konae-backup --lib blocks::tests::pruning_keeps_points_referenced_by_a_retained_parent_manifest -- --exact --test-threads=1` | `1 passed`; una app referenciada permanece accesible mientras se poda el resto. |

El restore operativo es `konae restore --from <repositorio-v3> --copy
<punto-de-instalación> --app <app-id>`; está documentado en
[`docs/operate.md`](../operate.md). Antes de reemplazar datos toma una copia
de seguridad completa verificada (o usa el punto explícito ya seleccionado),
comprueba fuentes publicadas, aplica el registro firmado de revocaciones,
invalida sesiones de la app y conserva los stores de las demás apps. El test de
MinIO interrumpe y reanuda el diario de publicación de esa app. La prueba de
129 apps anterior cubre restore completo en volúmenes vacíos; el nuevo ensayo
de poda cubre escritores concurrentes y recuperación del collector.
