# Gardening

Un agente debe poder localizar quién decide una regla, copiar un ejemplo vigente y demostrar qué ocurre cuando la incumple. La rutina diaria está en [AGENTS.md](../../AGENTS.md#gardening). El [mapa de dominios](../architecture.md#domain-map) enlaza cada decisión con sus consumidores y sus pruebas.

## Primera pasada

Tomamos como referencia `3c33c789` de `main`. Probamos los cambios por separado y los reunimos en una rama para revisar juntos el mapa y los ejemplos que enlaza. Los identificadores G01 a G12 conservan el orden del plan. La integración de las instrucciones de los agentes requiere revisión del responsable.

| Trabajo | Cómo comprobarlo | Qué observamos |
| --- | --- | --- |
| G01. Rutina de los agentes | [Guía](../../AGENTS.md#gardening), [pregunta opcional de revisión](../../.github/pull_request_template.md) y [preparación de versiones](../releasing.md) | La rutina cubre la búsqueda del ejemplo, la edición, la lectura del resultado y la revisión. El prompt para crear apps queda intacto. |
| G02. Reglas de módulos | [Casos compartidos](../../kernel-rs/kernel/src/module-cases.json), [lector](../../src/lib/module-state.test.ts) y [publicación por MCP](../../tests/mcp.integration.test.ts) | TypeScript rechazó `requries` y la prueba detectó la errata en JSON. HTTP requiere Actions. Los dos lectores rechazaron listas en lugar de cadenas en dos opciones. El Gate y la publicación rechazaron `miniapp.files.list()` con el mismo código y texto. Ambos aceptaron el cambio al activar Files. Ninguno de los dos paquetes del Gate incluyó los archivos de casos. |
| G03. Contratos | [Flujo de PR](../../.github/workflows/contracts.yml) y [comando local](../../scripts/test-contracts.sh) | `bun run test:contracts` pasó 339 pruebas de Bun y 3 de Rust. Al cambiar un mensaje en un solo consumidor falló su caso. Al alterar solo `docs/sdk.md` falló la comparación y señaló el generador. El flujo escucha todas las PR sin filtros de rutas. |
| G04. Mapa | [Comprobación de enlaces](../../scripts/domain-map.test.ts) y [sitio](../../scripts/docs-site.test.ts) | Revisamos las doce familias del inventario de Git. Desde la raíz se llega a la prueba en dos enlaces. También llegamos desde el vocabulario y el índice de ADR. Pasaron los casos de atajos, vista previa, rutas, SEO, HTTP, avisos, Signals, Usage, File intake, cron e inventario. |
| G05. Edición | [Aplicar una propuesta](../../src/agent/apply.test.ts) y [dos pestañas](../../tests/e2e/local-platform.e2e.ts) | En una pestaña la propuesta caducó. En dos, el Kernel rechazó el único intento de guardar la revisión antigua. Al reabrir el proyecto conservaba la edición manual y todos los demás archivos. Los tres casos de Playwright pasaron dos veces, incluido el rechazo por falta de LIMIT. |
| G06. Identidad y archivos | [Gallery publicada](../../tests/gallery-release.integration.test.ts) | Bruno recibió el rechazo del guard y tampoco pudo borrar los bytes. Ana eliminó la foto. Contamos una sentencia DELETE declarada y una invocación de borrado por intento. La prueba no observa SQL adicional que pudiera ejecutar el Kernel por dentro. |
| G07. Publicación | [Respuesta perdida](../../tests/mcp.integration.test.ts) y [build revisado](../../src/deployments/release-reviewed.test.ts) | Tras confirmar la publicación, el cliente perdió la respuesta. Registramos un `release_apply`, un `release_read`, una única revisión nueva en `project_inspect` y el contenido esperado en la URL publicada. |
| G08. Traslado | [Kernel independiente](../../tests/kernel-export.integration.test.ts) y [Club](../../examples/showcase/club/replay.ts) | Tras reiniciar, dos cuentas leyeron cada una su nota. El origen recibió cero peticiones. El destino rechazó la consulta sin LIMIT. Pasaron también la importación, el paquete anterior y el inventario. Club usa las fuentes y el artefacto exportados. |
| G09. Functions | [Prueba de los dos motores](../../scripts/test-exported-functions-compose.sh) | StarlingMonkey y deno_core pasaron los mismos 11 casos en ARM64 con la imagen 0.34.1. Ambos abrieron el archivo, incrementaron el contador y lo leyeron. En la ruta restringida ambos lo abrieron y rechazaron la acción con 403 antes de ejecutar SQL. El contador quedó en 2. |
| G10. Generación | [Contrato del SDK](../../src/sdk/contract.test.ts) y [Gallery](../../tests/gallery-release.integration.test.ts) | El ejemplo de `miniapp.files.url` de la web y de `platform_guide` produjo la URL que usaba Gallery. Dos generaciones del SDK, las plantillas y el sitio de 92 páginas dieron los mismos archivos versionados. El comando de build se mantuvo. |
| G11. Recuperación | [Observador del WAL](../../tests/recovery-work.test.ts) y [restauración](../../tests/copy-restore.integration.test.ts) | El observador leyó la revocación confirmada. Bastó una restauración en ambas revisiones. La cuenta suspendida recibió 403 y la activa leyó su fila. En directorio y MinIO recuperamos la app sin reiniciar y con 43 lecturas de otra app por prueba. |

## G12. Prueba sin contexto previo

Repetimos cuatro tareas en árboles desechables de `3c33c789` y `85f67eb7`. Cada sesión recibió el enunciado, preparó un diff y ejecutó su prueba. Revisamos los cambios antes de descartarlos. Ningún agente necesitó una pista sobre rutas ni duplicó una decisión. Una tarea omitió una comprobación en la base. Las cuatro la completaron en la segunda ronda.

| Tarea | En la base | Con Gardening |
| --- | --- | --- |
| Añadir una dependencia entre módulos | El agente regeneró el registro y tuvo que ampliar los dos lectores de pruebas. | El agente cambió el contrato, regeneró el registro y añadió dos casos sin tocar los lectores. Localizó también la regla de LIMIT, el caso SQL y ambos consumidores. |
| Borrar solo notas propias | Una mutación con actor y guard, probada en vista previa. | El Kernel rechazó al visitante y al segundo usuario. La autora eliminó una nota y conservó la otra. |
| Perder la respuesta al publicar | La CLI consultó el recibo simulado. Faltó comprobar la revisión en una instalación. | El agente perdió también la primera lectura. Recuperó el recibo del mismo plan, verificó la revisión activa y abrió la página. |
| Trasladar una app privada | Club conservó las reglas, aunque el ejemplo reconstruía el artefacto desde el árbol original. | El agente abrió la carpeta exportada, probó el acceso en ambos destinos y comparó las notas visibles. Incorporamos la mejora al ejemplo. |

Medimos cinco ejecuciones después de calentar la caché en la misma máquina. La mediana del grupo común fue de 8,55 s en la base y 7,66 s en la rama. El grupo incluía tipos, SDK, SQL, inventario, Gate y dos filtros Rust. El comando completo de la rama, con los casos de módulos ya separados, tardó 7,65 s de mediana sin las pruebas de Docker en paralelo. Con Docker y navegador en paralelo subió a 17,98 s. Estas cifras miden la máquina local.

## Segunda pasada

Partimos de `fc16a4a0`. La revisión encontró ejemplos que seguían compilando aunque pedían permisos equivocados, cambiaban la petición que pretendían probar o daban por buena una escritura sin leerla.

- [Módulos](../../kernel-rs/kernel/src/modules/mod.rs). Los casos compartidos ejercitan decisiones que toman tanto el Gate como el Kernel. Las pruebas de `module_set` comprueban en el Kernel qué ocurre con opciones inválidas, revisiones antiguas y acciones publicadas. El rechazo identifica la acción a partir de la misma versión que bloqueó el cambio.
- [Publicación](../../examples/replay-support.ts). Los ejemplos y las pruebas leen la revisión, envían los módulos que declaró el autor y comprueban el recibo del plan. [Gallery](../../tests/gallery-release.integration.test.ts) prueba la diferencia entre omitir Files y desactivarlo.
- [Editor](../../tests/e2e/local-platform.e2e.ts). El guardado y las propuestas comparan rutas, bytes y codificación. Las pruebas leen los archivos guardados. Una recarga de Vite conserva la inicialización de esbuild.
- [Avisos](../../examples/probes/notify-rows/replay.ts). La primera ejecución manual cambia cinco filas y envía a cada cuenta sus tareas en el buzón local. La segunda cambia cero filas y no duplica avisos.
- [Paquetes](../../scripts/package-files.test.ts). Una descarga incompleta deja libre el destino para reintentar. Un archivo anterior se conserva.

Para repetir la comprobación rápida, ejecuta `bun run test:contracts`. Para probar las apps en instalaciones temporales, ejecuta `bun examples/showcase/replay-all.ts`, `bun examples/probes/replay-all.ts` y `bun examples/product-fit/smoke.ts`.

## Próxima revisión

- En cada versión, repite una tarea sin dar rutas y revisa las excepciones pendientes.
- Si se añade instrumentación de SQL a las acciones normales, amplía la prueba de Gallery para contar las sentencias internas por intento. Conserva el caso con dos usuarios para detectar una consulta de autorización previa.
