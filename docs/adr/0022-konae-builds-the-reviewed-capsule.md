# Konae compila la Capsule que el propietario revisa

Estado propuesto. Al activar el builder en la instalación, esta decisión sustituirá las secciones del ADR 0006 sobre dónde compila el editor y cómo obtiene paquetes. Con el nuevo flujo, publicar cambios en Konae exige un build de la instalación de destino. El contrato de archivos y la validación del Kernel se conservan. Una carpeta exportada puede arrancar con los artefactos de su publicación anterior. [ADR 0006](0006-dist-is-the-publishing-contract-and-the-editor-builds-in-the-browser.md)

## La instalación que publica

```mermaid
flowchart TB
  E[Editor] --> P
  A[Agente] --> P
  C[konae publish] --> P
  subgraph K[Instalación Konae de destino]
    P[project_build] -->|Fuentes y ajustes del proyecto| W[Worker Linux]
    W --> R[Build de producción con referencia]
    R -->|Tras revisión y confirmación| H[Kernel]
    H --> D[Deployment]
  end
```

Los tres clientes pueden enviar fuentes o señalar una revisión guardada. Un build local permite desarrollar sin conexión. Al publicar, la instalación de destino comprueba quién lo solicita y fija la revisión que va a construir.

## Cómo se construye la app

```mermaid
flowchart TB
  S[Fuentes de la app y lock] --> N[Resolver dependencias]
  G[Registros npm y JSR autorizados] --> N
  N -->|Paquetes verificados| W[Receta estándar de Konae]
  C[Módulos y configuración del destino] --> W
  W --> T[Comprobar tipos y empaquetar sin red]
  T -->|Error| X[Diagnóstico para el editor, agente o CLI]
  T -->|Éxito| B[Páginas, assets y Functions declaradas]
  B --> R[Guardar resultado inmutable]
```

El resolver necesita acceso al registro cuando faltan paquetes. El worker lee las dependencias verificadas y compila en un directorio nuevo. Una app estática produce únicamente sus archivos públicos. Las apps con Functions incluyen también sus módulos de servidor.

## Cuándo hace falta volver a compilar

```mermaid
flowchart TB
  P[Publicar] --> Q{¿Hay un build del destino vigente y revisado para estas entradas?}
  Q -->|Sí| L[Preparar plan de publicación]
  Q -->|No| B[Compilar en Konae y revisar el resultado]
  B -->|Revisión aceptada| L
  L -->|Confirmar| V{¿Siguen vigentes el build y el contexto?}
  V -->|Sí| D[Publicar los bytes revisados]
  V -->|No| X[Explicar el cambio y pedir nueva revisión]
```

Si probaste la app en tu portátil, Konae aún debe preparar su versión de producción. Si ya revisaste esa versión en la instalación y coincide todo, el plan reutiliza el resultado. Un cambio de permisos entre el plan y la confirmación invalida el plan.

## Quién compila y qué se revisa

El editor conectado, el agente y `konae publish` solicitarán el mismo trabajo a `project_build`, incluso para apps estáticas sin Functions. Cada cliente identifica una revisión ya guardada o transfiere sus fuentes. La instalación comprueba los permisos y obtiene los ajustes efectivos del proyecto. Konae toma una instantánea completa de la Capsule candidata, con los archivos eliminados, los binarios y sus codificaciones resueltos antes de calcular el digest. El worker Linux ejecuta la misma receta estándar y el mismo ejecutable nativo que distribuye el CLI para ese destino. Produce el artefacto estático y, si corresponde, los módulos ESM del contrato de Functions. El adaptador de cada runner sigue siendo dueño de su preparación específica y el Kernel valida ambos artefactos al publicar. [Contrato de Functions](0018-typescript-functions-load-on-demand-and-use-kernel-services.md)

