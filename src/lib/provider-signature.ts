import { encodeBase64, encodeHex, signHmac } from "./bytes";
import type { RouteSignature } from "../kernel/route-declaration";

const encoder = new TextEncoder();

export function svixKey(secret: string): Uint8Array<ArrayBuffer> {
  const decoded = atob(secret.replace(/^whsec_/, ""));
  return Uint8Array.from(decoded, (character) => character.charCodeAt(0));
}

export async function signDelivery(
  signature: RouteSignature,
  secret: string,
  body: string,
  options: { t?: number; id?: string } = {},
): Promise<Record<string, string>> {
  const t = options.t ?? Math.floor(Date.now() / 1000);
  if (signature.scheme === "hmac-body") {
    const mac = await signHmac(signature.algorithm === "sha1" ? "SHA-1" : "SHA-256", encoder.encode(secret), body);
    return { [signature.header]: `${signature.prefix ?? ""}${signature.encoding === "base64" ? encodeBase64(mac) : encodeHex(mac)}` };
  }
  if (signature.scheme === "timestamped") {
    const mac = await signHmac("SHA-256", encoder.encode(secret), `${t}.${body}`);
    return { [signature.header]: `${signature.prefix}${t},${signature.tag}${encodeHex(mac)}` };
  }
  if (signature.scheme === "svix") {
    const id = options.id ?? `msg_${crypto.randomUUID().replaceAll("-", "")}`;
    const mac = await signHmac("SHA-256", svixKey(secret), `${id}.${t}.${body}`);
    return { "svix-id": id, "svix-timestamp": String(t), "svix-signature": `v1,${encodeBase64(mac)}` };
  }
  throw new Error("A route in Konae's own scheme is signed with signRoute.");
}
