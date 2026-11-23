type OrderInput = { id: number; quantity: number };
type Order = OrderInput;
type Mutation = { changes: number; lastInsertId: number | null };
type OrderContext = {
  actions: {
    call(name: "orders.create" | "orders.update", input: OrderInput): Promise<Mutation>;
    call(name: "orders.read", input: Record<string, never>): Promise<Order[]>;
  };
};

export async function handle(request: Request, context: OrderContext): Promise<Response> {
  if (request.method === "POST") {
    let input: OrderInput;
    try {
      input = await request.json();
      if (Object.keys(input).length !== 2 ||
          ![input.id, input.quantity].every(value => Number.isInteger(value) && value >= 1 && value <= 1000)) {
        throw new Error("invalid input");
      }
    } catch {
      return Response.json({ error: "invalid_input" }, { status: 400 });
    }
    const path = new URL(request.url).pathname;
    await context.actions.call(path.endsWith("/create") ? "orders.create" : "orders.update", input);
    if (path.endsWith("/spin")) {
      while (true) {}
    }
  }
  return Response.json(await context.actions.call("orders.read", {}));
}
