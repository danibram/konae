import { DatabaseSync } from "node:sqlite";
import { createApi } from "../../../api.mjs";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";
let api;
const handle = (request) => (api ??= createApi((path) => new DatabaseSync(path), process.env.BENCH_DATA))(request);
export const GET = handle;
export const POST = handle;