Un trabajo identifica la versión de protocolo y receta, el digest de fuentes, el lock, el gestor y su versión, la plataforma, el modo, las herramientas y los módulos y ajustes efectivos del destino. Konae vincula el resultado a un propietario, proyecto y revisión. La referencia es opaca, caduca y apunta a los bytes inmutables de ambos artefactos. Un diagnóstico devuelve fase, código, mensaje y, cuando existe, ruta relativa y posición. El editor y el agente muestran ese mismo diagnóstico.

La vista de revisión abre el resultado de producción. Para publicar, `release_plan` exige la referencia que emitió esa instalación. Si ya hay un resultado de producción vigente y revisado para esas mismas entradas, publicar reutiliza sus bytes. Si falta, Konae compila y ofrece el nuevo resultado para revisión. Importar o restaurar una publicación existente conserva los bytes de aquella versión; publicar cambios posteriores requiere un nuevo resultado de Konae. Konae comprueba alcance, vigencia, fuentes y contexto al generar el plan y otra vez al aplicarlo. Si cambia un módulo, la configuración, la revisión o el artefacto, hace falta una nueva revisión. Un trabajo cancelado o fallido nunca entrega una referencia publicable. La paridad de bytes que puede prometer el producto procede de servir el resultado revisado. Dos compilaciones independientes en distintas arquitecturas requieren evidencia separada.

## Versiones publicadas de una app

El propietario ve un número por publicación confirmada de su app, empezando por «Versión 1». Puede añadir una nota como «Reservas con confirmación». El editor, el agente y el recibo de `konae publish` muestran el mismo número. Mientras se edita la siguiente revisión, el editor puede mostrar «Versión 3 publicada · Borrador con cambios». Konae asigna el número automáticamente.

```mermaid
flowchart LR
  V3[Versión 3 activa] --> E[Editar borrador]
  E --> B[Build en Konae]
  B -->|Falla| E
  B -->|Listo| R[Revisar app y Functions]
  R -->|Publicación confirmada| V4[Versión 4 activa]
```

La versión abarca la app completa. Su registro asocia la revisión de fuentes, el build revisado, los digests de los artefactos, el contexto efectivo al publicar y la fecha. La procedencia del build conserva las versiones de la receta, del compilador y del gestor de paquetes. Así se puede explicar por qué dos builds de las mismas fuentes dieron resultados distintos. El historial conserva el registro de lo publicado incluso después de que caduque la referencia de revisión.

El Kernel asigna el número al activar la publicación y lo guarda junto con su recibo. Un build fallido, una revisión descartada o un plan que caduca dejan activa la versión anterior. Si el cliente pierde la respuesta después de publicar, recupera el recibo de esa operación con el mismo número. Si dos planes parten de la versión 3, solo uno puede activar la 4. El otro debe actualizar su plan y revisar cualquier cambio. La implementación debe contrastar estas reglas con las revisiones de proyecto y fuentes que ya guarda Konae. [Registro de publicación](../../kernel-rs/kernel/src/deployments/publication.rs)

La exportación conserva el número y la identidad de origen de la versión activa. Al trasladar la app, la importación muestra qué versión llegó y la siguiente publicación continúa la numeración. Dos copias que evolucionen por separado pueden mostrar «Versión 5». La identidad de la publicación de origen permite distinguirlas.

Para recuperar el comportamiento de una versión anterior, la propuesta es abrir sus fuentes como borrador y pasar por el build de destino, la revisión y el plan de esquema habituales. Si el propietario vuelve al código de la versión 3 después de publicar la 4, la siguiente publicación es la 5. Las reservas, cuentas y archivos actuales siguen su propio ciclo de vida. Cualquier pérdida de datos que implique el cambio de esquema exige la confirmación habitual.

## Versiones de cada Function

Cada Function tiene su propia secuencia de versiones dentro de la app. Cada versión publicada de la app fija qué versión de cada Function sirve el Kernel. El historial de la app muestra esa composición y el historial de una Function muestra en qué publicaciones se utilizó.

