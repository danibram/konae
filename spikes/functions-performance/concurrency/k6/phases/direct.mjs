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
  return async (request, context) => {
    if (request.method === "GET" && new URL(request.url).pathname === path) {
      return Response.json(await context.actions.call(scope + ".read", {}));
    }
    return app.fetch(request, context);
  };
}

export function ingress(scope) {
  const app = new Hono({ router: new TrieRouter() });
  app.post(`/api/ingress/${scope}`, async (c) => {
    const bytes = await c.req.arrayBuffer();
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    const sha256 = Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
    return c.json({ size: bytes.byteLength, sha256 });
  });
  return (request) => app.fetch(request);
}
