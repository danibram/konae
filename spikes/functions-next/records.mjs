import { Hono } from "hono";
import { TrieRouter } from "hono/router/trie-router";

export function records(scope) {
  const path = `/api/records/${scope}`;
  const app = new Hono({ router: new TrieRouter() });
  app.get(path, async (c) => {
    return c.json(await c.env.actions.call(`${scope}.read`, {}));
  });
  app.post(path, async (c) => {
    const { id, value } = await c.req.json();
    if (typeof id !== "string" || id.length !== 36 || typeof value !== "string" || value.length > 256) {
      return c.json({ error: "invalid_input" }, 400);
    }
    await c.env.actions.call(`${scope}.write`, { id, value });
    return c.json({ id }, 201);
  });
  return (request, context) => app.fetch(request, context);
}
