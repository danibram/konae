import type { FunctionContext } from "konae:functions";

export async function handle(request: Request, ctx: FunctionContext<"scan-document">) {
  const { id } = await request.json();
  if (typeof id !== "string") return Response.json({ error: "Provide a file ID." }, { status: 400 });

  const source = await ctx.files.open(id);
  if (!source) return new Response(null, { status: 404 });
  await source.body.cancel();

  const text = await ctx.ocr.scan(id, { language: "spa" });
  if (!text?.trim()) return new Response(null, { status: 204 });
  if (new TextEncoder().encode(text).length > 100_000) return Response.json({ error: "The extracted text exceeds 100 KB." }, { status: 422 });

  const name = `${source.id}.md`;
  const folder = source.folder ?? "documents";
  const file = await ctx.files.save(name, text, { type: "text/markdown", folder, idempotencyKey: `ocr-${source.id}` });
  const path = `${folder}/${name}`;
  await ctx.actions.call("notes.save", { path, fileId: file.id, body: text, sourceFileId: source.id });
  return Response.json({ path, fileId: file.id });
}
