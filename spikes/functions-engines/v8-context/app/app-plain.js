let calls = 0;
export async function handle(request, context) {
  calls++;
  if (request.url.endsWith('/state')) return Response.json({ calls });
  return Response.json(await context.actions.call('public.read', {}));
}
