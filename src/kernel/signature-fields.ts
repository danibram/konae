const SIGNATURE_HEADER = /^[A-Za-z0-9-]{1,64}$/;
const UNSIGNABLE_HEADERS = new Set(["authorization", "cookie", "host", "content-type", "content-length"]);
const SECRET_NAME = /^[a-z][a-z0-9_]{0,63}$/;

export function isSignatureHeader(value: unknown): value is string {
  return typeof value === "string" && SIGNATURE_HEADER.test(value) && !UNSIGNABLE_HEADERS.has(value.toLowerCase());
}

export function isSecretName(value: unknown): value is string {
  return typeof value === "string" && SECRET_NAME.test(value);
}
