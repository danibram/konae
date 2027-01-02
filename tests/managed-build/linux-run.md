# Probar las compilaciones gestionadas en Linux ARM64

En un Mac con Apple Silicon, abre la raíz del repositorio y ejecuta:

```sh
bun run test:managed
```

El comando usa la máquina de Podman `podman-machine-default`. Para elegir otra máquina que ya esté en marcha, ejecuta `KONAE_TEST_MACHINE=nombre bun run test:managed`.

## Preparar el Mac

Instala Bun, Node, Google Chrome, Podman y jq. Ejecuta `bun install --frozen-lockfile` en la raíz del repositorio. La primera ejecución descarga las imágenes, las dependencias de Rust y las herramientas de compilación. El worker necesita acceso a `registry.npmjs.org`.

Comprueba el estado de la máquina con `podman machine list`. Si aún no tienes ninguna, créala con `podman machine init --cpus 4 --memory 6144`. Si está apagada, ejecuta `podman machine start podman-machine-default`.

La prueba usa Fedora CoreOS ARM64 con systemd, cgroup v2 y bubblewrap. El usuario `core` debe poder usar `sudo` sin contraseña. La máquina debe ver el repositorio y tu directorio personal en las mismas rutas que el Mac.

## Qué comprueba el comando

1. Compila el Kernel y el servidor de Konae desde los archivos actuales. Lee la versión de [package.json](../../package.json) y comprueba la etiqueta de la imagen ARM64 de Konae. Verifica los SHA-256 al copiar el preparador y el runner Wasm.
2. Compila la app de prueba y llama a sus rutas HTTP. Comprueba el acceso anónimo y con cuenta, el proceso Wasm y el contenido del módulo instalado.
3. Compila la CLI para Linux. La [prueba de publicación](../managed-release.integration.test.ts) traslada la app a otra instalación y comprueba la cuenta, la fila y los permisos.
4. Prueba los límites de CPU, memoria, procesos y disco. Cancela un trabajo y comprueba que el otro termina.
5. Arranca una instalación temporal y su [worker](../../ops/build-worker/README.md). Espera a que `session_inspect` confirme que el worker admite trabajos. Abre un túnel SSH local y ejecuta [las pruebas del editor](../e2e/managed-build.e2e.ts) con Playwright.

Para filtrar las pruebas de Playwright, usa `bun run test:managed --grep "cancel"`. Las fases anteriores se ejecutan completas. El caso de corrección con un modelo local requiere `KONAE_TEST_MODEL_URL` y admite `KONAE_TEST_MODEL_ID`. Sin esa URL, Playwright marca ese caso como omitido tras comprobar el diagnóstico del error.

## Después de la prueba

Al terminar o pulsar Ctrl+C, el comando cierra el túnel y detiene sus servicios. Borra los datos de prueba, los contenedores y los volúmenes temporales de Bun. Conserva la VM en marcha, las imágenes y las cachés de herramientas y de Cargo. Los volúmenes de Cargo se llaman `konae-ci47-target` y `konae-ci47-registry`.

Si falla el arranque, busca los mensajes de systemd al final de la salida. Cada ejecución usa nombres de servicio propios. Si el Mac pierde la conexión, systemd detiene el servidor y el worker a los 30 minutos.
