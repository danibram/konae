# Acceso con passkeys en apps públicas y privadas

El [ADR-0023](../adr/0023-passkeys-for-private-apps.md) recoge la decisión del 15 de diciembre de 2026. Las cinco fases tienen implementación en el Kernel, el editor y la CLI. [La prueba de navegador](../../tests/passkeys.integration.test.ts) usa Chromium y autenticadores virtuales con credenciales detectables y copia de seguridad. Antes de publicar falta repetir el alta y el acceso con PIN o biometría en un dispositivo real y probar la sincronización entre dos dispositivos.

## Qué puede hacer el dueño

En una app pública puedo enlazar a `/_konae/login` para entrar con mi cuenta. Los visitantes pueden abrir la app sin identificarse. Las Server Actions comprueban mis permisos con el mismo `actor.id` que al entrar con contraseña.

Publico una app privada y abro Access > Users > App accounts. Pulso "Create user", escribo "Dani", dejo vacío el correo y elijo "Create user and register passkey". Mi dispositivo me pide confirmación en el dominio de la app. Al volver con la sesión abierta entro directamente. Cuando caduca, pulso "Entrar con passkey" y vuelvo a la página que pedí. La app carece de formulario de acceso y funciona sin correo ni cliente de Google.

La primera entrega admite cuentas personales sin email desde el alta. El dueño puede registrar su propia cuenta o pasar el enlace de alta a la persona que usará la cuenta. Quien tenga ese enlace puede registrar la primera credencial hasta que caduque. Hay que mostrar ese aviso antes de copiarlo.

## 1. Definir el contrato y cerrar las demás vías de acceso

[La política del Kernel](../../kernel-rs/kernel/src/app_accounts/policy.rs) y el [editor](../../src/lib/module-state.ts) comparten [los casos de validación](../../kernel-rs/kernel/src/module-cases.json). Las apps con email mantienen la contraseña y pueden añadir Google.

| Configuración | Resultado esperado |
| --- | --- |
| Falta `signInMethods` | Mantener el valor histórico `["password"]` |
| `["password"]` o `["password", "google"]` | Mantener las reglas actuales |
| `["passkey"]`, app pública o privada, Auth activo, registro cerrado y dominio propio de la app | Admitir al publicar por primera vez o al cambiar una app sin cuentas ni invitaciones pendientes |
| Republicación o importación con cuentas de passkey compatibles | Conservar el método, los identificadores y la política |
| `["password","passkey"]` o `["password","google","passkey"]`, app pública o privada con Auth activo y origen propio | Conservar el acceso por correo y la política de alta. Añadir passkeys por usuario |
| Registro abierto con passkeys como único método, origen compartido o combinación no admitida | Rechazar el cambio e indicar cómo corregirlo |
| Cambio que deja cuentas sin acceso o datos importados incompatibles con el método de destino | Rechazar antes de sustituir datos o ajustes |

- [x] Actualizar [el contrato del SDK](../../src/sdk/contract.ts), los tipos de carpeta y paquete, el validador del editor y el Kernel. Regenerar los lectores con `bun run sdk:render`. Compartir casos de aceptación, códigos y mensajes entre la Validation Gate y el Kernel para los datos que ambos conocen.
- [x] Aplicar los mismos límites en la primera publicación, `module_set`, republicación, cambios de dirección e importación. Usar `modules_read` antes y después de `module_set`, con el estado esperado y el permiso `manage_users`. Comprobar en el Kernel los datos vivos que el editor desconoce.
- [x] En modo exclusivo, bloquear en el servidor las rutas de contraseña, alta pública, correo, invitaciones, Google, "Open as" y `kernel enter`. Incluir enlaces emitidos antes del cambio y operaciones en curso. Comprobar de nuevo la política al terminar.

La fase termina cuando una petición directa a cada vía desactivada falla sin crear cuentas, sesiones ni correo. Probar también el cambio simultáneo de método y la creación de una invitación. Las apps actuales deben pasar sus pruebas sin cambiar ajustes.

## 2. Separar la cuenta de su dirección de correo

