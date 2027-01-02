export async function handle(request, context) {
  const path = new URL(request.url).pathname;
  const data = path.endsWith("/data");
  const member = path.startsWith("/api/me/");
  if (request.method === "POST") {
    const input = await request.json();
    if (data) {
      await context.actions.call(member ? "member.write" : "public.write", { id: input.id, value: input.value });
      return Response.json({ ok: true, id: input.id });
    }
    return Response.json({ ok: true, length: input.value.length });
  }
  if (data) {
    const rows = await context.actions.call(member ? "member.read" : "public.read", {});
    return Response.json({ ok: true, rows });
  }
  return Response.json({ ok: true });
}
