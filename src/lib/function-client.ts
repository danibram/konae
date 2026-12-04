import type { FunctionsManifest } from "../kernel/functions";

export const FUNCTION_CLIENT_TYPES_FILE = "function-client.d.ts";

export function renderFunctionClientRuntime(runtime: string, manifest: FunctionsManifest | undefined): string {
  const clients = Object.fromEntries(Object.entries(manifest?.functions ?? {}).flatMap(([name, fn]) => {
    if (!fn.client) return [];
    const { method = fn.methods[0], input, responses } = fn.client;
    return [[name, { mount: fn.mount, method, input, responses }]];
  }));
  if (Object.keys(clients).length === 0) return runtime;
  const marker = "/* konae:function-clients */ {}";
  if (!runtime.includes(marker)) throw Error("The runtime SDK must support Function clients. Refresh the app builder.");
  return runtime.replace(marker, () => JSON.stringify(clients));
}

export function renderFunctionClientTypes(manifest: FunctionsManifest | undefined): string {
  const fieldsType = (fields: Record<string, string>) => Object.keys(fields).length
    ? `{ ${Object.entries(fields).map(([field, type]) => `${JSON.stringify(field)}: ${type}`).join("; ")} }`
    : "Record<string, never>";
  const signatures = Object.entries(manifest?.functions ?? {}).flatMap(([name, fn]) => {
    if (!fn.client) return [];
    const input = fieldsType(fn.client.input);
    const options = (fn.client.method ?? fn.methods[0]) === "POST"
      ? fn.actions.length > 0 ? ", options: { idempotencyKey: string }" : ", options?: { idempotencyKey?: string }"
      : "";
    const result = Object.entries(fn.client.responses).map(([status, fields]) =>
      fields === null ? `{ status: ${status} }` : `{ status: ${status}; data: ${fieldsType(fields)} }`).join(" | ");
    return [`  ${JSON.stringify(name)}: { args: [input: ${input}${options}]; result: ${result} };`];
  });
  const call = signatures.length
    ? 'call<Name extends keyof FunctionCalls>(name: Name, ...args: FunctionCalls[Name]["args"]): Promise<FunctionCalls[Name]["result"]>;'
    : "call(name: never): Promise<never>;";
  return [
    "// Generated from functions.json. The Function client validates each result before returning it.",
    'import "./actions";',
    "",
    "interface FunctionCalls {",
    ...signatures,
    "}",
    "",
    'declare module "./actions" {',
    "  interface KonaeMiniapp {",
    `    functions: { ${call} };`,
    "  }",
    "}",
    "",
  ].join("\n");
}
