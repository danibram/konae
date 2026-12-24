// The handlers that every server under test runs. A server supplies `env.actions.call`.
import { Hono } from "hono";
import { TrieRouter } from "hono/router/trie-router";

const create = () => new Hono({ router: new TrieRouter() });

export function records(scope) {
  const path = `/api/records/${scope}`;
  const app = create();
  app.get(path, async (c) => c.json(await c.env.actions.call(`${scope}.read`, {})));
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

export function tasks() {
  const app = create();
  app.get("/api/hello", (c) => c.json({ message: "Hello" }));
  app.get("/api/wide", async (c) => c.json(await c.env.actions.call("public.wide", {})));
  app.get("/api/steps", async (c) => {
    const actions = c.env.actions;
    const rows = await actions.call("public.read", {});
    const [{ total }] = await actions.call("public.count", {});
    const [last] = await actions.call("public.last", {});
    return c.json({ first: rows[0].id, last: last.id, total });
  });
  app.get("/api/compute", (c) => {
    let state = 2166136261;
    const values = [];
    for (let i = 0; i < 2000; i++) {
      state = Math.imul(state ^ i, 16777619) >>> 0;
      values.push(state);
    }
    values.sort((a, b) => a - b);
    return c.json({ median: values[1000], sum: values.reduce((total, value) => (total + value) % 1000003, 0) });
  });
  app.post("/api/order", async (c) => {
    const { currency, lines } = await c.req.json();
    if (!Array.isArray(lines) || lines.length > 200) return c.json({ error: "invalid_input" }, 400);
    const groups = new Map();
    for (const { sku, quantity, cents } of lines) {
      if (typeof sku !== "string" || !Number.isInteger(quantity) || !Number.isInteger(cents)) return c.json({ error: "invalid_line" }, 400);
      const family = sku.slice(0, 3);
      const group = groups.get(family) ?? { family, quantity: 0, cents: 0 };
      group.quantity += quantity;
      group.cents += quantity * cents;
      groups.set(family, group);
    }
    const families = [...groups.values()].sort((a, b) => b.cents - a.cents);
    return c.json({ currency, families, cents: families.reduce((total, group) => total + group.cents, 0) });
  });
  return (request, context) => app.fetch(request, context);
}
