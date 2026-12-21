# Disco primario y réplica asíncrona en S3 para Konae

El [manual de operación](../disk-async.md) describe la versión experimental y las órdenes disponibles. Este plan incluye trabajo posterior al primer piloto. El almacenamiento síncrono conserva los contratos de [ADR-0018](../adr/0018-s3-holds-the-confirmed-sqlite-history.md) y [ADR-0021](../adr/0021-historical-copies-run-per-app-in-object-storage.md).

La primera entrega conserva todas las apps en disco. El Kernel toma una captura global al arrancar y tras cada intervalo. El Kernel comprueba S3 antes de recorrer los datos, reutiliza bloques cifrados y aplica la retención de v3. Una autoridad independiente registra el escritor y las revocaciones. No depende de recibir un aviso por cada commit. La protección ante dos máquinas con volúmenes clonados requiere aislamiento externo. Quedan pendientes el relevo con el proveedor, la prueba de corte eléctrico físico y la expulsión de apps.

## Decisión propuesta

Empezar con un Kernel escritor, un volumen persistente y una tarea supervisada que sube puntos coherentes por bloques. Para el piloto elegir `all` y mantener todas las apps en disco. La entrega inicial debe poder reiniciar y guardar sin S3. Activar la expulsión solo después de probar la restauración y la vuelta atrás.

