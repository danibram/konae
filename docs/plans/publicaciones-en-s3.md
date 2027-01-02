# Actualizar Konae sin interrumpir las apps

Propuesta para instalaciones con `KONAE_STORAGE_*`. El modo local sigue funcionando sin S3. Una exportación debe poder arrancar en otra máquina con sus cuentas, datos y reglas, sin acceso al bucket original.

## Qué problema resolvemos primero

Quien cambia un botón del editor debería poder publicar ese cambio mientras otra persona guarda una fila en su app. Quien actualiza el Kernel debería saber cuánto esperará esa persona y qué pasará con su escritura si falla el arranque.

El [plan operativo](operacion-konae.md#prioridades-y-orden-de-entrega) fija el orden. Primero hay que detectar una app caída aunque el proceso responda y ensayar la vuelta a la versión anterior. Separar la entrega del editor y probar el relevo del Kernel puede hacerse antes de migrar las publicaciones. Mover archivos a S3 por sí solo deja el mismo corte si el proceso que recibe todas las peticiones se detiene.

## Revisión de las decisiones

### 1. Publicar la interfaz del editor por separado

La [imagen actual](../../Dockerfile.konae) incluye el editor. El [servidor del editor](../../kernel-rs/konae/src/editor/mod.rs) ya admite `KONAE_EDITOR_DIR` y reserva las rutas de la API. Usar un directorio estable que vea el proceso en ejecución. Instalar primero los recursos con nombres versionados y sustituir `index.html` al final mediante un cambio atómico. Conservar los recursos anteriores mientras haya pestañas que puedan pedirlos. Revisar también los archivos con nombres estables para evitar mezclar versiones.

La alternativa es servir el editor desde el proxy. Añade otra configuración de rutas y cabeceras. La reservaría para instalaciones donde el despliegue obligue a reemplazar el contenedor para cambiar archivos. Los cambios incompatibles de API requieren una transición que admita ambas versiones del editor.

**Comprobación.** Publicar y revertir la interfaz con una pestaña antigua y otra nueva. El PID del Kernel se mantiene, ambas cargan sus recursos y una sesión de la app puede seguir escribiendo.

### 2. Mantener el puerto durante el cambio de Kernel

**Probarlo en el supervisor real.** Preparar la imagen antes de parar el proceso, dejar que termine las peticiones admitidas y esperar a que suelte el volumen. El supervisor conserva el puerto y encola conexiones nuevas. El sustituto verifica la instalación antes de aceptarlas. Existe una [configuración para un servicio nativo](../operate.md#keep-http-connections-queued-during-an-upgrade). En un contenedor hay que comprobar que el descriptor llega al binario.

Si el supervisor no puede entregar el puerto, evaluar una cola limitada en el proxy antes de enviar peticiones al servidor. Evitar dos escritores simultáneos sobre el mismo volumen. Una petición ya enviada puede haber confirmado una escritura aunque el cliente pierda la respuesta. Repetirla exige una clave de idempotencia y una comprobación del resultado.

**Límite.** Durante el relevo puede haber espera. La cola puede llenarse y las conexiones abiertas no se trasladan. Si el primer proceso tarda en cerrar, hay que medir ese tiempo también. Si el nuevo falla, detenerlo antes de volver a la imagen anterior y comprobar que el esquema sigue siendo compatible.

### 3. Conservar SQLite local y recuperar solo lo pendiente

**Mantener el diseño actual y medirlo.** SQLite trabaja en disco. S3 confirma las escrituras. Tras un cierre limpio, comprobar la imagen local y su historial confirmado. Reutilizarla si coinciden, aplicar los segmentos posteriores del WAL si enlazan con ella y reconstruir solo la base afectada ante una divergencia. Una app dormida sin trabajo pendiente no debe abrirse durante la actualización.

Usar únicamente SQLite local con copias periódicas simplificaría el camino de escritura, pero permitiría perder operaciones ya confirmadas si se pierde el disco. Mantener la [garantía de durabilidad](../adr/0018-s3-holds-the-confirmed-sqlite-history.md). Si las mediciones muestran que el coste está en verificar cuatro bases al consultar una fila, estudiar su apertura independiente sin separar las comprobaciones de identidad y permisos que exige esa consulta.

### 4. Guardar la publicación exacta en S3

**Hacerlo antes de retirar la dependencia de la carpeta.** Hoy [la recuperación omite los builds](../../kernel-rs/kernel/src/app_recovery/repository.rs) y [el arranque usa la presencia de dist](../../kernel-rs/kernel/src/server/startup.rs) para distinguir una instalación existente. Al retirar `dist` en [el ensayo con dos apps](evidence/reinicios-2026-12-13.md#falta-el-directorio-publicado), la app afectada devolvió 404. El [procedimiento actual](../operate.md#rebuild-a-recovered-publication) exige parar el servidor y reconstruir a partir de las fuentes publicadas. El resultado puede diferir en bytes.

Al [publicar](../../kernel-rs/kernel/src/deployments/publication.rs), guardar los bytes validados bajo claves privadas e inmutables por app y versión. Un manifiesto pequeño vincula cada ruta con su objeto, tamaño, tipo y huella. Separar el código de servidor y el inventario de adjuntos. Verificar los objetos antes de confirmar la referencia por el mecanismo de publicación existente. El [catálogo](../../kernel-rs/kernel/src/installation/app_catalog.rs) debe identificar la revisión activa incluso sin carpeta local.

Un único archivo comprimido facilitaría el transporte, pero obligaría a descargar el conjunto para servir un CSS. Reservarlo para exportaciones. Recompilar al arrancar también depende de herramientas y paquetes que pueden haber cambiado.

**Migración.** Activar por app. Copiar publicaciones antiguas verificables fuera del arranque. Mantener el lector anterior si falta el build. Interrumpir una publicación a ambos lados de la confirmación y comprobar que se sirve una versión completa. Conservar los objetos que necesiten la versión anterior y las copias retenidas.

### 5. Servir recursos públicos sin despertar la app

**Empezar dentro del Kernel.** Hoy [logical_route](../../kernel-rs/kernel/src/server/http.rs) abre la app antes de despachar la petición. El catálogo resuelve direcciones, pero una dirección válida por sí sola no concede acceso. Al publicar, registrar qué rutas públicas pueden responderse con bytes fijos. Antes de abrir la app, comprobar dominio, ruta, revisión confirmada, acceso vigente y posibles coincidencias con Functions.

Empezar por GET y HEAD de CSS, JS, imágenes y fuentes. Usar el mismo tratamiento de cabeceras, límites y métricas. Incorporar HTML solo cuando se pueda reproducir la respuesta completa, incluida la CSP, sin consultar al visitante ni leer filas. En caso de duda, seguir el flujo completo de autorización. Las respuestas privadas nunca entran en una caché pública.

La alternativa es un proxy que sirva desde S3 incluso mientras el Kernel está parado. **Aplazarlo salvo que las páginas estáticas deban responder durante el relevo sin esperar.** Ese proxy tendría que conocer suspensiones, bajas, cambios de dominio y de visibilidad. Antes de adoptarlo, demostrar que retirar el acceso impide nuevas entregas aunque la caché esté caliente. El bucket sigue siendo privado.

### 6. Mantener los adjuntos fuera de la apertura

**Conservar la autorización de Konae.** Una subida o descarga corresponde a un objeto concreto. La apertura normal ya evita consultar cada objeto, pero aún procesa el inventario. Separar ese inventario del manifiesto web. Una petición de CSS no debe leerlo. Una descarga comprueba el permiso y la integridad del archivo solicitado. Un adjunto ausente debe afectar solo a las operaciones que lo necesitan.

Las URL firmadas pueden reducir el tráfico del Kernel en transferencias grandes. **Aplazarlas hasta medir un cuello de botella de transferencia.** Si se justifican, probar primero subidas a claves temporales únicas. Reservar cuota, verificar tamaño y huella, fijar la versión aceptada y confirmar una sola referencia. Mantener la descarga por el Kernel cuando se necesite revocación inmediata. Conservar la API de `miniapp.files`.

### 7. Decidir qué puede desaparecer del disco

**Retirar dependencias por etapas.** Las fuentes se necesitan para editar, publicar o exportar. Los paquetes privados de Functions se necesitan para ejecutar código. Validar cada paquete al publicar y preparar la versión compatible mediante su adaptador al invocarla. Medir la primera llamada tras una actualización. Precalentar solo las versiones cuyo arranque perjudique el tráfico real.

Mantener en disco SQLite y sus diarios, la identidad y el bloqueo del nodo, configuración del operador y temporales de trabajo. Permitir cachés limitadas de recursos y código preparado. Prohibir toda caché local aumentaría la latencia y el tráfico a S3. La prueba de independencia consiste en poder borrar esas cachés con el servicio parado y volver a servir la publicación sin recompilarla ni restaurar adjuntos.

## Cómo aprobar cada cambio

Ampliar la [prueba de reinicio con RustFS](../../tests/smoke/durable-restart.py). Hoy cubre dos apps, sesiones, fallos de caché, un adjunto ausente y conexiones en espera. Falta medir el relevo completo con el supervisor de la instalación. Usar una app sintética antes de migrar una con usuarios.

| Prueba | Criterio para avanzar |
| --- | --- |
| Actualizar solo el editor con tráfico | Cero reinicios del Kernel. Las sesiones y escrituras continúan. |
| Sustituir el Kernel con tráfico | Medir desde SIGTERM hasta la primera lectura autenticada y registrar por separado cierre, arranque y apertura. En 30 reinicios con 30 ms de latencia por petición a S3, usar como objetivo inicial un percentil 95 inferior a 3 s. |
| Enviar lecturas y escrituras durante el relevo | Dentro de la capacidad declarada de la cola, cero errores de conexión o HTTP inesperados. Verificar por identificador que cada escritura confirmada existe una sola vez. Ensayar aparte cola llena, arranque fallido y conexiones largas. |
| Reiniciar con 1, 100 y 1.000 apps dormidas sin tareas vencidas | Cero aperturas de esas apps y cero descargas de fuentes o builds por app. Con imágenes coincidentes, cero descargas de instantáneas y WAL. Medir también el coste de recorrer el catálogo local. |
| Pedir el mismo CSS con 0, 100 y 10.000 adjuntos | Cero aperturas de bases de la app, lecturas del inventario y operaciones sobre adjuntos. Con caché vacía, descargar como máximo el manifiesto web y el CSS. |
| Cambiar una app a privada, suspenderla o reasignar su dominio | Ninguna petición nueva recibe contenido que ya no le corresponde. Probar alias, rutas compartidas y caché caliente. |
| Borrar cachés, perder el volumen y exportar | Ejecutar tres ensayos separados. El primero conserva la publicación sin reconstruirla. El segundo recupera el estado confirmado. El tercero funciona en otra máquina sin el bucket original y mantiene las reglas de dos usuarios distintos. |

Si las dos primeras decisiones resuelven los cortes, desplegarlas por separado. La migración de publicaciones puede seguir a su ritmo. El proxy independiente y las transferencias directas quedan fuera del primer despliegue.
