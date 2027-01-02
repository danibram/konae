# Actualizar Konae mientras las apps siguen en uso

Revisión operativa del 13 de diciembre de 2026. Abarca el repositorio, el binario local y pruebas con MinIO. El supervisor, el proxy, el volumen, los registros de incidentes y la latencia del proveedor de la instalación real quedan por verificar. Las cifras objetivo son propuestas para decidir si avanzar.

**El primer cambio debe impedir que demos por buena una actualización con una app caída.** Una vez cubierta esa prueba, un cambio de interfaz debe poder salir sin tocar el Kernel. Cuando cambie el Kernel, el operador debe tener ensayados el relevo y la vuelta atrás con las versiones que va a usar.

## Qué sabemos

La [medición de carga y relevo](evidence/carga-y-relevo-2026-12-13.md) recoge los tiempos con una y cien apps adicionales, el tráfico de S3 y las escrituras verificadas entre procesos.

- En una prueba retiré el directorio publicado de una de dos apps con el proceso parado. Tras arrancar, esa app devolvió 404, la otra sirvió su página y `/_konae/health` indicó `ok` antes y después. [La recuperación de fuentes](../../kernel-rs/kernel/src/installation/source_objects.rs) puede marcar una publicación para reconstrucción. [La salud de la instalación](../../kernel-rs/kernel/src/server/http.rs) no comprueba cada página. Este caso reproduce una forma de fallo. Para atribuirle un incidente anterior faltan sus registros.
- En [dos tandas de 30 reinicios limpios](evidence/reinicios-2026-12-13.md) del mismo binario, el p95 desde el cierre hasta una lectura autenticada fue de **1,608 s y 1,512 s**, respectivamente. Incluye la primera página. No hubo descargas de instantáneas, segmentos ni accesos a los dos adjuntos durante el arranque y la lectura. Hubo una mediana de 21 operaciones S3. Falta medir esperas de clientes durante una actualización real.
- [La prueba de reinicio](../../tests/smoke/durable-restart.py) ya cubre sesiones, caída, caché alterada, adjunto ausente y conexiones en espera entre procesos. [El flujo de recuperación](../../.github/workflows/recovery.yml) corre en PR, por calendario y a petición. [El de publicación](../../.github/workflows/release.yml) permite publicar sin demostrar el salto desde la versión instalada a esa imagen exacta y la vuelta.
- La [evidencia anterior](evidencia-apps-durables.md) documenta aperturas, trabajos pendientes y recuperación. Conservar esas pruebas. El nuevo trabajo conecta sus resultados con la decisión de desplegar.

## Prioridades y orden de entrega

Cada fila termina con una prueba que el operador pueda repetir. P0 cubre la siguiente actualización según el tipo de cambio. P1 elimina dependencias y limita el daño de un fallo. P2 requiere una medición que justifique el coste. La [comparativa de mecanismos y alternativas](referencias-operacion.md) recoge las fuentes de las decisiones.

| Orden | Responsable en el proyecto | Entrega y criterio para cerrarla |
| --- | --- | --- |
| P0.1 | Operación y Deployments | Detectar la publicación ausente, identificar la app afectada y parar la promoción sin reiniciar las sanas. |
| P0.2 | Release y pruebas | Ensayar imagen instalada → candidata → anterior. El informe identifica los artefactos, valida datos y decide si se puede revertir. |
| P0.3 | Editor y empaquetado | Publicar y revertir la interfaz con el mismo proceso, dos pestañas y una app que sigue escribiendo. Puede avanzar junto a P0.2. |
| P0.4 | Servidor y supervisor | Medir el relevo bajo tráfico, conservar el puerto, drenar trabajo y conciliar respuestas perdidas sin duplicar operaciones. |
| P0.5 | Instalación y SQLite | Demostrar que el reinicio ordinario respeta el presupuesto con apps dormidas y que el fallo de una base solo reconstruye lo necesario. |
| P1.1 | Deployments y Files | Servir una revisión íntegra sin `dist` local. Un CSS público no abre SQLite de la app ni lee adjuntos. |
| P1.2 | Kernel y trabajos | Saturar una app, mantener el servicio de otra y recuperar los trabajos vencidos sin repetir efectos. |
| P1.3 | Almacenamiento y copias | Acotar disco, memoria, objetos y coste. Ensayar limpieza concurrente y recuperación independiente. |
| P1.4 | Recuperación | Preparar y verificar una restauración aparte. Limitar la parada a la app afectada cuando se pueda demostrar el aislamiento. |
| P2 | Rendimiento | Ajustar lotes, delegar transferencias o repartir nodos solo cuando una prueba identifique el límite. |