- [x] Migrar [el almacén de identidad](../../kernel-rs/kernel/src/app_accounts/auth.rs) en una transacción. Distinguir las cuentas personales de las de correo. Permitir email ausente solo en las primeras, conservar la unicidad de los emails y mantener intactos los IDs, contraseñas y vínculos existentes. El mismo código gestiona dueños, que conservan sus requisitos.
- [x] Guardar en `identity.sqlite` el nombre visible, un identificador WebAuthn opaco por cuenta y las credenciales con su clave pública, dominio, fechas y estado de revocación. Separar los permisos de alta y los retos temporales de los registros permanentes.
- [x] Revisar el listado, la paginación por email, suspensión, reanudación, sesiones, Usage, Signals, avisos y [el cliente del editor](../../src/deployments/client.ts). Mostrar nombre e ID cuando falte el email. Mantener `verified_at` vacío y evitar que el cambio a verificación obligatoria desactive estas cuentas.

Probar una base antigua y una nueva, dos cuentas con el mismo nombre visible y varias claves por cuenta. Verificar que cada una lee sus filas y sus archivos mediante su ID. Ninguna dirección inventada debe llegar a la cola de correo.

## 3. Registrar la primera passkey y abrir la app

- [x] Usar `webauthn-rs` para validar [WebAuthn](https://www.w3.org/TR/webauthn-3/#sctn-rp-operations) sin pedir nombre de usuario. Probar la verificación del usuario en autenticadores virtuales con credenciales detectables.
- [ ] Comprobar la sincronización de una passkey entre dos dispositivos físicos y la confirmación con PIN o biometría.
- [x] Desde una sesión del dueño, reservar la cuenta pendiente y un permiso breve de un solo uso. Guardar solo la huella del enlace, vincularlo a la app, cuenta y origen, y evitar que aparezca en registros o referencias HTTP. Reemitirlo invalida el anterior. Abrirlo con GET no lo consume.
- [x] Usar el dominio generado de la app o su dominio personalizado verificado. Mostrar la dirección elegida antes del alta. Exigir HTTPS en producción y comprobar el origen exacto. Probar el desarrollo local en un origen aislado admitido por el navegador. La vista previa del editor explica dónde probarlo.
- [x] En [la página de acceso del Kernel](../../kernel-rs/kernel/src/routing/serving.rs), pedir una credencial detectable con verificación del usuario. Activar la cuenta al validar el registro. Para entrar, verificar la respuesta sin pedir email y usar [la sesión habitual](../../kernel-rs/kernel/src/app_accounts/session.rs). Volver solo a rutas locales de la app.
- [x] Limitar los intentos y retos pendientes. Validar caducidad, propósito, navegador, origen, RP ID, firma y correspondencia entre credencial y cuenta. Consumir cada reto una vez bajo el bloqueo de identidad. Si el usuario cancela, ofrecer reintento sin abrir la app ni duplicar la cuenta.

Con Playwright y un autenticador virtual, completar alta, cierre de sesión y acceso a una ruta interna. Dos respuestas simultáneas al mismo reto deben producir una sola sesión. Repetir con otra app, un origen incorrecto, una cuenta suspendida, una clave revocada y un reto caducado. Ninguno debe abrir la página privada.

## 4. Administrar y recuperar el acceso

- [x] Incorporar la opción a la publicación y a [Access > Users](../../src/components/AppUsersView.tsx). Explicar si falta cerrar el registro o hay cuentas previas. Mostrar el estado pendiente, la dirección de alta y las credenciales registradas. Tras cada operación, volver a leer el estado antes de anunciar el resultado o reintentar.
- [x] Permitir añadir otra passkey tras verificar una existente. Al revocar, cerrar las sesiones de la cuenta e invalidar enlaces y retos. Avisar si era la última. Suspender impide entrar y completar un alta pendiente.
- [x] Si se pierden todas, pedir al dueño que vuelva a autenticarse y confirme la cuenta por ID. Revocar las claves anteriores antes de emitir otro enlace. Registrar quién lo hizo, cuándo y para qué cuenta. El dueño podría tomar el control de esa cuenta, por lo que la interfaz debe decirlo. Excluir credenciales delegadas y cuentas de correo.
- [x] Ofrecer el alta y la recuperación local en el Kernel independiente y registrar ambas operaciones. Verificar que ningún enlace de recuperación inicia sesión por sí solo ni reactiva cuentas suspendidas.

Probar dos autenticadores, perder uno, revocarlo y entrar con el otro. Perder ambos y recuperar la cuenta sin cambiar `actor.id`. Comprobar que una sesión anterior, una credencial de agente con `manage_users` y un enlace ya usado no pueden registrar otra clave.

## 5. Llevar la app a otra máquina

- [x] Extender [el paquete de exportación](../../kernel-rs/kernel/src/app_folders/package.rs) y las comprobaciones de importación. Conservar cuentas, claves públicas, dominios y revocaciones. Eliminar sesiones, permisos de alta, enlaces y retos. Distinguir una instalación nueva de una sustitución de datos en una app existente.
- [x] Antes de cambiar el dominio, explicar qué claves dejarán de funcionar. Al recuperar el mismo dominio, comprobar que el destino lo controla. Con otro dominio, pedir un alta nueva para la misma cuenta. No cambiar el RP ID de una clave existente.
- [x] Incluir las revocaciones de credenciales en el registro de recuperación de [ADR-0001](../adr/0001-an-app-is-one-folder-that-the-kernel-serves-with-or-without-konae.md#export-and-import). Restaurar una copia anterior a la revocación y comprobar que la clave sigue sin abrir la app. Repetir para almacenamiento local y S3.

La prueba final exporta una app con una fila y un archivo privados. En otra máquina, con el mismo dominio, el usuario entra con su passkey y recupera ambos. Con otro dominio, la clave anterior falla y el usuario vuelve a obtener sus datos tras el alta. En ambos casos una segunda cuenta sigue sin poder leerlos.

## Cómo repetir la prueba de navegador

Desde la raíz del repositorio, compila el editor con `bun run build`. En una máquina con Chromium de Playwright instalado, ejecuta la prueba con un solo trabajador. Si usas otro binario de Chromium, indica su ruta en `KONAE_TEST_CHROMIUM`.

```sh
KONAE_EDITOR_DIR="$PWD/dist" bun test --max-concurrency=1 tests/passkeys.integration.test.ts
```

Para incluir S3, pon `rustfs` y `mc` en el `PATH` y usa el entorno local desechable del repositorio. Pasa los ajustes del navegador y del editor al proceso de prueba porque el entorno elimina las variables de Konae heredadas.

```sh
python3 tests/smoke/with-rustfs.py env KONAE_EDITOR_DIR="$PWD/dist" \
  KONAE_TEST_CHROMIUM="$KONAE_TEST_CHROMIUM" \
  bun test --max-concurrency=1 tests/passkeys.integration.test.ts
```

## Entrega y trabajo posterior

Antes de publicar una versión, ejecutar las pruebas de contrato, cuentas, [seguridad](../../tests/security-auth.integration.test.ts), [exportación](../../tests/kernel-export.integration.test.ts), [importación](../../tests/import.integration.test.ts) y navegador, y compilar el editor. Repetir en un dispositivo real con biometría o PIN. Actualizar las guías de cuentas, módulos, CLI y recuperación con el flujo comprobado.

Si hay que revertir la entrega, detener nuevas altas y conservar un Kernel capaz de leer las cuentas existentes. No volver a una versión que desconozca el método ni activar contraseñas como salida automática.

## Ampliación del 16 de diciembre de 2026

El dueño usa "Manage" en la fila de la cuenta para enviar un enlace de un solo uso. Si la cuenta está activa, el Kernel comprueba que la persona tiene una sesión propia de esa cuenta al iniciar y terminar el registro. Una sesión de "Open as" no acredita ese control. El usuario conserva su contraseña o Google y el mismo ID. El alta con correo usa la invitación existente. Solo las cuentas sin correo admiten el restablecimiento por el dueño.
