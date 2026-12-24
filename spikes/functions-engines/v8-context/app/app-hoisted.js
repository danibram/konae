const { Hono, TrieRouter } = globalThis.__shared;
let calls = 0;
const app = new Hono({ router: new TrieRouter() });
app.get('/api/records/public', async (c) => c.json(await c.env.actions.call('public.read', {})));
app.post('/api/records/public', async (c) => c.json({ id: (await c.req.json()).id }, 201));
export function handle(request, context) {
  calls++;
  if (request.url.endsWith('/state')) return Response.json({ calls });
  if (request.url.endsWith('/hello')) return Response.json({ message: 'Hello' });
  return app.fetch(request, context);
}
