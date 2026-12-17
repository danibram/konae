let seen = false;
export async function handle(request, context) {
  if (seen) throw new Error("state from a previous request");
  seen = true;
  const rows = await context.actions.call("public.read", {});
  const byId = new Map(rows.map(row => [row.id, row.value]));
  let hash = 0;
  for (const { id } of rows) {
    const s = byId.get(id);
    for (let i = 0; i < s.length; i++) {
      hash = (Math.imul(hash, 31) + s.charCodeAt(i)) | 0;
    }
  }
  if (hash !== -2089809004) throw new Error("row hash changed");
  return Response.json(rows);
}
