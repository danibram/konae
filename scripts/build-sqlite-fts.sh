#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
source_dir=$(mktemp -d)
trap 'rm -rf "$source_dir"' EXIT
revision=8088a6829d929338b861c7179275b1bc222725d9
curl -fsSL "https://codeload.github.com/sql-js/sql.js/tar.gz/$revision" |
  tar -xz --strip-components=1 -C "$source_dir"
sed 's/-DSQLITE_ENABLE_FTS3_PARENTHESIS/-DSQLITE_ENABLE_FTS3_PARENTHESIS -DSQLITE_ENABLE_FTS5/' \
  "$source_dir/Makefile" > "$source_dir/Makefile.fts"
if command -v emcc >/dev/null; then
  if ! command -v sha3sum >/dev/null; then
    cat > "$source_dir/sha3sum" <<'PYTHON'
#!/usr/bin/env python3
import hashlib
import pathlib
import sys

for line in pathlib.Path(sys.argv[-1]).read_text().splitlines():
    digest, filename = line.split(maxsplit=1)
    if hashlib.sha3_256(pathlib.Path(filename).read_bytes()).hexdigest() != digest:
        sys.exit(f"SHA3-256 checksum mismatch: {filename}")
PYTHON
    chmod +x "$source_dir/sha3sum"
    export PATH="$source_dir:$PATH"
  fi
  make -C "$source_dir" -f Makefile.fts dist/sql-wasm-browser.js
else
  docker run --rm -v "$source_dir:/src" -w /src emscripten/emsdk:4.0.8 \
    make -f Makefile.fts dist/sql-wasm-browser.js
fi
loader="$root/src/runtime/sqlite/sql-wasm.mjs"
{ printf 'let module;\n'; cat "$source_dir/dist/sql-wasm-browser.js"; } > "$loader"
printf '\nexport default initSqlJs;\n' >> "$loader"
cp "$source_dir/dist/sql-wasm-browser.wasm" "$root/src/runtime/sqlite/sql-wasm.wasm"
cp "$source_dir/LICENSE" "$root/src/runtime/sqlite/"
