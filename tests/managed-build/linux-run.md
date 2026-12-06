# Linux ARM64 para CI-4 y CI-7

En el Mac, Docker Desktop compila el Kernel del checkout. Una VM de Fedora CoreOS ejecuta las pruebas que necesitan systemd, bubblewrap y cgroup v2. Los scripts usan la imagen de Rust por digest y extraen el preparador y el runner Wasm de la imagen ARM64 de Konae 0.14.4. Comprueban ambos ejecutables con SHA-256.

## Compilar y llamar al handler

Desde la raíz del checkout, con Docker Desktop arrancado, Bun, npm y jq:

```sh
export DOCKER_CONTEXT=desktop-linux
work=$(mktemp -d)
share="$work/share"
tests/managed-build/linux-tools.sh "$share" kernel
cp -R tests/managed-build/fixture "$work/app"
npm ci --prefix "$work/app/app" --ignore-scripts --no-audit --no-fund
bun scripts/konae.ts build --dir "$work/app"
jq '.signupPolicy //= {"mode":"open","allowlist":[]} | .signInMethods //= ["password"] | .kernel //= "0.14.4"' \
  "$work/app/konae.json" > "$work/app/konae.local"
mv "$work/app/konae.local" "$work/app/konae.json"
tests/managed-build/linux-handler.sh "$share" "$work/app"
```

La instalación desechable abre la carpeta con los bytes de `dist/` y `server/`. La sonda comprueba la página, el JSON de `GET /api/hello`, el 401 anónimo y el 200 con cuenta de prueba de `GET /api/member`, el proceso Wasm y el SHA-256 del ESM instalado. Docker asigna un puerto de loopback y el script recoge el contenedor al terminar.

Para probar por MCP la publicación y el traslado de CI-6, ejecuta `tests/managed-build/linux-release-test.sh "$share"`. Este comando compila el ejecutable de propietario desde el checkout, instala las dependencias Linux con el lock y ejecuta la suite de CI-6 con Bun 1.3.11. La suite registra un resultado sintético en el almacén, abre su revisión por MCP y llama por HTTP a la Function antes y después de importar la carpeta.

## Probar los controles en Fedora

La VM de prueba usa 3 vCPU, 6144 MiB de RAM y un disco de 18 GiB. La imagen comprimida local de Fedora CoreOS 44.20261023.3.1 tiene SHA-256 `39437399f49167d72ecbec6930247c4c0bb06e7d569c0519baa56bea85168376`. En este Mac, Podman 6.2.0 y libkrun admiten una máquina encendida por proveedor. Usa la VM dedicada existente si está disponible.

Para crearla en una sesión nueva, asigna a `share` el directorio de binarios del paso anterior y ejecuta:

```sh
machine=konae-ci47-lab
image_dir="$HOME/.local/share/containers/podman/machine/libkrun/cache"
image="$image_dir/1ac89cc43ef5e6355f6a71efa44a45d16c3a942c9fc7265005f35890a6865bde.raw.zst"
printf '%s  %s\n' 39437399f49167d72ecbec6930247c4c0bb06e7d569c0519baa56bea85168376 "$image" | shasum -a 256 -c -
cp tests/managed-build/linux-controls.sh tests/managed-build/linux-installation.sh "$share/"
podman machine init --cpus 3 --memory 6144 --disk-size 18 --image "$image" \
  --volume "$share:/mnt/ci47:ro" "$machine"
launchctl submit -l local.konae-ci47.lab -o "$work/vm.log" -e "$work/vm.err" -- \
  /bin/sh -c 'export PATH=/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin
    podman machine start "$1" </dev/null && exec podman machine ssh "$1" sleep infinity' sh "$machine"
```

Espera a que `podman machine ssh "$machine" uptime` responda. launchd mantiene el hipervisor en marcha cuando termina el turno de BB. Para apagar la VM al terminar las pruebas, retira primero el trabajo con `launchctl remove local.konae-ci47.lab` y ejecuta `podman machine stop "$machine"`. libkrun también presentó virtiofs con la opción `rw` pese a la petición `:ro`. Comprueba y aplica el montaje dentro de la VM antes de probar.

