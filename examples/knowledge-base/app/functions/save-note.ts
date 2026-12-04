import type { FunctionContext } from "konae:functions";

export async function handle(request: Request, ctx: FunctionContext<"save-note">) {
  const { path, markdown, key } = await request.json();
  if (typeof path !== "string" || typeof markdown !== "string" || typeof key !== "string") {
    return Response.json({ error: "Provide a path, Markdown text and a save key." }, { status: 400 });
  }

  const segments = path.split("/");
  const name = segments.pop()!;
  const folder = segments.join("/");
  const validSegment = (part: string) => part.trim() === part && part !== "." && part !== ".." && part.length > 0;
  if (!name.endsWith(".md") || name.length > 180 || path.length > 320 || path.includes("\\")
    || ![...segments, name].every(validSegment) || new TextEncoder().encode(markdown).length > 100_000) {
    return Response.json({ error: "Use a relative .md path and at most 100 KB of text." }, { status: 400 });
  }

  const body = markdown || "\n";
  const file = await ctx.files.save(name, body, {
    type: "text/markdown", folder: folder || undefined, idempotencyKey: key,
  });
  await ctx.actions.call("notes.save", { path, fileId: file.id, body, sourceFileId: null });
  return Response.json({ path, fileId: file.id });
}
