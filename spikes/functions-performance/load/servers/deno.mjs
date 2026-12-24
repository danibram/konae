import { DatabaseSync } from "node:sqlite";
import { createApi } from "./api.mjs";
Deno.serve({ hostname: "127.0.0.1", port: Number(Deno.env.get("PORT")) },
  createApi((path) => new DatabaseSync(path), Deno.env.get("BENCH_DATA")));
