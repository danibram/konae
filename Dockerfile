FROM oven/bun:1.3.11

WORKDIR /app
RUN chown bun:bun /app
USER bun
COPY --chown=bun:bun package.json bun.lock ./
RUN bun install --frozen-lockfile
COPY --chown=bun:bun index.html vite.config.ts tsconfig.json tsconfig.app.json tsconfig.node.json ./
COPY --chown=bun:bun scripts ./scripts
COPY --chown=bun:bun public ./public
COPY --chown=bun:bun src ./src
COPY --chown=bun:bun docs/documents.md docs/file-intake.md docs/ftps.md docs/mcp-app-tools.md ./docs/
COPY --chown=bun:bun docs/guides/schema-transformations.md ./docs/guides/
COPY --chown=bun:bun kernel-rs/kernel/src/modules.json kernel-rs/kernel/src/refusal-codes.json kernel-rs/kernel/src/signature-presets.json kernel-rs/kernel/src/module-cases.json kernel-rs/kernel/src/function-operations.json kernel-rs/kernel/src/module-release-order.json ./kernel-rs/kernel/src/
COPY --chown=bun:bun kernel-rs/kernel/src/app_data/search ./kernel-rs/kernel/src/app_data/search

EXPOSE 4173
CMD ["bun", "run", "dev", "--", "--host", "0.0.0.0"]
