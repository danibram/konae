import { message } from "../src/message";

export function handle(request: Request) {
  return Response.json({ message, path: new URL(request.url).pathname });
}