```sh
podman machine ssh "$machine" 'sudo mount -o remount,ro /var/mnt/ci47 && findmnt -no VFS-OPTIONS -M /var/mnt/ci47'
podman machine ssh "$machine" '
  unit=konae-ci47-check-$(date +%s)
  sudo systemd-run --wait --collect --unit="$unit" -p Delegate=yes -p PrivateMounts=yes \
    -p PrivateTmp=yes -p RuntimeMaxSec=45 /usr/bin/bash /mnt/ci47/linux-controls.sh
  result=$?
  sudo journalctl -u "$unit" -o cat --no-pager
  exit "$result"
'
```

Dos UID escriben marcadores en volúmenes privados de 2 GiB. La prueba comprueba los límites de CPU, memoria y tareas de ambos cgroups. Usa otro tmpfs de 1 MiB para observar ENOSPC. Cancela A con un hijo vivo, lee `populated 0` en A y espera el marcador final de B.

## Arrancar la instalación para el editor

Compila el ejecutable de propietario en perfil debug con `tests/managed-build/linux-tools.sh "$share" konae`. Dentro de la VM, ejecuta lo siguiente como `core`. El worker de CI-4 debe usar el mismo directorio de datos.

```sh
umask 077
data=$(mktemp -d "$HOME/ci47-owner.XXXXXX")
sudo systemd-run --unit=konae-ci47-owner --uid=core \
  /usr/bin/sh /mnt/ci47/linux-installation.sh konae "$data" 8899
curl -fsS http://127.0.0.1:8899/_konae/health
```

El editor de CI-7 usa `KONAE_MANAGED_KERNEL_URL=http://127.0.0.1:8899` en el Mac. Reenvía ese puerto por SSH al loopback de la VM. El lanzador habilita los builds gestionados y el alta sintética con `local-development-key`. El MCP informa de la disponibilidad del worker en `session_inspect`. El launcher nativo emplea el modo de desarrollo de Functions en loopback. La prueba Docker anterior usa la identidad de producción del runner.

Para abrir el túnel de la VM desde una terminal del Mac:

```sh
port=$(podman machine inspect "$machine" --format '{{.SSHConfig.Port}}')
key=$(podman machine inspect "$machine" --format '{{.SSHConfig.IdentityPath}}')
host_key=$(podman machine ssh "$machine" 'cat /etc/ssh/ssh_host_ed25519_key.pub')
printf '[127.0.0.1]:%s %s\n' "$port" "$host_key" > "$work/known_hosts"
ssh -N -T -p "$port" -i "$key" -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
  -o UserKnownHostsFile="$work/known_hosts" -o ExitOnForwardFailure=yes \
  -L 127.0.0.1:8899:127.0.0.1:8899 core@127.0.0.1
```

En otra sesión de la VM, con `data` apuntando al directorio de la instalación anterior, arranca el worker cuando el CLI ARM64 y su caché verificada estén en el montaje. El CLI debe admitir `build-profile --json --verify-toolchain`.

```sh
umask 077
scratch=$(mktemp -d "$HOME/ci47-worker.XXXXXX")
sudo install -m 755 /mnt/ci47/konae /usr/local/bin/konae-ci47-worker
sudo install -m 755 /mnt/ci47/build-cli /usr/local/bin/konae-ci47-build-cli
sudo restorecon /usr/local/bin/konae-ci47-worker /usr/local/bin/konae-ci47-build-cli
sudo systemd-run --unit=konae-ci47-worker --uid=core \
  -p 'Delegate=cpu memory pids' -p PrivateMounts=yes \
  -p AmbientCapabilities=CAP_SYS_ADMIN -p NoNewPrivileges=yes \
  -E KONAE_MANAGED_BUILDS=1 -E "KONAE_DATA_DIR=$data" \
  -E KONAE_BUILD_CLI=/usr/local/bin/konae-ci47-build-cli -E KONAE_BUILD_TOOLCHAIN_DIR=/mnt/ci47/worker-cache \
  -E "KONAE_BUILD_WORK_DIR=$scratch" /usr/local/bin/konae-ci47-worker build-worker
sudo journalctl -u konae-ci47-worker -o cat --no-pager
```
