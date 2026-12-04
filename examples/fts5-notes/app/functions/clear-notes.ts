import type { FunctionContext } from "konae:functions";

export async function handle(_request: Request, ctx: FunctionContext<"clear-notes">) {
  await ctx.actions.call("notes.clear");
  return new Response(null, { status: 204 });
}
