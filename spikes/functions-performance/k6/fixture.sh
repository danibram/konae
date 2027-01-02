#!/usr/bin/env bash
set -euo pipefail

out=${1:?Pass a new directory for the exported benchmark app}
source_dir=$(mktemp -d)
trap 'rm -rf "$source_dir"' EXIT
bun scripts/konae.ts init --dir "$source_dir" --name "Functions bench"
cp -R "$(dirname "$0")/app/." "$source_dir/app"
bun -e '
const file = process.argv[1]
const settings = await Bun.file(file).json()
settings.id = "app_fnbench"
settings.slug = "fnbench"
settings.visibility = "public"
settings.signupPolicy = { mode: "open", allowlist: [] }
settings.modules = {
  ...settings.modules,
  auth: { ...settings.modules?.auth, on: true, signupPolicy: settings.signupPolicy },
  actions: { on: true },
  functions: { on: true },
}
await Bun.write(file, JSON.stringify(settings, null, 2))
' "$source_dir/konae.json"
bun scripts/konae.ts export --dir "$source_dir" --out "$out"
