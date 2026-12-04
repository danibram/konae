import type { FunctionContext } from "konae:functions";

export async function handle(_request: Request, ctx: FunctionContext<"clear-notes">) {
  await ctx.actions.call("notes.clear");
  await ctx.actions.call("notes.reset.mark");
  return new Response(null, { status: 204 });
}
