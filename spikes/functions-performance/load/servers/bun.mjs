import { Database } from "bun:sqlite";
import { createApi } from "./api.mjs";
Bun.serve({ hostname: "127.0.0.1", port: Number(process.env.PORT),
  fetch: createApi((path) => new Database(path), process.env.BENCH_DATA) });
