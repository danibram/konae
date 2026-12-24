import { DatabaseSync } from "node:sqlite";
import { serve } from "@hono/node-server";
import { createApi } from "./api.mjs";
serve({ fetch: createApi((path) => new DatabaseSync(path), process.env.BENCH_DATA), hostname: "127.0.0.1", port: Number(process.env.PORT) });
