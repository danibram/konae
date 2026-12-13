# Reiniciar con dos apps y retirar una publicación

El 13 de diciembre de 2026 probé dos casos en macOS ARM64 con MinIO local y el binario de depuración de la carpeta de trabajo. El repositorio estaba en `2d89a12d` con cambios locales. El SHA-256 del ejecutable fue `99a7ec65eedc4c5372dedff9fd837709dddca94f2715f963ed6b3085820f9e1b`. Identifica el binario medido. El commit por sí solo no reproduce ese binario.

## Treinta reinicios limpios

El ensayo publica dos apps, abre las dos, crea sesiones, sube dos adjuntos privados a alfa y guarda una fila. Tras el primer cierre, beta queda inactiva. El proxy espera 30 ms por petición a MinIO. Cada ciclo envía SIGTERM, espera la salida, lanza el mismo binario en otro puerto con el mismo volumen, espera a que responda salud, comprueba el HTML y lee la fila original con la sesión anterior. Las 30 lecturas devolvieron la fila esperada.

| Tramo en ms | Mediana | p95 | Máximo |
| --- | ---: | ---: | ---: |
| Cierre y salida | 362,5 | 385 | 1.411 |
| Lanzamiento hasta salud, incluido el sondeo | 572 | 602 | 797 |
| Primera página de alfa | 444 | 473 | 641 |
| Consulta autenticada tras la página | 6 | 7 | 7 |
| Ciclo completo | 1.387 | 1.608 | 2.657 |

[Las 30 muestras](reinicios-2026-12-13.jsonl) incluyen el primer ciclo, el más lento. Cada columna usa los tiempos del tramo correspondiente. El p95 es la muestra 29 en orden ascendente. El reloj mide el total por separado. La consulta aprovecha que la página ya abrió la app. Estos tiempos describen la secuencia del ensayo. Para saber cuánto espera un cliente hacen falta peticiones continuas a través del proxy real.

Desde el lanzamiento hasta salud hubo una mediana de 7 operaciones S3 y hasta terminar la consulta hubo 21, con máximos de 11 y 25. Los contadores excluyen el cierre. En los 30 ciclos, `startup_app_heads` registró cero GET de cabeceras de las bases de negocio antes de salud. Hasta terminar la consulta hubo cero GET de instantáneas y segmentos y cero operaciones sobre los dos identificadores de adjunto. Aún hay lecturas de metadatos. El ensayo no mide el coste de inventarios grandes, una caída brusca, el cambio de versión ni una escritura concurrente.

Repetí el bloque de reproducción desde un entorno nuevo. [La segunda tanda de 30 ciclos](reinicios-2026-12-13-repeticion.jsonl) dio una mediana de 1.356 ms, p95 de 1.512 ms y máximo de 2.506 ms. Los tres contadores de accesos a cabeceras de negocio, historia y adjuntos se mantuvieron a cero. La tabla anterior describe la primera tanda.

## Falta el directorio publicado

En un entorno temporal nuevo repetí la preparación y moví el directorio `dist` de alfa fuera de su carpeta con el proceso parado. Tras arrancar, comprobé la salud, pedí ambas páginas por su dominio y repetí la consulta de salud.

```text
health True
alpha (404, False)
upload objects []
app-data GET 0
beta (200, True)
health after True
```

Ambas ejecuciones dieron el mismo resultado. Alfa respondió 404. Beta entregó su página. El proceso indicó salud correcta antes y después. Los contadores del segundo ensayo cubren desde el lanzamiento hasta consultar alfa. El fallo provocado demuestra que una comprobación de proceso puede pasar con una publicación ausente. La causa de los cortes de una instalación concreta sigue pendiente de contrastar con sus registros.

## Repetir en un entorno desechable

Desde la raíz, con el binario de prueba ya construido, Python 3, `minio` y `mc` en PATH. Se usaron MinIO `RELEASE.2025-09-07T16-13-09Z` y mc `RELEASE.2025-08-13T08-35-41Z`. Cada ejecución de [with-minio.py](../../../tests/smoke/with-minio.py) crea su propio entorno. El bloque reutiliza la preparación de [durable-restart.py](../../../tests/smoke/durable-restart.py) hasta el primer borrado de un objeto. Si cambia el escenario de esa prueba, revisar el punto de corte.

```bash
set -eu
work=$(mktemp -d)
cp tests/smoke/{common-cut,durable-apps-startup,durable-restart,app-recovery,s3-gate}.py "$work/"
cat > "$work/measure.py" <<'PYTHON'
from pathlib import Path
src=Path(__file__).parent
gate=src/'s3-gate.py'
s=gate.read_text()
assert s.count('            def forward(self):')==1
gate.write_text(s.replace('            def forward(self):','            def forward(self):\n                import time\n                time.sleep(0.030)'))
assert (src/'durable-restart.py').read_text().count('        app["delete_lab_object"]')==1
initial=(src/'durable-restart.py').read_text().split('        app["delete_lab_object"]')[0]
(src/'run.py').write_text(initial+'''
            stop = time.monotonic()
        for i in range(30):
            down=time.monotonic()
            offset=len(gate.observe())
            with cut["server"](binary,env) as (port,proc):
                ready=time.monotonic()
                startup=gate.observe()[offset:]
                assert_page(port)
                page=time.monotonic()
                assert entries(port,session)==rows
                read=time.monotonic()
                events=gate.observe()[offset:]
                paths=[urlsplit(e["path"]).path for e in events]
                print(json.dumps(dict(cycle=i+1,stop_ms=round((down-stop)*1000),ready_ms=round((ready-down)*1000),
                    page_ms=round((page-ready)*1000),query_ms=round((read-page)*1000),
                    total_ms=round((read-stop)*1000),startup_ops=len(startup),s3_ops=len(events),
                    startup_app_heads=len(fixture["app_head_gets"](startup)),
                    history_get=sum(e["method"]=="GET" and any(p in e["path"] for p in ("/snapshots/","/segments/")) for e in events),
                    upload_ops=sum(private in p or other in p for p in paths))),flush=True)
                stop=time.monotonic()
main(Path(sys.argv[1]).resolve(strict=True))
''')
(src/'miss.py').write_text(initial+'''
        (root/"apps/startup_idle_alpha/dist").rename(root/"withheld")
        offset=len(gate.observe())
        with cut["server"](binary,env) as (port,_):
            def get(host):
                try:
                    page,_=app["app_request"](port,host,"/")
                    return (200,host.split(".")[0].replace("-","_").encode() in page)
                except HTTPError as fail:
                    return (fail.code,False)
            print("health",cut["request"](port,"/_konae/health")[0]["ok"])
            print("alpha",get(HOST))
            events=gate.observe()[offset:]
            print("upload objects", [e["method"] for e in events if private in e["path"] or other in e["path"]])
            print("app-data GET", sum("/app-data/" in e["path"] and e["method"]=="GET" for e in events))
            print("beta",get(SLEEPER))
            print("health after",cut["request"](port,"/_konae/health")[0]["ok"])
main(Path(sys.argv[1]).resolve(strict=True))
''')
PYTHON
python3 "$work/measure.py"
python3 tests/smoke/with-minio.py python3 "$work/run.py" kernel-rs/target/debug/konae > "$work/results.jsonl"
python3 tests/smoke/with-minio.py python3 "$work/miss.py" kernel-rs/target/debug/konae > "$work/missing.log"
printf '%s\n' "$work"
```
