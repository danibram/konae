import { compareUtf8, encodeBase64, encodeHex, signHmac } from "./bytes";

export type SignedRequest = { method: "GET" | "POST"; path: string; query?: string; body?: string };

export function canonicalQuery(query: string): string {
  const pairs = [...new URLSearchParams(query)];
  pairs.sort(([a, x], [b, y]) => compareUtf8(a, b) || compareUtf8(x, y));
  return new URLSearchParams(pairs).toString();
}

export function routeNonce(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return encodeBase64(bytes).replaceAll("+", "-").replaceAll("/", "_").replaceAll("=", "");
}

export async function signRoute(secret: string, request: SignedRequest, t = Math.floor(Date.now() / 1000), nonce = routeNonce()): Promise<string> {
  const message = `${t}\n${nonce}\n${request.method}\n${request.path}\n${canonicalQuery(request.query ?? "")}\n${request.body ?? ""}`;
  const mac = await signHmac("SHA-256", new TextEncoder().encode(secret), message);
  return `t=${t},n=${nonce},v1=${encodeHex(mac)}`;
}
