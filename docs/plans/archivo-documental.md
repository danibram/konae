# Archivo documental privado en Konae

Este plan propone llevar el archivo de Org Mode Web a una app privada de Konae. El primer hito permite subir un PDF, encontrarlo por una palabra del escaneo, anotar una corrección y recuperar el original y la ficha en otra máquina. La migración del archivo familiar espera a que pase esa prueba.

El plan cubre la parte documental. El diario, las listas de compra y el resto de vistas de notas quedan fuera. Los nombres de operaciones nuevas son propuestas.

## Estado del prototipo en scarif

La app protege originales y revisiones. El propietario puede recuperar una ficha sin volver a subir el original. Al entrar, la app reanuda los intentos con bytes disponibles y una base vigente. Un conflicto espera confirmación. La purga prepara una copia nueva tras validar el inventario, las referencias y 30 días de papelera. Conserva la exportación original y rechaza los documentos referenciados por Intake.

La entrada del NAS cubre la primera publicación de 4a. Tras guardar el original, el importador cierra la sesión. El [procesador de Markdown](../file-intake.md#publish-markdown-without-a-session) extrae el texto con OCR. El Kernel comprueba la cuenta y el destino, guarda la ficha y confirma el documento, la revisión y el trabajo en una transacción. En scarif se probó con Wasm estricto, una compilación aislada sobre 0.35.1 y documentos sintéticos. La instalación familiar sigue en su versión anterior.

En 4b los cálculos de esta entrada admiten tres intentos. Un fallo de la segunda mutación permitió reutilizar la ficha en el tercer intento. Revocar el destino impidió confirmar otro trabajo. Se comprobó también que una exportación restaurada conserva las revisiones y los resultados terminados.

La cola de reproceso de Archivo guarda generaciones, intentos, revisión base, procesador, idioma y páginas en las tablas de la app. El operador puede [autorizar una cuenta](../operate.md#let-a-trusted-app-process-work-after-sign-out) para que el Kernel procese la cola después de cerrar sesión. Sin esa autorización, el navegador o el proceso del NAS siguen atendiendo la cola. Las entregas iniciales de Files usan Intake. El Kernel exige que terminen antes de publicar y comprueba la cola de cada cuenta autorizada. El operador puede pausar entre páginas y reanudar con el mismo procesador y revisión.

El [contrato por páginas](../guides/extract-text-from-files.md#read-a-page-range) conserva la llamada anterior. En scarif se interrumpió la página 70 de un PDF mixto de 100 páginas y se reinició el contenedor. Tras volver a entrar, las primeras 69 seguían guardadas. Se verificaron la extracción de la imagen, la nota concurrente, la búsqueda y el rechazo de un resultado cancelado. El adaptador Unix admitió rangos de 32 páginas en PDF de 32, 33 y 100. El conversor independiente usa AnyDoc 0.1.7 con licencia MIT. Se comprobaron RTF, CSV y DOCX con una imagen. Poppler sigue a cargo del PDF. En la factura sintética, Poppler y pdf-inspector conservaron las tres parejas de concepto e importe y las cuatro etiquetas de dos columnas. Ambos mezclaron el orden de lectura de las columnas. La prueba no justifica cambiar de motor.

La carpeta vigilada separa originales aceptados y fallidos. Los conectores de instalación pueden recoger mensajes IMAP y ficheros de un servidor FTPS explícito. Se probaron con correo MIME sintético, dobles de los clientes y servidores locales con TLS. El escáner y el buzón reales quedan por validar. El migrador admite fichas de esquema 3 y hace dos pasadas. Se importaron dos veces tres documentos con historial, enlaces, duplicados, correcciones y papelera.

### Ensayo aislado del 1 de enero de 2027

Se usó la imagen de 0.35.1 con un binario de prueba y Wasm estricto. Durante 100 altas con encolado se midieron 266 ms de mediana y 360 ms de p95 por alta. Las 100 generaciones conservaron revisión, estado e intentos en la publicación compatible. En otra prueba se hicieron 100 consultas a una segunda app mientras se procesaba el PDF de 100 páginas. Respondieron las 100 con un p95 de 14 ms.

Se exportaron 128 documentos, 163 revisiones y 291 archivos en 3,37 s. La importación en otra instancia tardó 10,18 s. La primera verificación recibió un 503. Una lectura independiente y una repetición completa con las tres cuentas pasaron. Coincidieron los 292 hashes de la biblioteca, incluido el manifiesto. El resumen de la CLI omitía las tablas internas. Se comprobó su recuento en una segunda exportación, incluidos 489 recibos y 18 trabajos de Intake. La copia conservaba dos OCR fallidos de PDF dañados y un trabajo bloqueado por una revisión posterior.

La prueba de SQLite con 5.000 documentos sintéticos ocupó 24.506.368 bytes y dio un p95 de búsqueda de 48,67 ms. Esa cifra excluye Files, las conexiones y la ejecución de Functions. La prueba inicial limitaba las transcripciones a 100.000 bytes.

### Ensayo aislado del 2 de enero de 2027

Archivo guarda 1 MiB de transcripción UTF-8 por documento si su representación como cadena JSON cabe en 1,5 MiB. La Function cuenta los bytes sin copiar el texto completo. Envía fragmentos de hasta 90.000 unidades UTF-16 y SQLite los reúne en orden dentro de la transacción. Se probaron un texto de 204.069 bytes en una página, una nota concurrente, la búsqueda al final de 1 MiB, el rechazo de un byte de más, la edición y la restauración. Se mantuvo la memoria predeterminada de Wasm.

La exportación de prueba contenía 17 documentos y 65 archivos. La comprobación de SQLite terminó sin errores. Los 12 trabajos estaban terminados y no quedaban fragmentos ni entregas pendientes. Coincidieron las 66 sumas de la biblioteca, incluido el manifiesto. Se repitió la migración con una transcripción de más de 100.000 bytes.

El ensayo `bench_retained_catalog_at_capacity` ejecutó 30 ciclos por tamaño con el binario de pruebas en modo release. Cada ciclo abrió el catálogo, cambió una entrada, publicó el índice y buscó dos veces otro identificador. No incluyó originales ni tráfico HTTP. Con 20.000 entradas el índice ocupó 15.800.001 bytes. Superaba la caché de 8 MiB y cada consulta repetía la lectura completa. Ahora el Kernel guarda la posición de cada entrada de los índices grandes y lee la fila en el mismo descriptor cuya versión comprobó. Al sustituir el índice se descartan las posiciones antiguas. La mediana de la segunda búsqueda con 20.000 entradas bajó de 222,71 a 0,21 ms.

| Entradas | Abrir, p50 en ms | Publicar, p50 en ms | Primera consulta, p50 en ms | Segunda consulta, p50 en ms | Segunda consulta, p95 en ms |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1.000 | 8,16 | 18,19 | 9,76 | 0,11 | 0,17 |
| 10.000 | 79,29 | 145,96 | 90,11 | 0,13 | 0,18 |
| 20.000 | 158,88 | 194,96 | 140,07 | 0,21 | 0,28 |

El trabajador procesó una entrega sin navegador y arrancó por segunda vez con la cola vacía. Se evaluó el módulo NixOS en scarif sin activar el servicio. Los servidores de prueba aceptaron IMAP de solo lectura y FTPS explícito con el canal de datos cifrado. Al repetir la recogida con otro proceso no volvieron a descargar los archivos. Antes de usar la instalación familiar quedan la validación del equipo y el buzón reales, la configuración del servicio con la cuenta elegida y la verificación de una copia del inventario real.

### Candidato sobre 0.36.0 en scarif

El contenedor aislado usó Wasm, cinco segundos por petición HTTP, un máximo de treinta segundos para procesamiento y veinte segundos por fase para Archivo. Una cuenta terminó un PDF de cien páginas y un CSV del NAS con la sesión cerrada, incluso tras reiniciar el contenedor. El Kernel rechazó publicar con la cola activa. Tras pausar al terminar la página 67, permitió publicar y reanudar en la 68. La búsqueda encontró la última marca en los dos documentos. El reproceso de la página 50 conservó la nota y las cien páginas. Otra cuenta sin autorización mantuvo cero intentos y no pudo leer el PDF.

En dos series de treinta ciclos por tamaño, insertar una entrada reutilizando el JSON validado tardó 87 y 81 ms de mediana con 10.000 filas. Serializar el catálogo completo al editar una fila tardó 131 y 145 ms. Con 20.000 filas, las inserciones tardaron 261 y 246 ms frente a 193 y 196 ms al editar. Son mediciones de publicación del índice, sin apertura, transferencia ni escritura del original. Se limita la reutilización a índices de hasta 8 MiB. Los índices mayores conservan las consultas por posición y la escritura completa. Antes de aumentar el límite de 20.000 archivos habrá que medir el lote real, incluidas las revisiones, y estudiar el coste de migrar el formato de copia.

## Decisiones que condicionan el trabajo

1. **Conservar los originales y el Markdown.** Propongo mantener el contrato de Org Mode Web. Cada documento tiene un ID estable, un original inmutable y una revisión vigente de `document.md`. El Markdown conserva título, fecha, remitente, categoría, etiquetas, enlaces, notas, correcciones y una sección generada. SQLite guarda las referencias a revisiones, los permisos, los trabajos y las proyecciones de búsqueda. Solo las proyecciones se pueden descartar. La app actualiza los metadatos editando la ficha y deriva las filas de esa misma revisión.
2. **Hacer explícita la alternativa antes de migrar.** Guardar notas y metadatos únicamente en SQLite y producir Markdown al exportar simplificaría las escrituras y reduciría el número de ficheros. También cambiaría la recuperación y el flujo de edición de la biblioteca original. El primer ADR debe decidir entre ambos modelos. Las fases restantes presuponen que se conserva Markdown. No habrá dos copias editables de la misma ficha.
3. **Ampliar los módulos que ya tienen los datos.** Files controla el acceso y la conservación. Intake acepta las entregas y registra el trabajo. Processing calcula resultados y el Kernel decide cuándo publicarlos. La app organiza las carpetas, etiquetas, notas, revisiones y reglas familiares. Documents mantiene la emisión de PDF con Typst. Una API general de trabajos esperará a que otra aplicación necesite garantías que este recorrido no cubra.
4. **Mantener el procesamiento local.** El operador configura motores, idiomas, cuotas y entradas. La app declara operaciones y reglas portátiles. La ruta de una carpeta del NAS, una credencial de correo o una sesión del navegador no viajan con la app.

Ver [dirección de producto](../architecture/product-direction.md), [acceso y almacenamiento de Files](../adr/0009-file-bytes-go-through-one-store-and-the-index-stays-with-the-app.md) y [reparto de trabajo](../architecture.md#local-workers-and-scaling).

## Orden de entrega

| Entrega | Requiere | Prueba decisiva |
| --- | --- | --- |
| 0. Contrato y capacidad | Ninguna | Un conjunto sintético reproduce los límites y calcula el coste de cinco años |
| 1. Archivo web | 0 | Editar y repetir OCR conserva original, notas y enlaces |
| 2. Exportar y restaurar | 1 | Otra instalación funciona sin la primera y un editor abre la biblioteca |
| 3. Custodia del original | 1 | El usuario que subió el archivo tampoco puede borrar un original retenido |
| 4. Entrada y reproceso | 2 y 3 | Una interrupción o una publicación con trabajo pendiente no pierde documentos |
| 5. Procesamiento por páginas | 4 | Un PDF mixto de 100 páginas se reanuda en la página fallida |
| 6. Fuentes y formatos | 4, más 5 para extracciones largas | El escáner, el correo y la carpeta dejan la misma ficha que la web |
| 7. Escala y migración | 2 a 6 y pruebas de capacidad | Dos importaciones de la misma biblioteca producen el mismo inventario |

Las entregas 2 y 3 pueden avanzar en paralelo. Iniciar las mediciones de 7 en la entrega 0. Si la proyección supera los límites, resolver la capacidad antes del primer lote real. La interfaz se puede probar con datos sintéticos desde la entrega 1.

## 0. Fijar el contrato y reproducir los límites

Partir de la versión publicada `v0.36.0` para el desarrollo y ejecutar la comparación contra `v0.35.1`. Mantener el despliegue actual hasta tener una versión candidata y una copia verificada. La 0.36.0 distingue los intentos de Intake que no empezaron de las ejecuciones con resultado incierto. Conservar esa distinción.

Preparar PDF digital, escaneado, mixto, vacío, dañado y de 33 y 100 páginas, imágenes, DOCX con imagen, una ficha con enlaces y dos originales idénticos con nombres distintos. Incluir dos miembros y una tercera cuenta sin acceso a la colección. Medir carga, memoria, espacio y tiempo de restauración en una instalación aislada.

| Restricción actual | Decisión |
| --- | --- |
| Files admite por defecto 2 MiB por archivo y 20 MiB por despliegue | Verificar valores efectivos. Probar los 50 MiB que aceptaba la app original. Dimensionar la cuota total con el inventario, las revisiones y el crecimiento |
| [10.000 entradas de Files](../../kernel-rs/kernel/src/files/index.rs) y [256 MiB de datos SQLite](../../kernel-rs/kernel/src/app_data/database.rs) | Dos archivos por documento dan un techo teórico de 5.000 documentos antes de revisiones, notas sueltas y otros archivos. Medir el tamaño real de texto e índices |
| [Functions](../functions.md#compose-files-ocr-and-documents) parte de 1 s para toda la petición | Medir el OCR con un plazo mayor en laboratorio. Aplicar un presupuesto por operación bajo un máximo del operador. Mantener el plazo de las demás apps |
| [OCR](../../kernel-rs/processing/src/ocr.rs) admite 64 MiB, 32 páginas y 512 KiB de texto por operación | Conservar el límite por operación y añadir rangos en la entrega 5 |
| [Actions](../limits.md) admite 100.000 caracteres por entrada de texto. El ejemplo corta a 100.000 bytes | Fragmentar por página y por tamaño UTF-8. Probar texto acentuado, páginas largas y resultados vacíos |

Contabilizar originales, revisiones, índice FTS5, temporales de extracción, exportación y restauración simultáneas. Medir cuánto añade un lote a las copias de la instalación y a ocho archivos semanales completos. Un GiB ya comprimido puede añadir cerca de ocho GiB a esa última retención. Si el espacio o la ventana de copia quedan cortos, revisar la estrategia de copia antes de ampliar cuotas.

## 1. Completar el recorrido web

Tomar [knowledge-base](../../examples/knowledge-base/README.md) como referencia. Corregir sus regresiones con pruebas pequeñas y desarrollar la app familiar en una carpeta independiente.

- Registrar el original antes de lanzar OCR. Incluso sin texto o con un fallo, la bandeja muestra el archivo y permite descargarlo o reintentarlo. Dar a cada alta un ID estable que sobreviva a un cambio de nombre o carpeta.
- Separar la edición humana de la transcripción. [Guardar la nota](../../examples/knowledge-base/app/functions/save-note.ts) envía hoy una referencia nula y la [mutación](../../examples/knowledge-base/app/actions.json) sustituye la anterior. Conservar la relación con el original. Cambiar solo el bloque generado al reprocesar. Si hay una edición concurrente, aplicar el resultado a la última revisión o mostrar el conflicto.
- [Escanear](../../examples/knowledge-base/app/functions/scan-document.ts) usa la misma clave para todo OCR de un original. Reutilizar la clave ante una retransmisión del mismo resultado. Crear otra generación cuando se solicita un reproceso o cambian los parámetros.
- Guardar primero los archivos y después actualizar el puntero de revisión y sus proyecciones en una transacción de Actions con revisión esperada. [Files confirma por separado](../functions.md#what-each-await-guarantees). Registrar la intención antes de la operación en una petición corta. Si se corta el proceso, reconciliar por intención y comprobar referencias antes de limpiar. Respetar el cierre de operaciones de archivos tras la primera Action de un POST.
- Sustituir la búsqueda del ejemplo por [Search con FTS5](../guides/search-app-data.md). Indexar fragmentos con ID del documento, página y revisión. Filtrar por colección antes de devolver resultados, recuentos y extractos. Paginar la biblioteca, incluir etiquetas, remitente, fecha, enlaces bidireccionales, historial, papelera y recuperación sin sobrescribir otra ficha.
- Usar las mismas reglas de pertenencia para filas, originales y derivados. Probar un visor local con PDF.js empaquetado y miniaturas temporales en el navegador bajo la política de contenido publicada. Añadir clasificación por reglas y avisos de vencimiento con los mecanismos de programación existentes.

**Cierre.** Una cuenta sube un PDF y otra lo encuentra por una palabra con tilde. Una tercera no obtiene filas, extractos ni bytes. Tras revocar al segundo miembro, la URL anterior deja de funcionar. Dos ediciones simultáneas y un OCR repetido conservan las notas y el original. Probar con `konae dev` y una publicación aislada.

## 2. Recuperar antes de importar

Mantener dos salidas con finalidades distintas.

- **Paquete de Konae.** Usar App Folders para trasladar datos, cuentas, declaraciones, permisos, referencias y trabajos. Importar en otra instalación con el origen desconectado. Comprobar qué trabajos requieren reanudación explícita. Repetir con una copia completa de la instalación y comprobar las revocaciones.
- **Biblioteca legible.** Una herramienta de la app convierte una exportación autorizada en `documents/<id>/original.<ext>`, `document.md`, notas y un manifiesto de rutas, revisiones y sumas de comprobación. Validar rutas y colisiones. Mantener las fichas legibles sin Konae. Esta salida contiene documentos privados y no reproduce el control de acceso de la app.

**Cierre.** Comparar cada original byte a byte o por SHA-256, comprobar notas, etiquetas y enlaces, reconstruir las proyecciones de búsqueda y ejecutar las consultas del lote de prueba. Un archivo ausente o corrupto impide declarar la restauración completa. Registrar duración y espacio temporal máximo.

## 3. Proteger originales y controlar revisiones

Ampliar los [destinos de Files](../guides/upload-files.md#use-an-authorized-destination) con una política opcional de retención. Mantener el comportamiento de las apps existentes.

1. Asociar el original a un destino y a su colección. Para un dispositivo sin cuenta, la instalación vincula la fuente al destino declarado. La política del destino decide quién puede leer. Nadie adquiere una cuenta ficticia ni permisos sobre otras carpetas.
2. Exigir la política en el [cambio de visibilidad y borrado](../../kernel-rs/kernel/src/files/change.rs), las lecturas, los listados y las herramientas del propietario. La papelera oculta la ficha. Una purga requiere permiso explícito, fin de retención y comprobación de referencias vivas. Una revisión nueva obtiene un ID nuevo.
3. Distinguir un envío repetido de dos expedientes con el mismo contenido. El Kernel ya verifica SHA-256 y [lo oculta en la vista](../../kernel-rs/kernel/src/files/policy.rs). Comparar dentro de una colección autorizada y sugerir duplicados para revisión. No revelar coincidencias entre colecciones.
4. Vincular cada revisión al documento, su predecesora y la operación que la creó. Recuperar una antigua como revisión nueva. Antes de retirar versiones, comprobar originales, ficha vigente, historial retenido, trabajos, copias y referencias de otros módulos.

**Cierre.** Probar borrado directo por quien subió el archivo, revocación durante una lectura, papelera, recuperación y purga. Un fallo al leer el inventario detiene la limpieza. Verificarlo en disco y en almacenamiento de objetos.

## 4. Unificar entradas y recuperar el procesamiento

### 4a. Conectar Intake y Files

Una declaración optativa enlaza una fuente con un destino. La subida web dispara el mismo procesamiento que una versión de dispositivo o un adjunto. [Intake](../../kernel-rs/kernel/src/file_intake/accept.rs) conserva la identidad de entrega. Files publica una referencia autorizada al contenido aceptado. El invitado solo puede operar sobre la entrada que recibió.

Antes de compartir los bytes, hacer que el inventario cuente cada objeto una vez y que el borrado respete todas las referencias. Guardar la intención y el ID estable en la base de la app. Publicar la entrada de Files de forma repetible y marcarla como lista tras comprobarla. Recuperar intenciones interrumpidas al reiniciar. No suponer que el índice JSON y SQLite confirman juntos. Hasta completar el enlace, mostrar el estado pendiente sin conceder lectura por ID de Intake.

Para crear la ficha sin sesión, añadir a Files una operación restringida de publicación de derivados. El Kernel entrega al consumidor una autorización para un original, una revisión base y una generación concretos. Permite leer la ficha vinculada y proponer una revisión nueva en el mismo destino. El Kernel fija el vínculo y hereda la política de lectura. El consumidor carece de acceso a otras fichas y no elige una ruta del servidor. Mantener el requisito de sesión para `files.save`.

Separar la preparación, el cálculo y la confirmación. Preparar la revisión antes de invocar la Function. Terminar toda lectura y escritura de archivos antes de la primera Action. Una mutación condicional confirma la revisión solo si siguen vigentes la base, los permisos y el intento. Si alguien editó la ficha, conservar su cambio y recomponer el bloque generado sobre la nueva base. Una ficha propuesta sin confirmar queda fuera de búsquedas y descargas hasta que se reconcilie o se retire.

### 4b. Reintentar el cálculo sin duplicar efectos

Reutilizar el [distribuidor de trabajo](../../kernel-rs/kernel/src/execution.rs) y el [registro de Intake](../../kernel-rs/kernel/src/file_intake/worker.rs). Conservar la unicidad actual por versión y consumidor. Asociar generaciones de reproceso e intentos a ese registro. Cada generación fija la entrada, etapa, versión de código, opciones, idioma y versión del procesador.

- Distinguir pendiente, en curso, completado, fallido, bloqueado, incierto y cancelado. Mostrar etapa, progreso, último error y opciones de recuperación en la app. Registrar intentos y duración sin guardar texto extraído en los logs.
- Reintentar con espera creciente y límite los fallos previos al inicio y los cálculos repetibles. Si una Function pudo confirmar efectos, consultar primero su recibo. Un resultado incierto sin prueba de confirmación exige revisión. No repetir automáticamente una Function arbitraria.
- Reservar capacidad por instalación y app. El Kernel acepta solo el resultado del intento vigente. Cancelar o revocar acceso invalida el intento. Separar el presupuesto del procesamiento del plazo HTTP. Una configuración nueva nunca podrá superar el máximo del operador.
- Antes de publicar, detectar trabajo pendiente de la versión anterior. Ofrecer vaciar la cola o pausar y reasignar explícitamente tras validar compatibilidad. Un traslado conserva intentos y resultados, sin ejecutar trabajo antiguo bajo código nuevo por accidente.

**Cierre.** Interrumpir antes y después de registrar, enlazar, calcular y confirmar. Reenviar la misma entrega, agotar la cuota y repetir una cancelación. Comprobar que un evento no puede leer ni publicar derivados de otro y que revocar el destino impide confirmar un resultado pendiente. Debe quedar un original por entrega y un resultado vigente por generación, o un estado recuperable visible. Publicar con 100 pendientes y justificar el estado de los 100. Otra app debe seguir respondiendo mientras se agotan las plazas de procesamiento.

## 5. OCR por páginas y extracción estructurada

Extender [Processing](../architecture/processing-adapters.md) con operaciones versionadas. Mantener la llamada actual de texto para apps existentes.

- Obtener formato, número de páginas y metadatos básicos. Aceptar un rango explícito de hasta 32 páginas aunque el PDF completo sea mayor. Limitar también bytes, tiempo, memoria y trabajo total por documento. Probar 32, 33 y 100 páginas.
- Devolver texto por página, método de extracción y estado. Aprovechar el texto nativo y usar OCR para páginas que lo necesiten. Evaluar `pdf-inspector` con tablas, columnas y facturas frente al recorrido actual de Poppler. Conservar números de página y separar texto vacío de error.
- Guardar avances por página y fragmentos acotados. La vista conserva la última transcripción completa mientras se genera otra. Publicar el nuevo bloque de Markdown y su índice al completar la generación. Permitir repetir una página, una etapa o todo el documento.
- Mantener la misma salida en el adaptador local y el contenedor auxiliar. Añadir render de página, vista previa, cambio de tamaño y metadatos de imagen si el visor local no cubre los dispositivos objetivo. Las miniaturas se regeneran y heredan los permisos del original.

**Cierre.** Un PDF mixto de 100 páginas falla en la 70. Tras reiniciar, las primeras 69 siguen disponibles y se termina sin repetir su OCR. Un resultado antiguo que llega tarde no sustituye al nuevo. Buscar un término de la última página abre esa página.

## 6. Ampliar entradas y formatos

1. **Escáner y correo.** Probar primero un destino [FTPS de dispositivo](../ftps.md) si el equipo lo admite y un buzón [IMAP](../file-intake.md#receive-email-attachments). Admitir también SMTP o webhook con los receptores existentes. Probar varios adjuntos, entregas repetidas y reinicio durante la recepción. No dar por configurado el equipo.
2. **Carpeta vigilada.** Si el flujo usa Finder o Samba, añadir un adaptador de instalación para un directorio dedicado. La app solo conoce la fuente. Exigir entrega por renombrado final o una señal de fin acordada. Ignorar temporales y enlaces, limitar el lote, reconciliar tras reinicios y apartar fallos sin borrar originales. Mantener el directorio fuera del almacenamiento frío.
3. **Office y otros formatos.** Evaluar `anydoc` para DOCX, XLSX, PPTX, OpenDocument, RTF, EPUB y CSV. Revisar licencia, fidelidad y consumo antes de incorporarlo. Procesar imágenes incrustadas por separado. Limitar expansión, páginas, imágenes y tiempo. Desactivar red y macros. Si el formato falla, conservar el original y explicar qué falta para indexarlo.

**Cierre.** La misma factura llega por web, dispositivo, correo y carpeta. La aplicación distingue entregas y propone coincidencias sin fusionarlas automáticamente. El usuario puede repetir solo el OCR de una imagen incrustada sin cambiar el texto nativo ni sus notas.

## 7. Escalar y migrar en lotes

- Medir altas, apertura, consultas, cuota, memoria, exportación y restauración en el límite actual y con la proyección a cinco años. Registrar percentiles de latencia con una segunda app activa. Dimensionar los objetivos con esas medidas.
- Si hace falta ampliar el catálogo, medir primero el coste de reescribir `index.json`. Si domina el tiempo de alta, migrar a un catálogo transaccional con lectura de paquetes antiguos, recuento y verificación antes del cambio. Aplicar los límites del destino también a publicación, importación y restauración. Rechazar antes de sustituir datos si el lote no cabe.
- Construir un importador con simulación, manifiesto, puntos de reanudación e informe de rutas desconocidas, duplicados y conflictos. Identificar cada ficha por su origen estable. Importar originales, Markdown, correcciones, enlaces, historial disponible y papelera con permisos privados. Resolver enlaces en una segunda pasada. Evitar el OCR de transcripciones válidas.
- Ensayar en una instalación aislada y repetir la misma importación. Tras validar el lote piloto, congelar las escrituras del origen, importar el último cambio, comparar inventarios y abrir el destino. Conservar el origen en solo lectura durante el periodo acordado. Ante diferencias, detener las escrituras nuevas, conservar el delta del destino y reconciliarlo antes de volver al origen.

**Cierre.** Cero originales perdidos, cero altas nuevas al repetir el mismo lote y cero diferencias sin explicar en hashes, permisos, fichas y enlaces. Restaurar el lote final desde una copia independiente y verificar búsquedas y revocaciones antes de retirar el sistema anterior.

## Pruebas que acompañan cada cambio de plataforma

| Contrato | Dónde empezar | Qué exigir |
| --- | --- | --- |
| Declaraciones | [Gate y Kernel](../gate-and-kernel.md), [casos de Intake](../../kernel-rs/kernel/src/file-intake-cases.json) | Mismos casos, códigos y mensajes de rechazo en editor, CLI y Kernel para reglas compartidas |
| Functions | [Operaciones](../../kernel-rs/kernel/src/function-operations.json), [pruebas de ejecución](../../scripts/test-exported-functions-compose.sh) | Contrato versionado, tipos y pruebas comunes a todos los motores compatibles. Comprobar capacidades al publicar e importar |
| Entregas y acceso | [Pruebas de Intake](../../kernel-rs/kernel/src/file_intake/tests.rs), [pruebas de Files](../../kernel-rs/kernel/src/files/tests.rs) | Compatibilidad con apps antiguas, acceso revocado, entregas repetidas, caídas, cuotas y carreras de borrado |
| Portabilidad | [Paquetes](../../tests/package.integration.test.ts), [exportación](../../tests/kernel-export.integration.test.ts), [recuperación](../../tests/copy-restore.integration.test.ts) | Probar traslado y recuperación por separado, con el origen desconectado y adaptadores locales o remotos |
| Operación | [Guía de operación](../operate.md), [mapa de arquitectura](../architecture.md) | Documentar parámetros, migración, observabilidad, recuperación y reversión. Actualizar los ejemplos y la guía de plataforma junto con la capacidad |

La primera petición de cambios puede limitarse a reproducir la pérdida del enlace al editar, separar edición y transcripción, y demostrar que una ficha sin texto conserva su original. Esa prueba seguirá siendo válida con ambos modelos de almacenamiento.