```mermaid
flowchart LR
  A4[App v4] --> C2[crearReserva v2]
  A4 --> L1[listarReservas v1]
  A5[App v5] --> C3[crearReserva v3]
  A5 --> L1
```

En este ejemplo el propietario publica solo la corrección de `crearReserva`. Konae parte de las fuentes de la app v4 publicada e incorpora el cambio seleccionado y sus dependencias. Los demás cambios pendientes del borrador quedan fuera de esa publicación. El plan muestra qué versiones van a cambiar. Si una edición compartida también afecta a `listarReservas`, Konae exige revisar el alcance ampliado antes de publicar. Un cambio exclusivo de la interfaz incrementa la versión de la app y conserva las versiones de todas sus Functions.

El identificador de una Function es su nombre declarado dentro de la app. Su versión identifica el contenido del módulo ESM, la versión del contrato de ejecución y su declaración normalizada, incluidos ruta, métodos, acceso y Actions autorizadas. Cambiar solo el acceso genera una versión nueva aunque el JavaScript sea idéntico. El esquema, las definiciones de Actions y los horarios quedan fijados por la publicación de la app. El Kernel valida esa combinación. El formato actual ya guarda el módulo y su hash por nombre. [Artefacto de Functions](../../src/kernel/functions.ts)

Al activar la publicación, Konae registra las versiones nuevas de Functions y la composición de la app en la misma operación. Un reintento devuelve el mismo recibo. Para recuperar solo una Function anterior se selecciona esa versión, se comprueba su compatibilidad con la app actual y se revisa el resultado en el destino. Si el build reproduce el mismo módulo y contrato, la nueva publicación de la app puede volver a referenciar la versión histórica. Si difieren, el plan muestra una nueva versión de la Function. La exportación conserva las versiones activas de las Functions y sus identidades de origen junto a la versión de la app.

## Qué puede ampliarse

La primera instalación solo ejecutará la receta estándar. La resolución materializará las dependencias de npm con versiones exactas, lock congelado e integridades. El resolver obtiene los bytes de registros permitidos. El compilador trabaja sin red, sin lifecycle scripts y en una carpeta nueva con salidas vacías. La caché podrá reutilizar paquetes verificados y montados en solo lectura. El formato compatible de JSR probado es `@jsr/scope__nombre` con versión exacta. Cada nuevo gestor debe demostrar resolución, tipos y bundle tanto para una página como para una Function, incluida la reconstrucción desde una exportación. [Pruebas de gestores y JSR](../architecture/build-packages-and-unkernel.md)

Los puntos de extensión son la receta versionada, la instalación de dependencias y el ejecutor. Un sustituto de esbuild, como Rolldown, entra detrás de la receta y debe pasar los casos con la misma Capsule. Oxlint puede aportar diagnósticos si el coste medido justifica incluirlo. tsrs puede evaluarse como comprobador de tipos con las declaraciones que Konae genera para Actions y Functions. Ninguna de estas herramientas requiere dar a una app acceso a plugins del proceso de build. [Investigación de herramientas](../architecture/app-build-tooling-research.md)

Los scripts personalizados permanecen en el CLI. Cuando la instalación recibe una receta que todavía no admite, explica el motivo y detiene la publicación. Para publicarla tendrá que admitir esa receta en un perfil de worker con aislamiento probado. El editor puede exportar sus fuentes y su receta para construirlas en otra máquina. La ruta local del navegador conserva la edición sin cuenta ni transferencia de fuentes. Mientras use esbuild-wasm y esm.sh, su preview es un borrador con divergencias de resolución y comprobación de tipos. Unkernel podrá ejecutar el binario Linux en esa ruta cuando pase los casos de conformidad y la latencia con una VM residente resulte aceptable.

## Cómo ejecutar el mismo builder

