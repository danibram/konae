FROM oven/bun:1.3.11 AS bun
FROM node:26.0.0-bookworm AS client
COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun
WORKDIR /src
COPY package.json bun.lock ./
RUN bun install --frozen-lockfile && python3 -c 'import sqlite3' && command -v setpriv
ARG HONO_VERSION=4.13.13
RUN mkdir /fixture-cache && cd /fixture-cache && npm install --no-audit --no-fund --save-exact "hono@$HONO_VERSION"
COPY scripts ./scripts
COPY src ./src
COPY kernel-rs/Cargo.toml ./kernel-rs/
COPY kernel-rs/kernel/src ./kernel-rs/kernel/src
COPY kernel-rs/konae/src/project-templates.json ./kernel-rs/konae/src/
COPY --from=fixture . /fixture/
RUN python3 - <<'PY'
from pathlib import Path
path = Path("/fixture/run.py")
text = path.read_text()
install = 'subprocess.run(["npm", "install", "--no-audit", "--no-fund"], cwd=app, check=True)'
assert text.count(install) == 1
path.write_text(text.replace(install, 'shutil.copytree("/fixture-cache/node_modules/hono", app / "node_modules/hono")'))
PY
COPY spikes/functions-performance/concurrency/*.py spikes/functions-performance/concurrency/*.mjs ./spikes/functions-performance/concurrency/
ENV HOME=/tmp
RUN install -d -o 10001 -g 10001 -m 700 /results
ENTRYPOINT ["setpriv", "--reuid=10001", "--regid=10001", "--clear-groups", "--bounding-set=-all,+setuid,+setgid,+kill", "--inh-caps=+setuid,+setgid,+kill", "--ambient-caps=+setuid,+setgid,+kill", "--", "python3", "spikes/functions-performance/concurrency/run.py", "--linux-workers", "--fixture", "/fixture", "--kernel", "/bench/base", "--runner", "/bench/konae-functions-runner-wasm", "--preparer", "/bench/konae-functions-prepare"]

FROM node:22-bookworm-slim AS tools
WORKDIR /tools
RUN npm install --no-audit --no-fund --save-exact \
    @bytecodealliance/componentize-js@0.21.0 @bytecodealliance/jco@1.42.0 \
    @bytecodealliance/wizer@10.0.0 esbuild@0.25.12 es-module-lexer@1.7.0 web-streams-polyfill@4.5.1

FROM rust:1.95-bookworm AS rust
COPY --from=tools /tools /tools
WORKDIR /src
COPY kernel-rs ./kernel-rs
ENV KONAE_STARLING_TOOLS=/tools CARGO_BUILD_JOBS=6

FROM node:26.0.0-bookworm AS next
ENV NEXT_TELEMETRY_DISABLED=1
WORKDIR /next
COPY --from=fixture next/ ./
COPY --from=fixture records.mjs ./
RUN npm ci --no-audit --no-fund && npm run build

FROM grafana/k6@sha256:3d8e5c7f1d53ec59408c2ffbd9943602a0985ffcbd4a2430ec00f3ffca89796e AS k6
FROM client AS k6-client
COPY --from=k6 /usr/bin/k6 /probe/k6
COPY --from=next /next /next
COPY spikes/functions-performance/concurrency/k6/benchmark.py spikes/functions-performance/concurrency/k6/load.js /probe/
ENV NEXT_TELEMETRY_DISABLED=1
ENTRYPOINT ["setpriv", "--reuid=10001", "--regid=10001", "--clear-groups", "--bounding-set=-all,+setuid,+setgid,+kill", "--inh-caps=+setuid,+setgid,+kill", "--ambient-caps=+setuid,+setgid,+kill", "--", "python3", "-Bu", "/probe/benchmark.py"]

FROM rust AS current
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/target <<'BUILD'
set -eu
export CARGO_TARGET_DIR=/target
cargo build --locked --release --manifest-path kernel-rs/Cargo.toml -p kernel --bin kernel
kernel-rs/functions-runner-wasm/linux-cargo.sh build --locked --release
cargo build --locked --release --manifest-path kernel-rs/functions-prepare/Cargo.toml
mkdir /bench
cp /target/release/kernel /target/release/konae-functions-runner-wasm /target/release/konae-functions-prepare /bench/
BUILD

FROM k6-client AS k6-benchmark
COPY --from=current /bench/ /bench/

FROM current AS tracing
COPY spikes/functions-performance/concurrency/k6/worker/trace.patch /tmp/trace.patch
COPY spikes/functions-performance/concurrency/k6/worker/trace.rs kernel-rs/functions-runner-wasm/src/
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/target <<'BUILD'
set -eu
git apply /tmp/trace.patch
export CARGO_TARGET_DIR=/target
kernel-rs/functions-runner-wasm/linux-cargo.sh build --locked --release
cp /target/release/konae-functions-runner-wasm /bench/
BUILD

FROM k6-client AS k6-trace
COPY --from=tracing /bench/ /bench/

FROM current AS entry
COPY spikes/functions-performance/concurrency/k6/entry/entry.patch /tmp/entry.patch
COPY spikes/functions-performance/concurrency/k6/entry/entry.rs kernel-rs/functions-runner-wasm/src/
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/target <<'BUILD'
set -eu
git apply /tmp/entry.patch
export CARGO_TARGET_DIR=/target
kernel-rs/functions-runner-wasm/linux-cargo.sh build --locked --release
cargo build --locked --release --manifest-path kernel-rs/functions-prepare/Cargo.toml
cp /target/release/konae-functions-runner-wasm /target/release/konae-functions-prepare /bench/
BUILD

FROM k6-client AS k6-entry
COPY --from=entry /bench/ /bench/

FROM current AS reply
COPY spikes/functions-performance/concurrency/k6/reply/reply.patch /tmp/reply.patch
COPY spikes/functions-performance/concurrency/k6/entry/entry.rs kernel-rs/functions-runner-wasm/src/
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/target <<'BUILD'
set -eu
git apply /tmp/reply.patch
export CARGO_TARGET_DIR=/target
kernel-rs/functions-runner-wasm/linux-cargo.sh build --locked --release
cargo build --locked --release --manifest-path kernel-rs/functions-prepare/Cargo.toml
cp /target/release/konae-functions-runner-wasm /target/release/konae-functions-prepare /bench/
BUILD

FROM k6-client AS k6-reply
COPY --from=reply /bench/ /bench/

FROM current AS rotating
COPY spikes/functions-performance/concurrency/k6/rotate.patch /tmp/rotate.patch
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/target <<'BUILD'
set -eu
git apply /tmp/rotate.patch
CARGO_TARGET_DIR=/target cargo build --locked --release --manifest-path kernel-rs/Cargo.toml -p kernel --bin kernel
cp /target/release/kernel /bench/candidate
BUILD

FROM k6-client AS k6-sharing
COPY --from=rotating /bench/ /bench/

FROM rust AS build
COPY spikes/functions-performance/concurrency/*.patch /patches/
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/target <<'BUILD'
set -eu
export CARGO_TARGET_DIR=/target
mkdir /bench
patch -R -p1 < /patches/fair.patch
cp kernel-rs/kernel/src/functions/runtime.rs /tmp/base.rs
for name in base grace recent busy fair; do
  cp /tmp/base.rs kernel-rs/kernel/src/functions/runtime.rs
  if [ "$name" != base ]; then patch -p1 < "/patches/$name.patch"; fi
  cargo build --locked --release --manifest-path kernel-rs/Cargo.toml -p kernel --bin kernel
  cp /target/release/kernel /bench/$name
done
kernel-rs/functions-runner-wasm/linux-cargo.sh build --locked --release
cargo build --locked --release --manifest-path kernel-rs/functions-prepare/Cargo.toml
cp /target/release/konae-functions-runner-wasm /target/release/konae-functions-prepare /bench/
BUILD

FROM client AS benchmark
COPY --from=build /bench/ /bench/
