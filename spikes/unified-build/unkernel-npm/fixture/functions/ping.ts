export function handle(request: Request): Response {
  return Response.json({ message: 'pong', path: new URL(request.url).pathname });
}
