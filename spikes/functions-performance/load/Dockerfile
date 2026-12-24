# syntax=docker/dockerfile:1
# Everything the load test needs except Konae's own binaries, which run.sh mounts at /bench.
FROM oven/bun:1.3.11-slim AS cli
FROM oven/bun:1.5.0-slim AS bun
FROM denoland/deno:bin AS deno
FROM grafana/k6:2.4.0 AS k6

FROM node:26-bookworm-slim AS node
RUN apt-get update && apt-get install -y --no-install-recommends python3 util-linux ca-certificates procps && rm -rf /var/lib/apt/lists/*

FROM node AS next
WORKDIR /next
COPY spikes/functions-performance/load/next/package.json ./
RUN npm install --no-audit --no-fund
COPY spikes/functions-performance/load/next/ ./
COPY spikes/functions-performance/load/app/handlers.mjs spikes/functions-performance/load/servers/api.mjs ./
RUN NEXT_TELEMETRY_DISABLED=1 npm run build

FROM node AS servers
WORKDIR /servers
COPY spikes/functions-performance/load/servers/package.json ./
RUN npm install --no-audit --no-fund
COPY spikes/functions-performance/load/servers/ spikes/functions-performance/load/app/handlers.mjs ./
RUN node_modules/.bin/esbuild workerd.mjs --bundle --format=esm --target=esnext --outfile=workerd.bundle.mjs

FROM node AS fixture
COPY --from=cli /usr/local/bin/bun /usr/local/bin/bun
WORKDIR /src
COPY package.json bun.lock ./
RUN bun install --frozen-lockfile --ignore-scripts
COPY scripts ./scripts
COPY src ./src
COPY kernel-rs/Cargo.toml ./kernel-rs/
COPY kernel-rs/kernel/src ./kernel-rs/kernel/src
COPY kernel-rs/konae/src/project-templates.json ./kernel-rs/konae/src/
COPY kernel-rs/functions-guest ./kernel-rs/functions-guest
COPY --from=servers /servers/node_modules/hono /hono
COPY spikes/functions-performance/load/fixture.py ./load/
COPY spikes/functions-performance/load/app ./load/app
RUN python3 load/fixture.py /src /fixture 6 /hono

FROM node
COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun
COPY --from=deno /deno /usr/local/bin/deno
COPY --from=k6 /usr/bin/k6 /usr/bin/k6
COPY --from=next /next /next
COPY --from=servers /servers /servers
COPY --from=fixture /fixture /fixture
ENTRYPOINT ["python3", "-Bu", "/bench-src/bench.py"]
