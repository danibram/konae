# Una receta npm dentro de Unkernel

Esta prueba ejecuta el `npm run build` de una app en tres huéspedes Debian ARM64. Uno arranca desde Node en macOS, otro desde Node en un contenedor Linux sin red y otro desde el SDK web en Chrome. Los tres reciben los mismos bytes y ejecutan [el mismo trabajo](job.mjs). El servidor HTTP de la prueba de Chrome escucha en loopback y entrega los archivos al navegador. El proceso de npm corre dentro de la pestaña.

La [app de prueba](fixture/package.json) usa un `postinstall` que genera un JSON importado desde TypeScript. Su script de build llama a Vite para producir la página y a esbuild para empaquetar un módulo de Function. Esto ejercita el shell de npm, los scripts de instalación y los binarios Linux de los paquetes. Los tres huéspedes tienen un directorio de trabajo nuevo, entradas de solo lectura y 1024 MiB de memoria solicitada al SDK.

## Repetir la prueba

Desde la raíz del repositorio, con sus dependencias instaladas, hacen falta Node 26, npm, Bun, Chrome y Docker con soporte linux/arm64. Docker permite preparar la toolchain de esa arquitectura y reproducir un host Linux. La pestaña usa Playwright y Chrome instalado. Los scripts escriben en un directorio temporal.

```sh
dir=$(mktemp -d)
poc=spikes/unified-build/unkernel-npm
sh "$poc/prepare.sh" "$dir"
sh "$poc/run.sh" "$dir"
```

La preparación obtiene la versión fijada de Unkernel y su imagen Debian, extrae Node y npm de una imagen por digest y llena la caché desde el lock de la app. En esa fase `npm ci --ignore-scripts` descarga las dependencias sin ejecutar los scripts del proyecto. El huésped recibe la caché y ejecuta `npm ci --offline` con los scripts habilitados, seguido de `npm run build`. Todos los scripts del proyecto corren dentro de Unkernel.

El verificador recupera cada archivo público y cada módulo de servidor, compara sus nombres y SHA-256, abre la página generada por cada host y comprueba su texto. Para la Function, el verificador empaqueta una de las copias con el manifiesto que exige el Kernel, arranca una instalación local desechable y llama por HTTP a `/api/ping`. Comprueba qué worker atendió la petición, la respuesta y el SHA-256 del módulo instalado. Una segunda instalación en un directorio limpio debe fallar con `ENOTCACHED` cuando falta la caché. El trabajo comprueba que el huésped carece de `eth0` y que no puede escribir en el montaje de entrada.

El comando guarda el detalle de cada host y los bytes de sus archivos en `out/run.*/`. [results.json](results.json) recoge una ejecución. `buildMs` mide desde el arranque del huésped hasta la salida de `npm run build`, incluida la instalación. Excluye la descarga de entradas por el host, la comprobación en Chrome y la prueba con caché vacía. Los tiempos se tomaron en una sola máquina ARM64, con caché de paquetes preparada y un huésped nuevo por host. Otras pruebas compartieron la máquina durante parte de la medición.

Para verificar de nuevo los artefactos conservados, ejecuta `bun "$poc/verify-kernel.mjs" "$dir/out/run.XXXXXX"` con el nombre real de la ejecución. El script compara la sesión anónima y la de una cuenta efímera mediante `auth_session`, obtiene el HTML con cada identidad y registra solo sus hashes. [Resultado del Kernel](kernel-result.json)

## Probar otra app

Pasa la carpeta de un proyecto npm como segundo argumento de la preparación. El script toma el contenido del último commit de esa carpeta, incluido su `package-lock.json`. Usa un repositorio propio o de confianza para esta prueba local. El host necesita acceso al registro que usa el lock.

```sh
dir=$(mktemp -d)
poc=spikes/unified-build/unkernel-npm
sh "$poc/prepare.sh" "$dir" /ruta/a/mi-app
sh "$poc/run.sh" "$dir"
```

La app necesita un script `build` que genere archivos en `dist/`, `server/` o ambos. La sonda reserva esas rutas para los resultados y rechaza una instantánea que ya contiene alguna de ellas o `node_modules/`. Compara todos los archivos regulares exportados entre hosts. Esta versión admite nombres ASCII con letras, números, punto, barra, guion y guion bajo. Para otro proyecto, comprobar el comportamiento de la app requiere sus propias pruebas. El ejemplo incluido es el que comprueba también el DOM, la Function y el error de caché.

Probé también este camino con un proyecto npm en un subdirectorio Git. Su script copiaba una página HTML a `dist/index.html`. Comparé el contenido con el HTML original en los tres hosts. Al añadir un `dist/` antiguo al commit, la preparación rechazó el proyecto antes de descargar dependencias. [Resultado del proyecto estático](static-results.json)

## Alcance para Konae

La receta pertenece al proyecto. Un cambio de framework afecta al proyecto mientras sus herramientas puedan ejecutarse en este Linux y generar los archivos que Konae sabe servir. Un instalador que descarga un binario por su cuenta necesitará que el operador prepare también ese binario. Node y npm son herramientas de compilación. El resultado publicado consta de archivos estáticos de la app y de módulos JavaScript para las Functions declaradas. El Kernel sirve la app y el motor de JavaScript en WebAssembly ejecuta las Functions.

La sesión pertenece a la petición. El diseño prevé que el Kernel incluya el usuario y el estado de autenticación en la respuesta HTML para acelerar el primer render. En esta prueba con Kernel 0.13.0, las respuestas anónima y autenticada fueron idénticas al HTML de `dist/`. El SDK del checkout obtiene la sesión llamando a `auth_session`. [Implementación del SDK](../../../src/mcp/runtime.js)

La sonda exporta los archivos pequeños de esta fixture, con un límite de 1 MiB de base64 por archivo. La prueba de integración abre la carpeta con el Kernel 0.13.0 y el runner Wasm de su misma imagen. La publicación desde el editor o el agente queda pendiente. La prueba de red y montaje comprueba la configuración de estos trabajos. Un servicio multiusuario necesita pruebas de separación entre trabajos, cuotas y cancelación del árbol de procesos antes de aceptar scripts de terceros.
