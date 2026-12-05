import { countBytes } from "./count.js";
export async function handle(request, ctx) {
  const version = new URL(request.url).searchParams.get("versionId");
  const bytes = await countBytes(request.body);
  await ctx.actions.call("receipts.record", { version, bytes });
  return new Response(null, { status: 204 });
}