## P0. Qué tiene que pasar en cada actualización

### 1. Comprobar el servicio que usa la gente

Separar tres preguntas. ¿Responde el proceso? ¿Tiene el escritor el volumen, la autoridad vigente para escribir y el catálogo listo? ¿Devuelve la app la revisión y los datos esperados? Solo la segunda decide cuándo entregar tráfico al sustituto. La tercera condiciona la promoción y señala fallos locales. Una app rota no debe provocar un ciclo de reinicios de toda la instalación.

1. Al publicar, registrar la revisión y las huellas de los recursos necesarios. Antes del cambio, contrastar las publicaciones esperadas con las rutas habilitadas y los recursos disponibles. Incluir dominios y alias. Distinguir bajas, suspensiones y borradores. Para publicaciones antiguas, crear el inventario una vez fuera del arranque. Conservar una copia verificada del build activo y del anterior hasta completar P1.1.
2. Comprobar por el dominio externo una página con contenido esperado y una lectura autorizada. Mantener una app sintética con dos usuarios, una fila privada y un adjunto. Solo ahí hacer una escritura con identificador único, leerla y probar que el otro usuario no la ve. En apps reales, usar sondas de lectura acordadas. Si la línea base ya falla, registrar el incidente antes de cambiar nada.
3. Repetir después del relevo. Comprobar siempre la app sintética, las críticas y las publicaciones modificadas. Verificar el resto por turnos en segundo plano, con límite de concurrencia y antigüedad visible. Un cambio global de formato exige comprobar la compatibilidad del conjunto en el ensayo previo. Evitar abrir todas las bases al arrancar.
4. Hoy [reconstruir el build](../operate.md#rebuild-a-recovered-publication) exige parar el servidor y puede producir bytes distintos. El objetivo es recuperar la misma revisión verificada, comprobarla y activar solo esa app. Cambiar el binario por sí solo no repone archivos ausentes. Si falta una prueba de integridad, mantener aislada la app y avisar al operador.

### 2. Automatizar la decisión de desplegar

La [guía de despliegues graduales de Google](https://sre.google/workbook/canarying-releases/) propone comparar el candidato con una referencia. Preparar dos entornos desechables independientes con el mismo escenario. Nunca conectar dos escritores al mismo historial activo.

| Cuándo | Qué ejecutar | Qué impide continuar |
| --- | --- | --- |
| En cada PR | Pruebas rápidas de rutas, permisos, sesión, escritura, ausencia de build y recuperación según los componentes tocados. | Datos distintos, acceso indebido, falsa aprobación o trabajo nuevo por app dormida. |
| Al preparar la versión | Construir una vez. Antes de promover la imagen, probar por digest y arquitectura la anterior soportada, la candidata y la vuelta sobre el estado escrito por la candidata. Aislar correo, llamadas, credenciales y tareas externas. | Falta evidencia del artefacto exacto o la transición rompe el contrato declarado. |
| Antes de desplegar | Contrastar la versión realmente instalada con la ensayada. Si difiere, ensayar ese salto. Verificar espacio, claves recuperables, punto de recuperación y disponibilidad de ambas imágenes. Descargar antes de parar. | No hay ruta de recuperación probada, falla la línea base o falta capacidad para conservar ambas revisiones. |
| Tras el relevo | Validar digest en ejecución, sondas, errores y latencia frente a la línea base durante una ventana inicial de 5 minutos. | Detener la promoción al primer fallo de integridad o de permisos. Ante fallos de servicio, aplicar la tabla de incidencias. |
| Por calendario | Cada noche, escala y fallos inducidos. Cada semana, restauración aislada. Antes de cambiar formatos, repetir las restauraciones afectadas. | Un fallo abre una incidencia y bloquea la siguiente transición afectada hasta repetirla con éxito. |

Ejecutar los ensayos largos fuera de la ventana de sustitución, mientras la versión activa sirve tráfico. Para cambios exclusivos del editor, comprobar su compatibilidad con el Kernel instalado y omitir el ensayo de sustitución del proceso. Entregar un solo informe por actualización con versiones, configuración sin secretos, pruebas, tiempos, primer fallo, reversión admitida y resultado. Reutilizar la evidencia del mismo digest y configuración. El operador necesita una decisión automática sin recorrer las apps a mano.

Aplicar [lectores compatibles antes de los nuevos escritores](https://aws.amazon.com/builders-library/ensuring-rollback-safety-during-deployments/) y [migraciones por etapas](https://stripe.com/blog/online-migrations) a esquema, recibos, catálogo, manifiestos y copias. Primero leer ambos formatos, después migrar por lotes reanudables y comparar resultados. Activar la nueva escritura cuando la versión de retorno sepa leerla. Retirar el formato antiguo tras la ventana de retorno y conservar lectores para las copias retenidas. Si un salto exige mantenimiento, declararlo aparte y bloquear la vía automática.

### 3. Sacar el editor del reinicio

La [imagen](../../Dockerfile.konae) incluye la interfaz. [El servidor](../../kernel-rs/konae/src/editor/mod.rs) admite un directorio externo. Producir un artefacto del editor por separado, instalar recursos versionados y cambiar el índice al final. Mantener el editor incluido como opción para instalaciones sencillas. Probar pestañas antiguas, rutas reservadas, caché y vuelta al índice anterior. Cuando cambie la API, desplegar primero un Kernel compatible con ambas interfaces. [Alternativa con proxy y criterios](publicaciones-en-s3.md#1-publicar-la-interfaz-del-editor-por-separado).

### 4. Medir el relevo completo y las escrituras

- Usar el [puerto heredado](../operate.md#keep-http-connections-queued-during-an-upgrade) si el supervisor real lo permite. En contenedores verificar la entrega del descriptor o usar una cola limitada en el proxy antes de enviar peticiones. El primer cambio de propietario del puerto puede exigir una parada programada.
- Dejar de admitir trabajo nuevo, terminar solicitudes admitidas, drenar Usage y tareas, cerrar bases, liberar el volumen y arrancar el sustituto. [El cierre](../../kernel-rs/kernel/src/server/state.rs) ya procesa varias apps en paralelo. Medir las esperas por fase y configurar el margen del supervisor por encima del drenaje observado. Si vence el plazo, tratar el cierre como incierto.
- Mantener lecturas y escrituras antes, durante y después. Registrar conexiones rechazadas, expiraciones, hueco entre respuestas correctas, primera escritura confirmada y latencia máxima. Publicar la capacidad de la cola y la espera permitida por el cliente. Ensayar cola llena, sustituto fallido, conexiones persistentes, cargas a medias y los puertos separados de SMTP y FTPS. Una cola puede introducir espera y no traslada flujos abiertos.
- Para una respuesta perdida, consultar el resultado antes de repetir. [Una clave de reintento](https://aws.amazon.com/builders-library/making-retries-safe-with-idempotent-APIs/) debe vincular app, actor, acción y argumentos. Guardar resultado y cambio en la misma transacción, rechazar otra intención con la misma clave y cubrir el plazo de reintento. Hasta tener esa garantía por operación, prohibir repeticiones automáticas de mutaciones ambiguas. Verificar aparte los efectos externos.

### 5. Hacer que el trabajo dependa de lo que cambió

Mantener [SQLite local y la confirmación remota](../adr/0018-s3-holds-the-confirmed-sqlite-history.md). Con cierre limpio, validar el recibo y la cabeza confirmada. Si hay un tramo posterior enlazado, aplicar solo ese WAL. Si divergen, reconstruir la base afectada. Probar recibo corrupto, disco lleno, bloqueo ocupado, caída tras confirmar y S3 lento o inaccesible. Conservar la sesión tras cierre limpio y rechazar la sesión anterior cuando no se pueda probar su vigencia. Nunca declarar éxito de una escritura protegida sin confirmación.

Contar por fase los recorridos del [catálogo](../../kernel-rs/kernel/src/installation/app_catalog.rs), [fuentes](../../kernel-rs/kernel/src/installation/source_objects.rs) e [índice de caché](../../kernel-rs/kernel/src/app_recovery/cache.rs). Cero descargas no implica coste constante. Si el recorrido domina, mantener un índice incremental verificable y reservar el barrido para reparación. Medir por separado la [apertura de bases y preparación de Functions](../../kernel-rs/kernel/src/server/startup.rs). Aplazar cada recurso hasta su primer uso solo si se mantienen autorización, revocaciones y contrato del adaptador.

## P1. Reducir el coste y el alcance de cada fallo

### 1. Separar publicación, datos y adjuntos

La respuesta a qué queda en disco cambia por etapa. Hoy la instalación con S3 todavía depende de archivos locales además de SQLite. En el diseño propuesto, perder una caché solo obliga a recuperar lo solicitado. El [plan de publicación](publicaciones-en-s3.md) detalla las siete decisiones y sus alternativas.

| Contenido | Dónde queda y cuándo se lee |
| --- | --- |
| Bases de la instalación y de la app | SQLite y diarios en disco. S3 conserva la historia confirmada. Una base cerrada verificable se puede reutilizar. |
| Identidad, configuración y exclusión del escritor | Mantener el estado operativo del nodo y custodiar las claves fuera del volumen. Probar el reemplazo del nodo sin reutilizar un bloqueo activo. |
| HTML y recursos públicos | Guardar bytes exactos y manifiesto privado por revisión en S3. Activar la referencia al final. Descargar bajo demanda y permitir una caché local descartable. |
| Fuentes y Functions | Leer fuentes para editar, publicar o exportar. Mantener el código de servidor privado. Prepararlo con el adaptador compatible cuando se necesite. |
| Adjuntos | Mantener objetos privados en S3. Consultar permisos vigentes y transferir el objeto pedido. Evitar sincronizar una carpeta de adjuntos al arrancar. |
| Temporales y cachés | Poner límites de espacio y tiempo, limpiar tras interrupciones y conservar cualquier ejemplar único hasta verificar su sustituto. |

Empezar con una app sintética. Subir solo los bytes ausentes, verificar las huellas y comparar la respuesta antigua con la nueva antes de cambiar la referencia. Interrumpir la publicación antes y después de confirmarla. Una pestaña antigua debe encontrar sus recursos sin recuperar permisos revocados. Probar dominio reasignado, app suspendida, CSP y rutas de Functions. Mantener el camino completo para respuestas privadas o dinámicas. Migrar el resto por lotes fuera del arranque.

[Files](../../kernel-rs/kernel/src/files/index.rs) vuelve a serializar el índice JSON entero al publicar una subida. Medir CPU y bytes del índice al añadir un archivo con 0, 100 y 9.999 existentes, y verificar el rechazo del 10.001. Si el coste crece por el índice, dividirlo o registrar cambios incrementales antes de delegar transferencias. Una URL firmada no reduce ese trabajo.

### 2. Evitar que una app agote los recursos de otra

Ya existen límites de [apertura en frío](../../kernel-rs/kernel/src/app_lifecycle.rs), [SQL](../../kernel-rs/kernel/src/server/throttle.rs), [Functions](../../kernel-rs/kernel/src/functions/runtime.rs) y [transferencias](../../kernel-rs/kernel/src/server/transfers.rs). Comprobar qué ocurre cuando coinciden. Aplicar [límites separados de capacidad](https://learn.microsoft.com/en-us/azure/architecture/patterns/bulkhead) y turnos por app en las colas que muestren esperas. Reservar capacidad para tráfico interactivo y limitar copias, mantenimiento y reintentos. Empezar dentro del proceso.

Saturar A por separado con SQL, Functions, transferencias y trabajos vencidos, y luego combinar las cargas. Medir en B errores, espera y p95 frente a B sola. Reiniciar con varios [vencimientos](../../kernel-rs/kernel/src/installation/app_wakes.rs) pendientes. Verificar cada ejecución por identificador, retraso máximo y orden cuando importe. Ante una entrega incierta de correo o una llamada externa, conservar el estado para conciliación. Probar la caída después del envío y antes de guardar la respuesta.

### 3. Poner límites al crecimiento

El [límite de caché](../../kernel-rs/kernel/src/app_recovery/cache.rs) de 20 GiB cubre imágenes cerradas. Presupuestar también bases activas, WAL, builds, temporales, cuarentenas, registros y copias. Medir espacio libre e inodos antes de publicar, migrar o restaurar. Si falta espacio, aplazar trabajo pesado y avisar antes de afectar al escritor. Registrar por operación GET, HEAD, PUT, LIST, bytes y coste estimado según la tarifa del proveedor.

Para limpiar S3, marcar referencias de publicaciones activas y anteriores, borradores, cargas en curso, historias, copias retenidas y registros de revocación. Simular primero. Tras un margen de seguridad, volver a comprobar la generación antes de eliminar huérfanos. Cancelar ante cambios o un inventario incompleto. Cruzar el ensayo con publicación, restauración y paginación. Verificar después la copia retenida más antigua y la más reciente.

### 4. Recuperar sin perjudicar a las demás apps

La [restauración en caliente](../operate.md#restore-one-running-app) permite volver a un punto firmado de la misma publicación y dominio. El operador activa el control local en un directorio privado. El comando prepara el punto, comprueba los datos y la publicación, toma una copia de seguridad y drena la app elegida. Revisa las versiones de las fuentes y las cuatro historias SQLite al bloquearla. Si cambiaron, cancela la restauración.

La prueba escribe una fila mientras la copia está en curso y comprueba que se conserva al cancelar. En el siguiente intento verifica la fila del punto elegido, el archivo privado, el cierre de la sesión anterior y la continuidad de otra app. Repite las lecturas después de reiniciar. El ensayo usa un directorio v3 y MinIO con un repositorio v3 en S3.

Un cambio de publicación o dominio, una reconstrucción pendiente o una identidad de proyecto distinta requieren el [procedimiento con parada](../operate.md#restore-one-app-from-a-split-v3-copy). Si la sustitución queda interrumpida después de registrar la operación, la app afectada queda cerrada. Reiniciar el Kernel permite reanudarla. Comprobar la [copia independiente](../recovery-drill.md) en un volumen aislado antes de confiar en ella.

| Fallo | Pérdida admisible propuesta | Tiempo objetivo inicial en el escenario pequeño |
| --- | --- | --- |
| Pérdida del volumen con bucket y claves intactos | Cero escrituras protegidas confirmadas perdidas. | 15 minutos hasta la primera lectura y escritura correctas en el nodo de sustitución. |
| Pérdida del almacén principal | Hasta 24 h si la copia independiente diaria se ha verificado. Alertar antes de superar esa edad. | 60 minutos desde la declaración del incidente, incluida la recuperación de claves. |
| Error humano en una app | Elegir un punto anterior al error y cuantificar los cambios posteriores que se descartarían. Conservar el estado previo al reemplazo. | Medir preparación y pausa por separado. Exigir cero interrupciones en la app vecina antes de habilitar la restauración en servicio. |

Validar estos objetivos con el volumen real antes de ofrecerlos. Medir por separado la duración de restaurar todas las apps. Exportar una app e importarla en otra máquina sin acceso al bucket original sigue siendo una prueba obligatoria de portabilidad.

## P2. Cuándo añadir complejidad

| Opción | Condición que la justifica | Ensayo que decide |
| --- | --- | --- |
| Ajustar lotes SQLite | Los viajes de confirmación a S3 dominan la escritura. [Ya hay lotes](../../kernel-rs/kernel/src/actions/group_commit.rs) de hasta 8 y cola de 64 para mutaciones elegibles. | Comparar latencia con una petición y con ráfagas. Cortar cada fase y conciliar resultados. Mantener las exclusiones de efectos laterales. |
| URL firmadas | La transferencia de bytes satura el Kernel después de separar inventarios. | Clave temporal única, cuota, caducidad, reutilización, huella y publicación única. Mantener el paso por Konae para revocación inmediata. |
| Proxy estático independiente | Una página pública tiene que seguir respondiendo aun con el Kernel parado y la espera de la cola resulta excesiva. | Probar revocación, suspensión y cambio de dominio con caché caliente antes de delegar rutas. |
| Más nodos | Las apps activas agotan el nodo aun con límites y trabajo de fondo acotado. | Seguir [ADR-0022](../adr/0022-control-plane-and-sharded-kernel-nodes.md). Mover una app, demostrar exclusión del escritor anterior y medir el coste de operación. El número de apps dormidas por sí solo no lo justifica. |

## Presupuestos y señales para operar

Usar la misma carga y el mismo historial para referencia y candidato. Primero RustFS, después el proveedor real con datos sintéticos. Registrar CPU, RAM, disco, red, versión, perfil de carga y tamaño de datos. Estos objetivos completan los [presupuestos de escala](escalar-apps-durables.md#presupuestos-y-ensayos-para-validar-la-caché-a-escala).

| Ensayo | Umbral inicial para avanzar |
| --- | --- |
| Editor | Cero reinicios del Kernel, errores inesperados o pérdidas de sesión. |
| Relevo limpio | 30 ciclos con 30 ms añadidos por solicitud S3. p95 inferior a 3 s desde SIGTERM hasta lectura autenticada. Dentro de la capacidad publicada de la cola, cero errores inesperados y cada escritura confirmada exactamente una vez en los datos. |
| Reposo y apertura | 1, 100 y 1.000 apps dormidas sin vencimientos en el ensayo corto. Cero aperturas o descargas de fuentes, builds y adjuntos de esas apps. Con caché válida, cero GET de instantáneas y WAL. |
| Capacidad nocturna | 1, 128, 1.000 y 10.000 instaladas, hasta 32 activas fijas en 2 vCPU y 4 GiB. Reposo del Kernel inferior a 256 MiB y apps residentes por debajo de 1 GiB. Lectura caliente p95 inferior a 10 ms y apertura fría pequeña inferior a 1 s. |
| Vecina bajo carga | Cero errores añadidos en B y degradación de su p95 inferior al 20 % frente a la misma carga sin A. Medir rechazos de A y recuperación de la cola. |
| Copias | Pausa global inferior a 100 ms. Con 15 apps cambiadas de 10.000, separar bytes nuevos, lecturas de verificación y coste de recorrer el catálogo. |

Registrar [latencia, tráfico, errores y saturación](https://sre.google/sre-book/monitoring-distributed-systems/) por clase de petición, versión y fase. Correlacionar por identificador de operación en registros privados. Evitar etiquetas de métrica por cada app, secretos, argumentos y contenidos de usuarios. Con 30 ciclos publicar mediana, p95 y máximo. Reservar p99 para series largas.

| Señal | Respuesta del operador |
| --- | --- |
| Una página falla y el proceso responde | Detener la promoción, comparar ruta, acceso, revisión y build. Recuperar la revisión afectada. Si también fallaba antes, tratarlo como incidencia previa. |
| Fallan varias apps tras el cambio | Comprobar proxy, cola, escritor y S3. Si la candidata es la causa y la vuelta está ensayada, detenerla, verificar la liberación del volumen, volver al digest anterior y repetir las sondas. |
| Formato incompatible o autoridad del escritor incierta | Bloquear nuevas escrituras afectadas. Preservar el estado y recuperar en aislamiento. No sobrescribir datos nuevos con una copia antigua para revertir código. |
| S3 se degrada, el disco se llena o las copias envejecen | Reducir trabajo de fondo prescindible, proteger el espacio de escritura y alertar por pérdida de servicio o riesgo de incumplir el objetivo de recuperación. Registrar la causa y repetir la prueba tras corregirla. |

## Primera entrega verificable

Convertir el [404 reproducible](evidence/reinicios-2026-12-13.md#falta-el-directorio-publicado) en una prueba del verificador de despliegue. Hacer que la prueba falle si el verificador aprueba solo por salud, y que pase tras recuperar la revisión. Conectar después la prueba al artefacto de release y publicar el informe de ida y vuelta. El cambio del editor puede salir de forma independiente en cuanto demuestre que conserva el proceso y las sesiones. Ninguno de estos pasos requiere migrar todas las apps a un formato nuevo.

## Resultado de los ensayos del 13 de diciembre

El [procedimiento](../operate.md#measure-two-apps-on-the-same-writer) usa un binario optimizado, dos hilos de Tokio, MinIO local y 30 ms de retraso por petición. Publica dos apps activas y añade las que se indican en la tabla. Cada columna recoge una ejecución. Los tiempos dependen del equipo. No son percentiles de una flota.

| Medida | [1 dormida](evidence/capacity-1.json) | [100 dormidas](evidence/capacity-100.json) |
| --- | ---: | ---: |
| Proceso listo tras reinicio limpio | 734 ms | 729 ms |
| Ambas apps leídas con sus sesiones | 1.898 ms | 1.598 ms |
| Solicitudes a las apps dormidas | 0 | 0 |
| Descargas de instantáneas, datos de app o segmentos WAL | 0 | 0 |
| Escrituras comprobadas tras el reinicio | 41 de 41 | 41 de 41 |
| Escrituras por segundo con un cliente | 14,25 | 10,42 |
| Escrituras por segundo con ocho clientes | 55,85 | 44,37 |
| p95 de lectura de B en reposo | 6,84 ms | 9,70 ms |
| p95 de B durante las transferencias | 47,71 ms | 71,42 ms |
| Lectura de B con la subida del objeto retenida | 1,57 ms | 95,94 ms |
| Lectura de B con la confirmación compartida retenida 250 ms | 369,54 ms | 275,80 ms |

### Decisiones

1. Mantener el límite de ocho acciones por lote. En ambas ejecuciones, ocho escrituras en serie necesitaron ocho confirmaciones de la app. Las 32 concurrentes también necesitaron ocho. El ensayo de fallo exige que el escritor confirme en S3 antes de responder y que impida lecturas tras una publicación fallida.
2. Priorizar el trabajo compartido de las transferencias. Dos archivos provocaron diez u once actualizaciones de la referencia de la instalación. Cada objeto tuvo un PUT y un GET solicitado por el lector. B pudo leer durante la pausa del objeto y esperó durante la de la instalación. El p95 de B incumple el objetivo del 20 %. Una URL firmada dejaría intacta esa espera. Antes de cambiar el protocolo, separar las escrituras de cuota, recibo, auditoría y catálogo en la medición. Probar cualquier reducción de confirmaciones con reenvío del mismo identificador, cancelación, pérdida de respuesta y cambio de permisos. Mantener las comprobaciones de borrado y de vigencia del escritor.
3. Mantener el relevo con el puerto abierto y medirlo en el supervisor real. El [ensayo de 30 ciclos](evidence/traffic-p0.json) cubre el proceso local. Aún hay que probar la cola y el proxy de la instalación durante una actualización real.
4. Mantener un nodo mientras se mide el límite de las apps activas. La prueba con 100 dormidas no demuestra el coste de 1.000 o 10.000. Las pruebas grandes necesitan un volumen de ensayo con espacio para todas las publicaciones.

### Límites pendientes

La copia de 129 apps con 518 bases abrió 388 lectores y dejó entrar a los escritores a los 1.088 y 621 ms. Cumple el límite de seguridad de dos segundos y supera el objetivo de 100 ms. La restauración en caliente cubre la misma publicación. Cambiar de versión sigue requiriendo la parada de la instalación. Conservar los objetos históricos mientras no exista una prueba de alcance que cubra copias, cortes pendientes y publicaciones concurrentes.

### Aislamiento después de cambiar la admisión

La app abierta ya comprueba su estado bajo el mismo bloqueo que protege la eliminación. En frío y tras un intento de eliminación dudoso sigue consultando el catálogo. Las comprobaciones de vigencia de SQLite y de permisos siguen activas.

En [cinco ensayos posteriores](evidence/warm-admission.json) B terminó la lectura mientras la instalación mantenía la confirmación retenida 250 ms. A conservó sus 41 filas en cada reinicio. Con 100 apps dormidas B leyó en 66,1 ms durante la retención y su p95 durante las transferencias fue de 15,2 ms. La muestra anterior dio 275,8 y 71,4 ms. El objetivo relativo del 20 % sigue sin cumplirse en todas las fases.

El ensayo de catálogo ejecuta la preparación del Kernel con tablas de instalación, rutas y vencimientos sintéticos. Con 1.000 y 10.000 registros tardó 2,26 y 4,21 ms respectivamente, sin abrir apps ni leer sus referencias remotas. La medición excluye el arranque del proceso, la creación de las publicaciones y el acceso a S3. El ensayo integral con publicaciones reales llegó a 100 dormidas.
