# Adaptadores de procesamiento para OCR y Documents

OCR y Documents usan la misma interfaz. OCR ofrece un adaptador local y un sidecar. Documents usa el adaptador local de Typst. El Kernel conserva la identidad, los permisos, las colas y la publicación. Cada módulo declara una operación tipada para calcular un resultado. La instalación elige cómo ejecutarla.

## Dónde conecta el adaptador

OCR ya reúne dos entradas en `scan_input`. La Function HTTP abre Files con el actor real. Intake abre únicamente la versión que originó el evento. Documents pasa las dos entradas a `Adapter<Render>`. Una Function entrega sus datos en memoria. Una emisión pendiente recupera de SQLite la plantilla, el snapshot, los recursos y la versión de Typst. Ambas convergencias quedan después de la autorización y antes de guardar resultados. [OCR](../../kernel-rs/kernel/src/ocr.rs#L36) · [Intake y Functions](../../kernel-rs/kernel/src/functions/file_resources.rs#L133) · [Render de Functions](../../kernel-rs/kernel/src/documents.rs#L291) · [Render de emisiones](../../kernel-rs/kernel/src/documents.rs#L607)

La app sigue usando `await ctx.ocr.scan(id, { language: "spa+eng" })` y `await ctx.documents.render(template, snapshot, options)`. Mantiene las concesiones de `functions.json`, los interruptores de módulos y las reglas de acceso. El adaptador de procesamiento vive detrás de estos clientes y es independiente del runner JavaScript. [ADR-0017](../adr/0017-typescript-functions-and-wasm-runner.md#kernel-services-transactions-and-idempotency)

## Una interfaz de ejecución y un contrato por operación

El Kernel compone los adaptadores al arrancar. Cada operación declara su identificador versionado y los tipos de entrada, salida y error. `Adapter::execute` ejecuta la operación con un plazo absoluto y `Adapter::check` comprueba la implementación disponible. OCR usa errores que pueden viajar por el socket. Typst conserva los diagnósticos del compilador para el operador. [Interfaz de procesamiento](../../kernel-rs/processing/src/lib.rs) · [FileStore](../../kernel-rs/kernel/src/file_store.rs#L43)

| Operación privada | Entrada que prepara el módulo | Salida del adaptador |
| --- | --- | --- |
| `ocr.pages/1` | Misma versión autorizada, tipo, idioma y rango inclusivo de hasta 32 páginas | Informe JSON con total, número, método, estado y texto por página |
| `ocr.scan/1` | Bytes de una versión autorizada, longitud, tipo y modelos de idioma | Texto UTF-8 acotado |
| `documents.render/1` | Plantilla, snapshot, recursos y versión de Typst | PDF validado y acotado, legible por bloques |

El adaptador local llama al procesador con esos tipos. El adaptador de sidecar codifica la misma operación para el transporte. OCR comparte la implementación de Poppler y Tesseract entre los dos. Documents reutiliza el compilador Typst en los dos caminos de render. Un proveedor con un protocolo propio se conecta con un adaptador específico que traduzca a estos tipos y respete su semántica. El Kernel registra operaciones conocidas y el operador selecciona sus implementaciones. Un mismo sidecar puede anunciar varias operaciones con presupuestos independientes.

Compartir la interfaz de ejecución evita repetir transporte, admisión y plazos. Los tipos por módulo permiten conservar sus garantías. Un protocolo universal que recibiera un nombre de tarea y JSON arbitrario obligaría a reconstruir resolución, validación y errores en ambos extremos. Un contenedor con su propia cola obligaría a reconciliar el estado de dos instalaciones cada vez que se publica, se reintenta o se traslada una app. Los dos cálculos admiten petición y respuesta acotadas. Las colas existentes resuelven la duración.

## OCR

El módulo comprueba permiso, formato, longitud e idiomas. Después abre la versión concreta y entrega al adaptador un lector cancelable. Para PDF, el procesador conserva la extracción de texto por página y rasteriza solo las páginas que necesitan OCR. Para imágenes usa Tesseract. La primera entrega conserva los formatos actuales y los límites de 64 MiB de entrada, 32 páginas y 512 KiB de texto. El límite de Files o de la invocación puede reducir el efectivo. [Implementación actual](../../kernel-rs/processing/src/ocr.rs#L15)

La llamada por rango usa `/v1/ocr/pages` en el socket Unix. El Kernel exige que el adaptador anuncie tanto `ocr.scan/1` como `ocr.pages/1` al publicar o importar una Function con permiso de OCR. El conversor `konae-extract` se compila aparte para aislar las dependencias de AnyDoc del analizador JavaScript del Kernel. El procesador limita el archivo comprimido a 2.048 entradas y 128 MiB expandidos, con 32 MiB por entrada. Rechaza paquetes cifrados, enlaces y proyectos VBA. Solo guarda las imágenes en el directorio temporal del trabajo. El perfil OCR de Compose ejecuta el adaptador sin red.

Ambos adaptadores distinguen un resultado vacío de un error. En TypeScript, `null` conserva su significado de archivo ausente o inaccesible. Un documento autorizado sin texto devuelve una cadena vacía. El módulo traduce entrada inválida, límite, indisponibilidad y plazo a los códigos vigentes. Las salidas de herramientas y las rutas temporales quedan en el diagnóstico del operador. El valor de `KONAE_OCR_LANGUAGES` sigue resolviéndose en el Kernel. La app puede fijar el idioma en su llamada para conservar esa elección al trasladarse.

La Function decide si guarda texto en SQLite o crea un Markdown en Files. `await ocr.scan` resuelve al recibir el texto completo. La confirmación del archivo o de la mutación sigue bajo el contrato de Files y Actions, incluido el orden anterior a la primera Action del POST. [Contrato de Functions](../functions.md#what-each-await-guarantees)

## Documents

El adaptador recibe el `RenderInput` de Documents. La versión de Typst es un requisito de ejecución además de la versión del protocolo. El render usa los recursos del snapshot y aplica los límites actuales de 2 MiB de entrada y 10 MiB de PDF. El adaptador devuelve un PDF temporal con su tamaño. El lector conserva el archivo abierto durante la descarga y libera el directorio al cerrarse. La emisión conserva el temporal hasta que termina de guardar el PDF en el almacén de blobs de la app.

En `ctx.documents.render` la Function recibe el stream y decide qué hacer con él. En una emisión, el worker de Documents confirma el PDF solo si el intento sigue vigente. La descarga conserva la regla de acceso de la emisión. Ambos caminos invocan el mismo adaptador. Para un futuro adaptador remoto, Documents puede recibir la longitud y un lector del PDF, y el Kernel guardar ese stream en el almacén. La compatibilidad del adaptador también debe cubrir la versión de Typst y las fuentes de la plantilla. [Confirmación de un intento](../../kernel-rs/kernel/src/documents.rs#L607)

## Transporte y despliegue

Para un sidecar en el mismo host usaría HTTP sobre un socket Unix que solo montan el Kernel y ese contenedor. `GET /v1/capabilities` anuncia operaciones, versiones e idiomas instalados. El Kernel comprueba que estén disponibles todos los modelos de su idioma por defecto. El Kernel comprueba compatibilidad al preparar una publicación o importación. Las peticiones de ejecución usan una ruta versionada y vuelven a conectar tras un reinicio. Una petición de ejecución lleva el presupuesto de tiempo restante. El Kernel conserva el identificador de intento de Intake. El cuerpo de OCR es binario, con longitud, tipo e idiomas en sus metadatos. La respuesta exitosa de OCR devuelve texto UTF-8 acotado. Los errores usan JSON. Un futuro sidecar de Typst puede recibir el snapshot y la plantilla como JSON y devolver el PDF por stream.

El Kernel limita bytes, tiempo y plazas antes de transferir. El sidecar vuelve a imponer los límites mientras lee y durante el cálculo. Cada procesador admite como máximo su capacidad y mantiene almacenamiento temporal acotado. El transporte aplica backpressure y evita acumular el documento completo en memoria para serializarlo. Si el Kernel cancela, cierra la petición. El sidecar cancela al detectar la desconexión y tiene un temporizador propio para detener y recoger los subprocesos aunque la desconexión tarde en detectarse. El sidecar corre con su propio usuario, CPU, memoria y directorio temporal. Su única entrada es la petición por socket. Opera sin acceso a SQLite, S3, credenciales de apps ni sus montajes.

La configuración pertenece a la instalación. Una entrada por operación selecciona `local`, `sidecar` con su socket, o `disabled`. Publicaría una imagen de OCR con Poppler, Tesseract, `eng` y `spa`, activable mediante el perfil `ocr` de Compose. La imagen de Konae conserva Typst. La entrega instala y verifica el nuevo sidecar antes de retirar los binarios de OCR de una instalación que ya usa el módulo. El modo local sigue disponible para instalaciones nativas y desarrollo.

Gate y Kernel siguen validando la misma declaración de la app. El registro del operador valida una dimensión distinta al activar o reanudar trabajo. Si falta un adaptador requerido o su contrato es incompatible, la instalación identifica la operación y la versión que faltan. La admisión comprueba el adaptador antes de confirmar datos o fuentes nuevos. La restauración de una release ya confirmada prepara de nuevo su runner aunque el sidecar esté caído. Si el adaptador se cae después, falla esa operación con indisponibilidad y las demás rutas siguen activas. La selección es explícita. El archivo exportado conserva datos, reglas y versiones de entrada. La instalación de destino vincula su propio adaptador.

## Duración y fallos

Una llamada espera el resultado dentro del presupuesto de su invocación. En HTTP ocupa su plaza de Function durante la espera. Para cargas largas, la Function que consume un evento de Intake ejecuta la misma llamada fuera de la petición de subida. Documents sigue usando su cola de emisiones. El Kernel conserva identificadores, progreso y decisiones de reintento. El sidecar calcula dentro de un intento y puede perder todos sus temporales al reiniciar.

Una caída del sidecar puede perder el cálculo. OCR local y Typst pueden recalcularse con la misma entrada cuando el llamador o la cola admiten otro intento. El adaptador hace un intento por llamada. El orden, los efectos y la deduplicación del flujo completo siguen en el Kernel. Un proveedor externo que pueda cobrar requiere su propia garantía de deduplicación o reconciliación antes de admitir reintentos automáticos. Una capacidad con efectos hacia terceros, como SMTP, necesita un contrato que represente recepción incierta. El transporte se puede reutilizar cuando ese contrato exista.

## Alcance de la interfaz

OCR y Typst calculan un resultado a partir de una entrada preparada por el Kernel. Files y Actions conservan la publicación de blobs y las transacciones. FTS5 consulta el snapshot SQLite de la app. FTPS y correo entregan archivos a Intake, que sigue siendo responsable de su identidad y de las colas. El runner de Functions conserva su propio contrato de ejecución.