- Para configurar una instalación nueva, consultar los [cuatro perfiles](#configuración-para-autoalojamiento).
- Para cambiar la instalación existente, seguir el [plan de migración](#migrar-la-instalación-actual-sin-perder-datos) y sus [límites de reversión](#vuelta-atrás).
- Para desarrollar el cambio, seguir las [siete entregas](#entregas-y-pruebas-que-las-desbloquean).

## Resultado que debe notar quien usa la app

Con S3 inaccesible, una persona puede entrar en una app residente, abrir una ficha privada, guardar una modificación, adjuntar un documento y volver a leer ambos tras reiniciar el Kernel. Esto incluye la instalación, la ruta, la publicación, la identidad y los permisos. Los proveedores externos como Google siguen teniendo su propia disponibilidad.

El Kernel responde "Guardado" cuando el volumen ha confirmado el cambio y todo lo necesario para recuperarlo. El operador ve por separado "Última copia remota verificada" y "Cambios pendientes". Una respuesta HTTP perdida sigue siendo ambigua para el cliente. No se repiten SQL, correos ni llamadas para averiguar su resultado.

| Incidente | Garantía y actuación |
| --- | --- |
| Cae S3 o el sincronizador | El Kernel usa solo el volumen para las apps residentes. Conserva los cambios y avisa del retraso. |
| Muere el proceso | El supervisor lo reinicia sobre el mismo volumen. SQLite y el diario local completan la recuperación sin consultar S3. |
| Se pierde el nodo | El sustituto arranca solo tras aislar al anterior y montar el volumen correcto. Exigir cero cambios confirmados perdidos en el ensayo del proveedor antes de ofrecer esa garantía. |
| Se pierde el volumen y todas sus réplicas | Solo se puede recuperar hasta el último punto remoto completo del alcance elegido. La ventana de pérdida puede crecer durante todo el corte. |
| Falta espacio | Reservar margen para WAL, recuperación y cierre. Rechazar nuevas escrituras antes de agotar el volumen. Conservar lectura segura y todos los datos pendientes. |

La migración debe preservar cada cambio confirmado en el origen. Tras activarla, la réplica asíncrona admite retraso. Si se exige pérdida cero incluso al destruir todo el almacenamiento primario, mantener el modo síncrono o exigir otra réplica síncrona independiente.

## Configuración para autoalojamiento

Primera versión con un destino privado por instalación. En una instalación nueva, el asistente pregunta "¿Qué quieres replicar en S3?" y preselecciona "Bases de datos y archivos" si el operador ha elegido conectar S3. El servidor sin configuración sigue arrancando con un solo directorio.

| Selección | Configuración propuesta | Se envía a S3 | Límites de recuperación |
| --- | --- | --- | --- |
| Solo disco | Sin configurar réplica | Nada por este mecanismo | El operador mantiene sus copias locales o externas. |
| Bases de datos | `databases` | Bases de instalación y de cada app, incluidos identidad, uso y secretos, y metadatos mínimos para verificarlas | Requiere los archivos, las fuentes y la configuración compatibles para reconstruir una app. |
| Archivos y assets | `assets` | Objetos de usuario, documentos, artefactos publicados y su inventario de versiones, tamaños y huellas | Sin filas, cuentas, secretos ni borradores. El inventario por sí solo nunca autoriza una descarga. |
| Ambos | `all` | Los dos conjuntos más fuentes publicadas, borradores, configuración recuperable, reglas, referencias y registro de revocaciones | Permite restaurar la instalación y, en una fase posterior, expulsar apps completas ya verificadas. |

Propuesta de configuración para un destino nuevo, con las credenciales y la clave de protección suministradas desde fuera del directorio de datos.

```dotenv
KONAE_DATA_DIR=/data
KONAE_STORAGE_MODE=disk-async
KONAE_STORAGE_S3_SCOPE=all
KONAE_STORAGE_S3_BUCKET=mi-konae
```

- Reutilizar la validación de conexión `KONAE_STORAGE_S3_*` y `KONAE_STORAGE_SECRET`. El ejemplo omite el endpoint, región, credenciales y clave. En un alta nueva, `disk-async` sin alcance toma `all`. Rechazar una configuración incompleta, un destino distinto del registrado o mezclarla con `KONAE_STORAGE_BOOTSTRAP`. Distinguir esos errores de que el endpoint no responda al arrancar una instalación válida.
- Conservar la semántica de `KONAE_STORAGE_*` sin el selector nuevo, incluida la inscripción síncrona que ya existe. Ni actualizar el binario ni quitar variables cambia la autoridad. Un marcador local versionado vincula instalación, volumen, modo, alcance, destino y generación. No admitir un directorio ya inscrito en otro modo hasta completar la conversión.
- Respetar `KONAE_S3_*` como almacén directo de archivos antiguo y `KONAE_COPY_*` como copias históricas independientes. No convertirlos al detectar credenciales. Mostrar qué sale del servidor por **cada** mecanismo. Rechazar destinos solapados o políticas incompatibles. Convertir `KONAE_DURABILITY_*` por la ruta existente antes de importar su historial, en un ensayo separado.
- Al ampliar el alcance, subir y verificar la nueva línea base antes de declararla protegida. Al reducirlo, cambiar de destino o desactivar S3, recuperar antes todo lo que solo exista allí, verificarlo y drenar pendientes. No borrar históricos al cambiar opciones. Posponer destinos múltiples, CDN y políticas de replicación diferentes por app.

## Cómo guardar y replicar

### 1. Un escritor local, dos tareas independientes

El Kernel conserva el bloqueo de la instalación durante toda su vida. Solo él abre conexiones de escritura y decide qué versión está activa. El servicio de sincronización consume capturas locales inmutables. Usar permisos restrictivos y el volumen cifrado para temporales y capturas que incluyan claves o datos privados. En la primera versión corre como tarea supervisada del mismo binario, con presupuesto propio de CPU, E/S, memoria, espacio y concurrencia. El supervisor reinicia la tarea si falla. Un proceso separado podrá consumir el mismo contrato después. Nunca habrá dos procesos manipulando el WAL vivo.

Para arrancar y servir una app residente no se pide a S3 una autorización de escritura, el catálogo ni una comprobación de frescura. Auditar también peticiones indirectas desde autenticación, restauración de fuentes, descarga privada, publicación, revocaciones, copias, mantenimiento y arranque de tareas. En el arranque ordinario de una instalación residente, el sincronizador realiza la primera conexión al bucket en segundo plano. El alta, la recuperación remota y la migración sí necesitan comprobar el destino.

Verificar antes de crear archivos que la ruta designada corresponde al volumen esperado. Mantener el identificador esperado en la configuración del servicio, fuera del volumen. En una instalación ya creada, un montaje ausente, una copia clonada sin promover o un marcador incompatible detiene el arranque. Un relevo entre máquinas requiere excluir al escritor anterior desde el almacenamiento o el hipervisor. Un bloqueo de archivo y un prefijo de S3 por sí solos no pueden impedir que dos máquinas escriban en copias distintas.

### 2. Qué debe quedar en disco antes de responder

- **SQLite.** Configurar y comprobar WAL y `synchronous=FULL` en cada conexión de escritura de este modo, incluidas las reutilizadas, administrativas, adjuntas, de identidad, de Functions y de trabajos. Registrar excepciones justificadas para bases temporales. En [app_data/database.rs](../../kernel-rs/kernel/src/app_data/database.rs) el ajuste común actual usa `NORMAL`. Evitar que una segunda configuración rebaje la garantía. Verificar que la plataforma y el volumen cumplen [la sincronización que SQLite solicita](https://www.sqlite.org/pragma.html#pragma_synchronous). Un error de sincronización bloquea nuevas escrituras afectadas hasta reconciliar el volumen.
- **Archivos.** Escribir un temporal en el mismo sistema de archivos, validar cuota, tamaño y huella, sincronizarlo, renombrarlo a una versión inmutable y sincronizar el directorio. Después confirmar el índice, los permisos y la referencia visible. Un fallo previo puede dejar un objeto huérfano, nunca una fila confirmada que apunte al vacío. Conservar las versiones fijadas para copias. Publicar borrados como versiones del inventario y retirar los bytes después de comprobar las referencias.
- **Publicación y operaciones compuestas.** Preparar la versión local con sus fuentes, artefactos, reglas y archivos antes de activarla. Vincular la migración al identificador de publicación en la transacción de datos. Registrar intención, pasos y resultado en un diario local durable para la actualización del catálogo y los cambios que abarquen varias bases. Resolver el diario antes de abrir la app o tomar un punto. Una transacción [WAL con bases adjuntas](https://www.sqlite.org/wal.html) no da atomicidad al conjunto. Si falta una prueba de qué versión corresponde, aislar esa app.
- **Efectos externos.** Guardar la intención con la mutación cuando compartan base. Si cruzan almacenes, reconciliar por identificador estable. Registrar el turno de cron antes de ejecutarlo. La sincronización nunca ejecuta acciones, correos o llamadas. Al recuperar en otra máquina retirar los envíos de resultado incierto según la política vigente.
- **Identidad.** Hacer efectiva una revocación en local de inmediato y registrar su evidencia durable en la misma operación recuperable. [El registro actual](../../kernel-rs/kernel/src/installation/recovery.rs) puede escribir directamente en destinos remotos. Separar esa entrega de la respuesta en el modo nuevo. Una restauración con posibles lagunas en las revocaciones queda en mantenimiento hasta reconciliar con evidencia independiente o invalidar y reemitir las credenciales afectadas. Una copia antigua válida puede contener permisos que ya se retiraron.

### 3. Recuperar la sincronización aunque el proceso muera justo tras el commit

La primera entrega replica **puntos de recuperación**, no promete restaurar cada transacción intermedia. Reutilizar [SqliteSnapshot](../../kernel-rs/backup/src/snapshot.rs) y las [copias por bloques](../../kernel-rs/kernel/src/copies/blocks.rs). Un punto fija versiones de bases y objetos compatibles y permite transmitir solo bloques ausentes. Para `assets` se fija el inventario de archivos sin enviar bases. Para `databases` se fijan las bases sin enviar bytes de archivos ni fuentes externas a ellas. Aplicar una lista explícita de componentes por perfil antes de preparar la subida. El restaurador rechaza un punto parcial como sustituto de una app completa. SQLite conserva su política normal de checkpoints. Evitar que la disponibilidad de S3 determine cuánto crece el WAL.

1. Antes de admitir el primer escritor de una app, persistir en el volumen una marca de "puede tener cambios" para esa apertura. Hacer lo mismo para la instalación antes de iniciar cualquier tarea y para cambios de archivos, borrados y configuración aunque no haya conexión SQL. Registrar una baja pendiente fuera de la carpeta de la app antes de eliminarla. Conservarla hasta que el catálogo remoto refleje la baja. Mantener las marcas fuera de las bases que se replican, bajo el bloqueo del Kernel. Si falla la marca, denegar la apertura para escritura.
2. Durante la apertura, contar cambios por generación y despertar al sincronizador al confirmar. Es una optimización. Si muere el proceso entre el commit y el aviso, el arranque vuelve a capturar toda unidad marcada. El [aviso WAL de SQLite](https://www.sqlite.org/c3ref/wal_hook.html) llega después del commit. Una cola escrita solo desde ese aviso perdería trabajo. Mientras haya escritores, conservar la marca aunque la réplica esté al día.
3. Bajo una barrera breve por app, esperar las operaciones compuestas, fijar lecturas de las cuatro bases presentes y reservar versiones de índices, archivos, fuentes, permisos y publicación. Anotar ausencias legítimas según el inventario. Soltar la barrera antes de copiar o usar la red. Materializar con la [API de backup de SQLite](https://www.sqlite.org/backup.html), limitar el tiempo de lectores fijados y abandonar la captura si supera el presupuesto. Conservar la marca y el último punto bueno.
4. Sincronizar en disco el manifiesto local preparado y sus referencias. Subir los bloques cifrados que falten y los inventarios inmutables. Validar contenidos, tamaños y autenticidad con las bibliotecas actuales. Publicar al final la referencia del punto mediante escritura condicional sobre la versión anterior. Identificar cada operación por instalación, generación, app, alcance e ID de punto. Tras un timeout releer la propuesta exacta. Reintentar de forma idempotente si procede. Ante otra generación, detener la publicación y verificar la exclusividad del escritor antes de continuar.
5. Registrar localmente el recibo verificado. Una tarea tardía nunca adelanta el estado de una generación posterior ni borra cambios nuevos. Si un reinicio ocurre después de publicar pero antes de guardar el recibo, reconciliar primero la referencia remota con el manifiesto preparado. Solo limpiar la marca bajo exclusión, con la unidad cerrada, sin operaciones pendientes y con su último punto verificado. Si S3 cae, cerrar las conexiones inactivas igualmente, conservar los datos, agrupar cambios y reanudar desde el último recibo. Limitar a una captura en vuelo por unidad y una nueva solicitada. No acumular una copia completa por minuto.
6. Crear un punto de instalación firmado con catálogo y configuración según el alcance e IDs **exactos** de los puntos de app. Los puntos parciales llevan su alcance y nunca se ofrecen como recuperación completa. Validar que el catálogo, las referencias de publicación, las dependencias entre almacenes y las revocaciones siguen siendo compatibles antes de publicar el padre. Repetir las capturas afectadas si cambiaron. Si falla un hijo, conservar el padre anterior y los hijos válidos. No reconstruir por "última fecha" ni recoger objetos referenciados por padres, operaciones en curso, históricos o apps expulsadas.

Empezar el ensayo con ciclos de 60 segundos para unidades con cambios y captura final al cerrar. Es un parámetro de prueba, no una cota de pérdida. Medir bytes leídos y subidos, espacio temporal, crecimiento del WAL, duración de barreras, coste por app y latencia de guardado. Si leer las bases modificadas completas resulta caro o no cumple el retraso acordado, evaluar segmentos WAL locales sellados antes de reciclar frames. No introducir esa segunda vía hasta demostrar que sobrevive a reinicios y checkpoints.

### 4. Conservar las Durable Apps

Separar tres decisiones. El catálogo indica dónde está el estado vigente, el ciclo de ejecución abre o cierra conexiones y el sincronizador informa si hay cambios pendientes. Una app cerrada puede seguir íntegra en el volumen y volver a abrir sin red.

| Situación | Autoridad y transición |
| --- | --- |
| Residente, abierta o cerrada | Disco. Una sola apertura concurrente. La app puede trabajar con la réplica atrasada. |
| Preparando expulsión | Sigue mandando el disco. Bloquear nuevas operaciones, drenar lectores, trabajos y entradas, capturar el estado final e incluirlo en un punto completo verificado. Cancelar si falla cualquier paso. |
| Expulsada | Solo en `all` y con permiso explícito. Fijar contra retención el punto remoto exacto y confirmar en el catálogo local su ID y generación antes de eliminar la carpeta. Mantener locales la instalación, las rutas, los vencimientos y el registro de residencia. |
| Despertando | Descargar el punto fijado en un directorio temporal, verificar y sincronizar. Instalar por renombrado, confirmar residencia local y habilitar solicitudes. Si se interrumpe, el catálogo decide qué versión manda. Sin S3, solo esa app devuelve un error temporal. |

Primero entregar residencia permanente. Después habilitar expulsión manual y por último automática con límites de espacio. Una app fijada como residente nunca se expulsa. No usar la limpieza de la caché antigua para borrar datos primarios. Las rutas privadas siempre comprueban identidad y reglas locales, incluso si un objeto ya está en S3.

## Migrar la instalación actual sin perder datos

La migración cambia quién confirma las escrituras. Implementar una orden de operador offline, por ejemplo `konae storage-migrate`, con fases reanudables `plan`, `stage`, `verify`, `activate`, `status` y `rollback`. Son nombres propuestos. [storage-convert](../operate.md#convert-legacy-app-recovery) hace otra conversión. No reutilizar el arranque normal, eliminar marcas de inscripción, copiar solo los ficheros SQLite abiertos ni apuntar el modo nuevo al prefijo antiguo.

### Antes de la ventana

1. **Inventariar.** Identificar binario y formato reales, ID de instalación, volumen, repositorios, generaciones, claves necesarias y configuración externa. Usar [inventory.tsv](../../kernel-rs/kernel/src/inventory.tsv) y [el verificador de inventario](../../kernel-rs/kernel/src/installation/inventory.rs). Enumerar desde el catálogo todas las apps, incluso dormidas, borradores sin publicación, eliminaciones y operaciones en curso. Clasificar cada componente como recuperado, reconstruido y verificado, externo o descartable por política. Cualquier elemento sin clasificar bloquea el traslado.
2. **Dimensionar.** Reservar un destino vacío separado del origen. Calcular el espacio de todas las apps materializadas, objetos, WAL, temporales, margen para retrasos y copia de seguridad. Si no cabe, ampliar el volumen o aplazar la operación. Evitar una primera migración que dependa de la expulsión. Comprobar cifrado, sincronización, montaje tras reinicio y exclusión del nodo anterior.
3. **Probar la salida.** Restaurar una copia reciente en un volumen aislado. Ensayar la conversión completa y la inversa con los binarios reales, sin correo, webhooks, cron, FTPS ni acceso de clientes. Medir la ventana. Preservar el binario, la configuración, las claves y los prefijos antiguos. Bloquear cambios de esquema incompatibles durante la ventana de reversión. No habilitar el cambio si el conversor inverso no puede representar el estado.
4. **Precargar.** Descargar en paralelo objetos inmutables verificados por huella y bases reconstruidas desde puntos conocidos. El servicio antiguo sigue siendo el único escritor. Estos datos ahorran tiempo y no autorizan la activación.

### Durante la ventana

| Paso | Operación | Condición para avanzar |
| --- | --- | --- |
| 1. Congelar | Poner el origen en mantenimiento. Parar admisión de HTTP y MCP que muten estado, tareas, colas, importaciones, correo entrante, FTPS y copias. Drenar, resolver publicaciones inciertas y cerrar limpiamente. Deshabilitar reinicios automáticos y retención destructiva. | Ningún escritor ni operación sin resolver. Si S3 falla antes de fijar el origen, esperar o cancelar. |
| 2. Fijar origen | Con bloqueo offline, registrar el estado final de instalación y cada base, sus versiones y ETags, puntos de app, fuentes, objetos, índices, configuración y revocaciones. Guardar este inventario autenticado y una copia de seguridad final fuera del destino. Restringir el prefijo antiguo a lectura para el migrador. | Todos los objetos y claves son legibles. Las referencias permanecen estables. El servidor antiguo no puede volver a escribir. |
| 3. Materializar | Completar el destino desde los snapshots y segmentos confirmados hasta la secuencia exacta de cada base. Reutilizar la precarga solo tras probar su correspondencia. Incluir objetos privados, documentos, borradores, fuentes, reglas y builds. Si faltan artefactos, reconstruirlos y comparar sus huellas. Convertir las referencias de archivos y fuentes al almacén local. | Cada app abre sin S3. Un archivo ausente, una firma inválida, un build distinto o una cadena incompleta impiden el cambio. |
| 4. Comparar | Aplicar el acta de aceptación siguiente. Releer las versiones del origen tras la copia. Probar arranque, acceso y escrituras en un clon desechable del destino con la red de S3 bloqueada. | Cero diferencias inexplicadas. Rehacer el corte si cambió el origen. El destino real aún no admite operaciones. |
| 5. Proteger destino | Crear el primer punto remoto en un repositorio nuevo con identidad y generación nuevas. En la instalación actual usar `all`. Restaurarlo en otro directorio vacío y repetir la comparación. Conservar íntegra la cadena anterior y sus claves. | Hay dos rutas de recuperación verificadas. No se pisan objetos ni cabeceras viejas. |
| 6. Activar | Verificar de nuevo el aislamiento del origen. Sincronizar archivos y directorios. Publicar atómicamente el marcador de autoridad del destino en el mismo volumen. Arrancar en mantenimiento, con el dominio y las rutas de retorno originales. Persistir "puede haber escrituras nuevas" antes de habilitar **cualquier** escritor, incluidos sesiones, tareas de arranque y sincronizaciones internas. | Un solo destino habilitado. Revisar identidad, consulta, escritura y descarga privada con una cuenta de prueba. Habilitar tráfico y luego trabajos sin duplicar turnos. |
| 7. Observar | Forzar otro punto remoto con cambios posteriores al traslado y restaurarlo de forma aislada. Revisar retraso, disco, sesiones, denegaciones y colas. | Mantener el origen congelado durante el plazo acordado. La retirada exige una operación separada y explícita con evidencia de restauración. |

Cada fase escribe un diario durable fuera del árbol que se va a sustituir. Guarda ID de operación, huella del inventario de origen, generaciones, versiones de formato, progreso por objeto, pruebas y decisión de autoridad. No incluye credenciales. Tras una interrupción, `status` identifica el único origen autorizado. Reanudar solo pasos idempotentes tras releer sus resultados. Si el diario y el marcador discrepan, bloquear ambos arranques hasta reconstruir la decisión. No inferirla de la fecha de modificación.

### Acta de aceptación

- Comparar lista de apps, rutas, dominios, permisos, módulos, políticas de alta, versión publicada y borrador por separado. Verificar el vínculo de cada artefacto con su publicación y las URLs de retorno de autenticación.
- Para cada base, registrar su presencia esperada, historial de origen, versión de esquema, integridad de SQLite y claves foráneas. Comparar contenidos mediante huellas de filas con orden y tipos estables, incluidos valores binarios, duplicados y secuencias. Los conteos solos no detectan una sustitución. Declarar por adelantado excepciones para rutas internas, sesiones invalidadas y trabajos retirados. Proteger el acta como datos privados.
- Comparar cada archivo por identificador, propietario, permisos, tamaño y SHA-256. Detectar referencias rotas y objetos omitidos, incluidos adjuntos privados, archivos bajo claves personalizadas y documentos. Probar que una segunda cuenta sin permiso sigue sin poder descargarlos.
- Verificar cuentas del propietario y de cada app, secretos y claves de recuperación, suspensiones, revocaciones, turnos y entregas pendientes. No imprimir secretos ni filas. Distinguir credenciales externas, certificados y variables que debe aportar el operador. Una migración interna preserva la autoridad de la app. Una exportación portátil por sí sola puede omitir credenciales de la instalación.
- Ejecutar en el clon la misma acción permitida y la misma denegada, una subida y una descarga, una exportación e importación y un reinicio sin S3. Comparar resultados. Guardar la evidencia junto al ID de migración.

### Vuelta atrás

| Situación | Única salida segura |
| --- | --- |
| Antes de permitir escrituras en el destino | Detener y aislar el destino. Verificar que la generación antigua y su inventario final siguen intactos. Restituir el acceso al origen y abrirlo en exclusiva. |
| El destino pudo aceptar una escritura, incluso de arranque | El volumen nuevo manda. Preferir corregir o volver a una versión compatible con el mismo formato local. Para volver al protocolo antiguo, drenar, fijar un corte nuevo, convertir **el estado actual** a un repositorio síncrono vacío y comprobar la restauración con el binario anterior. Solo después transferir la autoridad. |
| S3 caído, esquema incompatible o conversión inversa fallida | Mantener el volumen nuevo. Reanudar el servicio compatible si es seguro o dejarlo en mantenimiento. Nunca arrancar la copia congelada como sustituto. |
| Se perdió el volumen tras el cambio | Declarar recuperación ante desastre. Mostrar el último punto remoto completo, su antigüedad y la posible pérdida. Aplicar las restricciones de identidad y revocaciones antes de abrir. |

Para una instalación ya local, conservar el mismo volumen, tomar una copia verificada y crear la primera réplica sin sustituir sus bases. Si usa archivos directos en S3, descargar y validar todos los bytes y cambiar el índice y `files-store.json` mediante el diario antes de declarar los archivos residentes. Los perfiles parciales necesitan una copia completa independiente durante toda la migración.

## Entregas y pruebas que las desbloquean

Esta secuencia permite revisar cada cambio en una PR. Ninguna activa el modo nuevo en instalaciones existentes.

| PR | Cambio y responsable en el código | Prueba de salida |
| --- | --- | --- |
| 1. Contrato | Añadir una política de almacenamiento en [storage.rs](../../kernel-rs/kernel/src/app_recovery/storage.rs) y [startup.rs](../../kernel-rs/kernel/src/server/startup.rs). Separar catálogo, autoridad, residencia y destinos. [app_catalog::enabled](../../kernel-rs/kernel/src/installation/app_catalog.rs) depende hoy de la protección S3 de la instalación. Registrar componentes nuevos en el inventario de ambos binarios. | Matriz de los cuatro perfiles, marcadores contradictorios, configuración incompleta y compatibilidad con los modos existentes. Arranque local sin cliente ni tareas S3 nuevos. |
| 2. Durabilidad local | Consolidar apertura de escritores en [app_data](../../kernel-rs/kernel/src/app_data/database.rs), [app_recovery](../../kernel-rs/kernel/src/app_recovery.rs), [acciones agrupadas](../../kernel-rs/kernel/src/actions/group_commit.rs) e [instalación](../../kernel-rs/kernel/src/installation/database.rs). Cubrir [archivos](../../kernel-rs/kernel/src/file_store.rs), publicaciones, configuración, identidad, secretos, Uso, llamadas y correo. | Cortar el proceso en cada frontera. Verificar todas las respuestas de éxito desde un registro de cliente independiente. Ensayar aparte pérdida de energía, errores de sincronización, montaje erróneo, disco lleno y relevo con el proveedor elegido. |
| 3. Puntos locales | Adaptar [la barrera de copia](../../kernel-rs/kernel/src/copies/cut.rs), el inventario y los bloques v3 a un destino local de pruebas. Implementar marcas, generaciones, reservas y conciliación. Separar el ritmo de réplica de la retención de copias históricas. | Matar tras el commit y antes del aviso, durante un checkpoint, al publicar un adjunto y durante un cambio de esquema. Restaurar puntos capturados bajo carga y demostrar que ningún recibo antiguo oculta cambios. |
| 4. Sincronizador | Añadir en el Kernel un servicio con reintentos espaciados y aleatorios por destino, límites, cancelación, verificación y recogida de huérfanos. Integrar estado con [salud de copias](../../kernel-rs/kernel/src/copies/health.rs). El sondeo de disponibilidad local no debe reiniciar el Kernel por retraso remoto. | Con [MinIO aislado](../../tests/smoke/with-minio.py) y [el proxy de fallos](../../tests/smoke/support/s3.py), inyectar 503, conexión colgada, respuesta perdida tras un PUT aceptado, conflicto de versión, credenciales revocadas, bloque corrupto y reinicio del worker. La cola converge sin repetir efectos. Comprobar el inventario exacto enviado por cada perfil. |
| 5. Restaurar y migrar | Implementar el lector del formato nuevo y los dos sentidos del conversor junto a [operator.rs](../../kernel-rs/kernel/src/server/operator.rs) e [historical_restore.rs](../../kernel-rs/kernel/src/installation/historical_restore.rs). Incluir simulación sin cambios, informe y reanudación. | En CI, migrar a disco, guardar datos nuevos y volver al modo anterior, con un fallo inducido en cada transición. Comparar actas completas y comprobar que el segundo escritor nunca entra. |
| 6. Autoalojamiento | Exponer selección, diagnóstico y alta desde configuración de instalación y CLI. Documentar ejemplos para Docker, permisos del volumen, gestión de claves y restauración en máquina vacía. | Un operador configura un destino sin editar la app. Ve qué se replica, qué falta, cuánto podría perder, cuándo se probó la restauración y qué impide expulsar una app. |
| 7. Residencia | Adaptar [AppLifecycle](../../kernel-rs/kernel/src/app_lifecycle.rs), los vencimientos y el catálogo. Proteger los puntos expulsados frente a retención y borrados. | Reiniciar en cada paso de salida y entrada. Lanzar aperturas simultáneas. Una app expulsada sin S3 falla de forma aislada y una residente sigue operativa. Probar también cron, FTPS y exportación. |

### Criterio para pasar de laboratorio a piloto

- Ejecutar en CI cortes de 5, 30 y 120 segundos, más un ensayo prolongado fuera de CI con cuenta sintética, adjuntos, edición, tareas y proveedor de identidad simulado. Comprobar que ninguna solicitud residente espera por una llamada S3. Matar el Kernel con el bucket aún bloqueado. Reiniciar, volver a entrar y guardar. Al reconectar, restaurar la última versión en otro volumen, verificar los datos y negar los accesos revocados.
- Medir por destino y app el último punto confirmado, antigüedad del cambio más antiguo sin proteger, bytes pendientes o estimación explícita, reintentos, último error, espacio libre y última restauración verificada. Diferenciar una app sin cambios de una réplica atascada. Alertar si se excede el presupuesto acordado de pérdida o de espacio. Comparar latencia p95 y p99 con disco local y con S3 bloqueado.
- Repetir con un volumen real y una réplica sintética del tamaño de la instalación. Simular pérdida de máquina y partición de red. Un 503 del bucket y un proceso terminado a la fuerza no demuestran que un volumen sobreviva a perder el nodo.
- Primer piloto con `all`, apps residentes y un único escritor. Para Kamynando, conservar dominio, autenticación, permisos y adjuntos locales. Validar la publicación real en el ensayo autorizado sin copiar datos de pacientes al laboratorio. Exigir restauración, reversión y presupuesto de pérdida aceptado antes de planificar el corte. La [prueba de interfaz](../../tests/smoke/disk-clinic.py) usa una cuenta sintética y la compilación local.