El primer contrato entre ejecutores será un proceso. Konae prepara un directorio de trabajo nuevo con fuentes y dependencias verificadas, exige salidas vacías y lanza su CLI con la receta estándar. La ampliación propuesta del CLI escribe un resultado JSON con veredicto, diagnósticos y digests de los artefactos terminados. El supervisor comprueba la terminación del proceso y valida las salidas antes de registrarlas. En un desarrollo local, el CLI puede mostrar la salida incremental que emita la herramienta. El empaquetado actual de un script personalizado acumula esa salida hasta que termina. [CLI actual](../../scripts/konae.ts)

El primer ejecutor será Linux nativo. El proceso de build y el Kernel pueden vivir en el mismo servidor. Para descargar un VPS pequeño, una fase posterior permitirá colocar el worker en otra máquina administrada por el operador. La instalación autoriza el trabajo, fija las entradas y la herramienta, recibe los artefactos por transferencia y emite la referencia de revisión. El operador debe controlar esa máquina y cómo ejecuta el trabajo. El digest del ejecutable identifica la herramienta utilizada. El portátil de un usuario normal puede compilar para desarrollo.

El primer servicio remoto reutilizará las llamadas MCP y las transferencias existentes. La operación propuesta `project_build` devuelve un identificador. `project_build_read` devuelve el estado, la fase y los diagnósticos acotados, o la referencia al resultado al terminar. Cancelar requiere una operación explícita sobre el trabajo, con los mismos permisos que consultarlo. El cliente puede reconectar usando el identificador. Los pipes llevan bytes del proceso, mientras que el supervisor decide el estado final del trabajo. Un cursor de logs o SSE se justificará cuando medir el tiempo de espera y el uso de los logs demuestre que la consulta de estado resulta insuficiente. [Cliente MCP](../../src/mcp/client.ts) · [Plan de publicación](../../src/deployments/release.ts)

La caché reutilizable guarda paquetes por integridad y herramientas por versión y plataforma. Las salidas y las escrituras del trabajo se descartan o se registran como resultado tras la validación. El worker limita el acceso a paquetes privados al propietario autorizado. En el navegador, unkernel puede usar OPFS para el disco de datos de una VM en un worker. Ese adaptador es opcional. Para usarlo sin una instalación de Node o npm en el equipo, Konae tendría que distribuir un host compatible con el SDK y aprovisionar las herramientas necesarias dentro del invitado.

