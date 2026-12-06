import { urlAlphabet } from "nanoid";

export function handle() {
  return Response.json({ alphabetLength: urlAlphabet.length });
}
