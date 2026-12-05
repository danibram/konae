import { countBytes } from "./count.js";
export async function handle(request) {
  return Response.json({ bytes: await countBytes(request.body) });
}