La sonda de unkernel verifica que un programa invitado puede escribir en stdout y stderr y esperar confirmación por stdin antes de salir. También observa el código de salida 7 y la señal 15 al cancelar un único proceso. Para autorizar un worker de plataforma falta probar la terminación de todos los descendientes y el aislamiento entre trabajos. [Sonda](../../spikes/unified-build/unkernel-streams.mjs) · [Resultado](../../spikes/unified-build/unkernel-streams.json) · [SDK de unkernel](https://github.com/pithings/unkernel)

Una segunda sonda ejecutó la receta npm de un proyecto dentro de Unkernel en Chrome, en macOS y en un contenedor Linux. Los tres recibieron el mismo Linux ARM64, ejecutaron el `postinstall` y produjeron archivos idénticos con Vite y esbuild. Esto abre la opción de usar Unkernel también en el worker de la instalación. Su adopción para publicar requiere verificar el aislamiento multiusuario y el coste por trabajo. [Repetir la prueba](../../spikes/unified-build/unkernel-npm/README.md) · [Mediciones y hashes](../../spikes/unified-build/unkernel-npm/results.json)

El Kernel 0.13.0 abrió la app estática de esa sonda y ejecutó el módulo publicado de la Function con su runner Wasm. El SHA-256 del módulo instalado coincide con el de los tres builds. La sesión inicial pertenece a la respuesta HTTP de cada visitante. En esa versión y con esta app, el HTML servido fue idéntico para un visitante anónimo y un miembro autenticado. [Prueba por HTTP](../../spikes/unified-build/unkernel-npm/kernel-result.json)

### Un entorno aislado por build

Cada build gestionado se ejecuta en un proceso propio, dentro de un entorno aislado y desechable que también contiene a sus hijos, incluido esbuild. El supervisor de Konae vive fuera de ese entorno. Antes de arrancar, comprueba que puede aplicar el aislamiento y los límites. Si faltan, informa de que el ejecutor está indisponible y conserva el borrador para reintentar. Esta condición también se aplica al ofrecer un build aislado en el dispositivo del propietario. El CLI nativo actual ejecutado directamente en una carpeta sigue siendo el modo de desarrollo existente.

El resolver prepara las dependencias fuera del entorno. El compilador recibe una instantánea del proyecto y las dependencias verificadas en solo lectura. Dispone de espacio privado con cuota para archivos generados, temporales y salidas. Se ejecuta sin privilegios, con una lista explícita de variables de entorno, sin red y sin acceso a las credenciales, sockets o datos del Kernel ni al espacio de otros trabajos. El supervisor recibe stdout y stderr por pipes y limita los recursos del árbol completo, incluidos CPU, memoria, procesos y tiempo total.

Al cancelar o expirar el trabajo, el supervisor termina todo el árbol y descarta las salidas. Cuando el build termina con éxito, comprueba que ya no hay procesos que puedan modificar los archivos, recoge y valida los artefactos esperados y destruye el entorno. En Linux, el ejecutor de Functions ya usa cgroups para limitar y terminar grupos de procesos. El builder necesita su propio perfil para lanzar el compilador y esbuild. La prueba de aceptación arranca dos trabajos y cancela uno mientras uno de sus hijos escribe. El trabajo cancelado debe quedar sin procesos ni referencia publicable, y el otro debe terminar con sus propios artefactos. [Contención del ejecutor de Functions](../../kernel-rs/functions-executor/src/containment.rs)

## Cuándo se puede activar

La primera entrega conectada publica una Capsule completa con el worker Linux en la misma máquina que el Kernel. La instalación conserva el resultado inmutable. La vista de revisión, el plan y el Deployment leen ese mismo resultado. Para cada Function se conserva el hash del módulo y su declaración junto a la publicación. Esto permite identificar qué cambió desde el primer día. Los historiales numerados de app y Function siguen siendo objetivos del producto. Seleccionar una Function para publicarla dejando otras ediciones en el borrador requiere una fase propia. El worker en otra máquina y unkernel tampoco son requisitos para esta primera entrega.

Para una app con dependencias npm, el resolver de la receta estándar comprueba `app/package.json` y `app/package-lock.json` y ejecuta `npm ci --ignore-scripts` para el Linux de destino. El trabajo registra el digest del lock, la versión y configuración de npm que afectan al árbol, la arquitectura y la libc. Si falta el lock o discrepa del manifiesto, el propietario debe poder corregirlo antes de publicar. Las credenciales y la configuración privada del resolver quedan fuera del árbol entregado al compilador. La caché puede compartir tarballs públicos verificados por integridad. Cada trabajo materializa su propio árbol y el acceso a paquetes privados respeta el ámbito autorizado. [Contrato de npm ci](https://docs.npmjs.com/cli/v11/commands/npm-ci/)

La prueba de aceptación usa una página y dos Functions. La página y la primera Function consumen un valor de un módulo compartido. La segunda importa un paquete fijado por el lock. La carpeta del cliente contiene un `dist/index.html` antiguo y reconocible. En Linux se comprueban cuatro resultados:

- La instalación sirve el hash del HTML revisado y los bundles de Functions registrados en la publicación. El HTML antiguo del cliente queda fuera.
- Con la caché ya poblada, otro trabajo en limpio materializa las dependencias y compila sin red. En el mismo destino y con la misma receta reproduce los hashes.
- Al cambiar el valor compartido se modifican la página y la primera Function. La segunda conserva su hash.
- Mientras el primer trabajo termina, el supervisor cancela otro con un proceso hijo que sigue escribiendo. En cgroups v2 comprueba `populated 0` en `cgroup.events` para todo el subárbol. Solo el trabajo terminado y validado obtiene una referencia publicable. [Semántica de cgroup.events](https://docs.kernel.org/admin-guide/cgroup-v2.html#un-populated-notification)

El operador instala el worker como servicio separado del Kernel, con almacenamiento temporal por trabajo, límites de memoria, disco, tiempo y concurrencia. Una instalación sin worker anuncia que el build conectado no está disponible. Se puede seguir editando o compilando localmente y reintentar la publicación cuando vuelva el servicio. El operador puede desactivar nuevos trabajos sin afectar a los Deployments que ya sirven sus artefactos.

Antes de habilitarlo, la prueba de instalación debe cancelar el árbol de procesos completo y enfrentar dos trabajos simultáneos a sus límites. Debe comprobar el aislamiento de datos, credenciales y sockets del Kernel, el origen de los paquetes y la ausencia de red durante la compilación. Otra prueba debe publicar la misma revisión desde editor, agente y CLI, abrir la referencia y comprobar los bytes servidos. En el caso del CLI, la carpeta debe contener un `dist/` obsoleto que nunca llegue al Deployment. Cambiar los módulos entre plan y apply debe invalidar el plan. También debe rechazarse un plan de publicación que solo aporte artefactos del cliente. Para las carreras entre ediciones, la vista solo adopta la respuesta que corresponde a su candidato actual.

La comparación de latencia debe empezar al editar una fuente y acabar al observar la revisión en el DOM. Hay que medir la pestaña y la instalación con la misma app, en frío y en caliente, incluyendo subida, cola, instalación, type check y descarga. La prueba local de Chrome mide desde el cambio en la instantánea hasta su aparición en el iframe. Excluye la interacción con el editor, la sincronización de proyecto y el servicio remoto. [Sonda de preview](../../spikes/unified-build/preview-latency.mjs)

## Primer incremento

El primer incremento propuesto añade `konae build --standard` para páginas y Functions. La receta estándar debe poder invocarse sin consultar scripts raíz. El CLI debe reconocer `app/build.json` aunque falte `node_modules/` y, para los scripts raíz antiguos que requieren dependencias, exigir su instalación también al planificar la publicación. En las carpetas generadas, `konae build` usaría el compilador del CLI y `npm run build` el de la carpeta. Sus versiones pueden diferir. El navegador y la receta estándar nativa deben devolver el mismo código y mensaje cuando una Capsule exige una receta personalizada. Ambos ejecutarán los mismos casos de conformidad en CI. La sonda de publicación que se describe a continuación usó el binario experimental con `--standard`.

La sonda de publicación comprueba una app con TSX, CSS, PNG y una Function, y compara editor, propuesta del agente y carpeta exportada. También conserva el caso de un script personalizado que deja una imagen antigua al reutilizar su propio dist. El worker deberá usar un directorio nuevo por trabajo. Con el binario de prueba, el Kernel sirvió los bytes revisados y la Function respondió `function-ok`. En Chrome 158 sobre macOS ARM64, una edición TypeScript sin paquetes tardó 309 ms en llegar al DOM en la primera compilación y entre 32 y 34 ms en las cinco siguientes. Son seis observaciones de una sola app. En otra app, una página TypeScript y una Function sin dependencias externas produjeron archivos idénticos en macOS ARM64 y Linux ARM64. El binario Linux compiló sin red, con UID 65534 y con el sistema de archivos raíz en solo lectura. Esta ejecución cubre un trabajo. Las cuotas bajo concurrencia y la cancelación siguen pendientes, al igual que la operación remota, la referencia en release y el desplegable Linux. [Resultado de publicación](../../spikes/unified-build/standard-recipe-result.json) · [Medición de Chrome](../../spikes/unified-build/preview-latency.json) · [Comparación nativa](../../spikes/unified-build/native-comparison.json)
