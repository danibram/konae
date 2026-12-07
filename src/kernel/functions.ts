import { refusal } from "./refusal";
import { checksum } from "../mcp/client";
import { parse as parseEsm } from "@babel/parser";
import functionContract from "../../kernel-rs/kernel/src/function-operations.json" with { type: "json" };

const operationContract = functionContract.operations;

export const FUNCTIONS_ABI = "konae-functions/1";
type FunctionOperation = keyof typeof operationContract;
type FunctionFields = Record<string, "string" | "number" | "boolean">;
type FunctionClient = { method?: "GET" | "POST"; input: FunctionFields; responses: Record<string, FunctionFields | null> };
export type FunctionDefinition = { entry: string; mount: string; methods: ("GET" | "POST")[]; access: "authenticated" | "anonymous" | "scheduled"; actions: string[]; operations?: FunctionOperation[]; client?: FunctionClient };
type CronDefinition = { cron: string; function: string };
export type FunctionsManifest = { version: 1; functions: Record<string, FunctionDefinition>; crons?: Record<string, CronDefinition> };
export type ServerArtifact = { version: 1; abi: typeof FUNCTIONS_ABI; manifest: FunctionsManifest; bundles: Record<string, string> };
export type FunctionsContext = { files: Iterable<string>; modules?: Record<string, { on?: boolean }>; actions?: Record<string, unknown>; staticPaths?: string[] };

function functionsContract(refuse: (code: Parameters<typeof refusal>[0], message: string) => Error = (code, message) => Object.assign(new Error(message), { code }), parseBundle: typeof parseEsm, operationsByName: typeof operationContract) {
  const FUNCTIONS_ABI = "konae-functions/1";
  const refusal = refuse;
function bundleAstNode(value: unknown): value is { type: string; [key: string]: unknown } {
  return value !== null && typeof value === "object" && !Array.isArray(value) && typeof (value as { type?: unknown }).type === "string";
}
function bundleBindingHasHandle(value: unknown): boolean {
  const pending = [value];
  while (pending.length) {
    const current = pending.pop();
    if (!bundleAstNode(current)) continue;
    if (current.type === "Identifier" && current.name === "handle") return true;
    if (current.type === "RestElement") pending.push(current.argument);
    if (current.type === "AssignmentPattern") pending.push(current.left);
    if (current.type === "ArrayPattern" && Array.isArray(current.elements)) for (const element of current.elements) pending.push(element);
    if (current.type === "ObjectPattern" && Array.isArray(current.properties)) for (const property of current.properties) {
      if (bundleAstNode(property)) pending.push(property.type === "RestElement" ? property.argument : property.value);
    }
  }
  return false;
}
function bundleExportedHandle(value: unknown): boolean {
  if (!bundleAstNode(value) || value.type !== "ExportNamedDeclaration") return false;
  const declaration = value.declaration;
  if (bundleAstNode(declaration)) {
    if ((declaration.type === "FunctionDeclaration" || declaration.type === "ClassDeclaration") && bundleBindingHasHandle(declaration.id)) return true;
    if (declaration.type === "VariableDeclaration" && Array.isArray(declaration.declarations)
      && declaration.declarations.some((item) => bundleAstNode(item) && bundleBindingHasHandle(item.id))) return true;
  }
  return Array.isArray(value.specifiers) && value.specifiers.some((specifier) => {
    if (!bundleAstNode(specifier) || !bundleAstNode(specifier.exported)) return false;
    const exported = specifier.exported;
    return exported.type === "Identifier" && exported.name === "handle" || exported.type === "StringLiteral" && exported.value === "handle";
  });
}
function* astNodes(source: string, bundle: boolean) {
  let program: unknown;
  try {
    program = parseBundle(source, bundle
      ? { sourceType: "module", createImportExpressions: true }
      : { sourceType: "unambiguous", plugins: ["typescript", "jsx"], createImportExpressions: true }).program;
  } catch {
    return;
  }
  const pending = [program];
  while (pending.length) {
    const current = pending.pop();
    if (Array.isArray(current)) { for (const child of current) pending.push(child); continue; }
    if (!bundleAstNode(current)) continue;
    yield current;
    for (const child of Object.values(current)) pending.push(child);
  }
}

function validServerBundle(source: string): boolean {
  let exportsHandle = false;
  for (const node of astNodes(source, true)) {
    if (node.type === "ImportDeclaration" || node.type === "ExportAllDeclaration"
      || node.type === "ExportNamedDeclaration" && node.source !== null && node.source !== undefined
      || node.type === "ImportExpression"
      || node.type === "CallExpression" && bundleAstNode(node.callee) && node.callee.type === "Import") return false;
    exportsHandle ||= bundleExportedHandle(node);
  }
  return exportsHandle;
}

function sourceImports(source: string) {
  const builtins = new Set(["assert", "async_hooks", "buffer", "child_process", "cluster", "console", "constants", "crypto", "dgram", "diagnostics_channel", "dns", "domain", "events", "fs", "http", "http2", "https", "inspector", "module", "net", "os", "path", "perf_hooks", "process", "punycode", "querystring", "readline", "repl", "sea", "sqlite", "stream", "string_decoder", "sys", "test", "timers", "tls", "trace_events", "tty", "url", "util", "v8", "vm", "wasi", "worker_threads", "zlib"]);
  const supported = new Set(["assert", "assert/strict", "async_hooks", "buffer", "crypto", "events", "path", "path/posix", "process", "querystring", "stream", "stream/promises", "stream/web", "string_decoder", "timers", "timers/promises", "url", "util", "util/types"]);
  const hasRequire = (value: unknown) => bundleAstNode(value) && value.type === "Identifier" && value.name === "require";
  const imports = new Set<string>();
  const requires = new Set<string>();
  const ignoredDynamic = new Set<string>();
  let shadowedRequire = false;

  for (const node of astNodes(source, false)) {
    const sourceValue = bundleAstNode(node.source) ? node.source.value : undefined;
    if (typeof sourceValue === "string" && (
      node.type === "ImportExpression"
      || (node.type === "ExportNamedDeclaration" || node.type === "ExportAllDeclaration") && node.exportKind !== "type"
      || node.type === "ImportDeclaration" && node.importKind !== "type"
        && !(Array.isArray(node.specifiers) && node.specifiers.length > 0 && node.specifiers.every(item => bundleAstNode(item) && item.importKind === "type"))
    )) imports.add(sourceValue);

    if (node.type === "CallExpression" && Array.isArray(node.arguments)) {
      const first = node.arguments[0];
      if (bundleAstNode(first) && typeof first.value === "string") {
        if (hasRequire(node.callee)) requires.add(first.value);
        else if (bundleAstNode(node.callee) && node.callee.type === "Import") ignoredDynamic.add(first.value);
      }
    }
    if ((node.type === "VariableDeclarator" || node.type === "FunctionDeclaration") && hasRequire(node.id)
      || (node.type === "FunctionDeclaration" || node.type === "FunctionExpression" || node.type === "ArrowFunctionExpression")
        && Array.isArray(node.params) && node.params.some(hasRequire)) shadowedRequire = true;
  }
  const unsupported = [...imports, ...ignoredDynamic, ...(shadowedRequire ? [] : requires)]
    .filter(value => !value.endsWith("/"))
    .map(value => value.startsWith("node:") ? value.slice(5) : value)
    .filter(name => builtins.has(name.split("/")[0]) && !supported.has(name))
    .sort()[0];
  return { unsupported, specifiers: [...new Set([...imports, ...requires])].sort(byteOrder) };
}

function nodeModuleFromSource(source: string): string | undefined {
  return sourceImports(source).unsupported;
}
function validateFunctionSources(manifest: FunctionsManifest, files: Record<string, string>): void {
  const visited = new Set<string>();
  const pending = Object.values(manifest.functions).map((fn) => fn.entry).sort(byteOrder);
  while (pending.length) {
    const file = pending.shift()!;
    if (visited.has(file)) continue;
    visited.add(file);
    const source = files[file];
    if (typeof source !== "string") continue;
    const { unsupported, specifiers } = sourceImports(source);
    if (unsupported) throw refusal("function.node-module-unsupported", `Server functions cannot import the Node.js module node:${unsupported}.`);
    for (const specifier of specifiers) {
      if (!specifier.startsWith(".")) continue;
      const parts = [...file.split("/").slice(0, -1)];
      for (const part of specifier.split("/")) { if (part === "..") parts.pop(); else if (part !== ".") parts.push(part); }
      const base = parts.join("/");
      const resolved = [base, ...[".ts", ".tsx", ".js", ".jsx", ".mts", ".mjs", ".cts", ".cjs"].map((ext) => `${base}${ext}`), ...["index.ts", "index.tsx", "index.js", "index.mjs"].map((index) => `${base}/${index}`)].find((candidate) => Object.hasOwn(files, candidate));
      if (resolved) pending.push(resolved);
    }
    pending.sort(byteOrder);
  }
}
function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
function byteOrder(left: string, right: string): number {
  const encoder = new TextEncoder();
  const a = encoder.encode(left), b = encoder.encode(right);
  for (let index = 0; index < Math.min(a.length, b.length); index++) {
    if (a[index] !== b[index]) return a[index] - b[index];
  }
  return a.length - b.length;
}
function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (object(value)) return `{${Object.keys(value).sort(byteOrder).map((key) => `${JSON.stringify(key)}:${canonical(value[key])}`).join(",")}}`;
  return JSON.stringify(value);
}
function keys(value: Record<string, unknown>, allowed: string[], label: string) {
  const key = Object.keys(value).sort(byteOrder).find((key) => !allowed.includes(key));
  if (key !== undefined) throw refusal("function.key-unknown", `${label} has unknown key ${key}.`);
}
function functionPathsOverlap(a: string, b: string): boolean {
  return a === b || a.startsWith(`${b}/`) || b.startsWith(`${a}/`);
}
function isOperation(name: string): name is FunctionOperation {
  return Object.hasOwn(operationsByName, name);
}
function checkOperation(operation: string, name: string, access: FunctionDefinition["access"], methods: FunctionDefinition["methods"]): FunctionOperation {
  if (!isOperation(operation)) throw refusal("function.operation-unknown", `Function ${name} names unknown operation ${operation}.`);
  const contract = operationsByName[operation];
  const trigger = access === "scheduled" ? (contract.triggers.includes("intake") ? "intake" : "scheduled") : "http";
  if (!contract.triggers.includes(trigger)) {
    throw refusal("function.operation-trigger", `Function ${name} cannot use operation ${operation} with the ${trigger} trigger.`);
  }
  if (trigger === "http" && "authenticated" in contract && contract.authenticated && access !== "authenticated") {
    throw refusal("function.operation-access", `Function ${name} must use authenticated access for operation ${operation}.`);
  }
  if ("method" in contract && !methods.some((method) => method === contract.method)) {
    throw refusal("function.operation-method", `Function ${name} must allow ${contract.method} for operation ${operation}.`);
  }
  return operation;
}
function readOperations(value: unknown, name: string, access: FunctionDefinition["access"], methods: FunctionDefinition["methods"]): FunctionOperation[] {
  if (value === undefined) return [];
  if (!Array.isArray(value) || !value.every((operation): operation is string => typeof operation === "string" && operation.length > 0) || new Set(value).size !== value.length) {
    throw refusal("function.operations-invalid", `Function ${name} operations must be an array of unique operation names.`);
  }
  return [...value].sort(byteOrder).map((operation) => checkOperation(operation, name, access, methods));
}
function clientFields(value: unknown): value is FunctionFields {
  return object(value) && Object.entries(value).every(([key, type]) =>
    /^[A-Za-z][A-Za-z0-9_-]{0,63}$/.test(key) && (type === "string" || type === "number" || type === "boolean"));
}

function readClient(value: unknown, name: string, access: string, methods: string[]): FunctionClient | undefined {
  if (value === undefined) return;
  if (access === "scheduled" || !object(value) || Object.keys(value).some(key => !["method", "input", "responses"].includes(key))
    || !clientFields(value.input) || !object(value.responses) || Object.keys(value.responses).length === 0) {
    throw invalidClient(name);
  }
  const method = value.method;
  if (method !== undefined && method !== "GET" && method !== "POST") throw invalidClient(name);
  if (method === undefined ? methods.length !== 1 : !methods.includes(method)) throw invalidClient(name);
  const responses: FunctionClient["responses"] = {};
  for (const [status, body] of Object.entries(value.responses)) {
    if (!/^2[0-9]{2}$/.test(status)) throw invalidClient(name);
    if (status === "204" || status === "205") {
      if (body !== null) throw invalidClient(name);
      responses[status] = null;
    } else {
      if (!clientFields(body)) throw invalidClient(name);
      responses[status] = body;
    }
  }
  return { ...(method === undefined ? {} : { method }), input: value.input, responses };
}

function invalidClient(name: string) {
  return refusal("function.client-invalid", `Function ${name} client needs a declared HTTP method, an input field map and success responses keyed by 2xx status. Use string, number or boolean fields and null for 204 or 205.`);
}

function parseFunctions(source: string): FunctionsManifest {
  let value: unknown;
  try { value = JSON.parse(source); } catch { value = null; }
  if (!object(value) || value.version !== 1 || !object(value.functions)) throw refusal("function.invalid", "functions.json must be a JSON object with version 1 and a functions object.");
  keys(value, ["version", "functions"], "functions.json");
  if (Object.keys(value.functions).length > 32) throw refusal("function.count-over", "functions.json may declare at most 32 functions.");
  const functions: Record<string, FunctionDefinition> = {};
  for (const name of Object.keys(value.functions).sort(byteOrder)) {
    const declaration = value.functions[name];
    if (!/^[A-Za-z][A-Za-z0-9_-]{0,63}$/.test(name)) throw refusal("function.name-invalid", `Function ${name} must have a name of 1 to 64 ASCII letters, digits, underscores or hyphens, starting with a letter.`);
    if (!object(declaration)) throw refusal("function.definition-invalid", `Function ${name} must be an object.`);
    keys(declaration, ["entry", "mount", "methods", "access", "actions", "operations", "client"], `Function ${name}`);
    const { entry } = declaration;
    if (typeof entry !== "string" || !entry.startsWith("functions/") || entry.includes("\\") || entry.split("/").some((part) => !part || part === "." || part === "..") || !/\.(ts|js|mts|mjs)$/.test(entry)) throw refusal("function.entry-invalid", `Function ${name} entry must name a .ts, .js, .mts or .mjs file under functions/.`);
    const access = declaration.access === undefined ? "authenticated" : declaration.access;
    const scheduled = access === "scheduled";
    if (scheduled && (declaration.mount !== undefined && declaration.mount !== "/" ||
        declaration.methods !== undefined && (!Array.isArray(declaration.methods) || declaration.methods.length !== 1 || declaration.methods[0] !== "POST"))) {
      throw refusal("function.scheduled-route", `Function ${name} with access scheduled uses mount / and method POST internally. Omit mount and methods.`);
    }
    const mount = scheduled ? "/" : declaration.mount;
    const methods = scheduled ? ["POST"] : declaration.methods;
    if (typeof mount !== "string" || !scheduled && (mount.length > 256 || !/^\/[A-Za-z0-9_-]+(?:\/[A-Za-z0-9_-]+)*$/.test(mount))) throw refusal("function.mount-invalid", `Function ${name} mount must be an absolute path of nonempty ASCII letter, digit, underscore or hyphen segments.`);
    if (!scheduled && ["/_konae", "/oauth", "/.well-known", "/server", "/functions", "/mcp", "/assets"].some((path) => functionPathsOverlap(mount, path))) throw refusal("function.mount-reserved", `Function ${name} mount ${mount} is reserved.`);
    if (!Array.isArray(methods) || !methods.length || !methods.every((method): method is "GET" | "POST" => method === "GET" || method === "POST") || new Set(methods).size !== methods.length) throw refusal("function.methods-invalid", `Function ${name} methods must be a nonempty array of GET or POST without duplicates.`);
    if (access !== "authenticated" && access !== "anonymous" && access !== "scheduled") throw refusal("function.access-invalid", `Function ${name} access must be authenticated, anonymous or scheduled.`);
    const actions = declaration.actions === undefined ? [] : declaration.actions;
    if (!Array.isArray(actions) || !actions.every((action): action is string => typeof action === "string" && action.length > 0 && new TextEncoder().encode(action).length <= 128) || new Set(actions).size !== actions.length) throw refusal("function.actions-invalid", `Function ${name} actions must be an array of unique action names.`);
    const operations = readOperations(declaration.operations, name, access, methods);
    const definition: FunctionDefinition = { entry, mount, methods: [...methods].sort(byteOrder), access, actions: [...actions].sort(byteOrder) };
    if (operations.length > 0) definition.operations = operations;
    const client = readClient(declaration.client, name, access, methods);
    if (client) definition.client = client;
    Object.defineProperty(functions, name, { value: definition, enumerable: true });
  }
  const manifest: FunctionsManifest = { version: 1, functions };
  checkManifestSize(manifest);
  return manifest;
}

function checkManifestSize(manifest: FunctionsManifest) {
  const hashes = Object.fromEntries(Object.keys(manifest.functions).map((name) => [name, "0".repeat(64)]));
  if (new TextEncoder().encode(serverManifestText(manifest, hashes)).length > 262144) throw refusal("function.manifest-size", "Server manifest exceeds 262144 UTF-8 bytes.");
}

function cronExpression(source: string): string | undefined {
  if (source.length > 128 || /[^\x00-\x7f]/.test(source)) return undefined;
  const fields = source.split(/[ \t\n\f\r]+/).filter(Boolean);
  const limits = [[0, 59], [0, 23], [1, 31], [1, 12], [0, 7]];
  if (fields.length !== limits.length) return undefined;
  const valid = fields.every((field, index) => {
    const [min, max] = limits[index];
    return field.split(",").every((item) => {
      const match = /^(\*|([0-9]{1,2})(?:-([0-9]{1,2}))?)(?:\/([0-9]{1,2}))?$/.exec(item);
      if (!match) return false;
      const [, base, first, last, step] = match;
      if (step !== undefined && (base !== "*" && last === undefined || Number(step) < 1 || Number(step) > max - min + 1)) return false;
      if (base === "*") return true;
      return Number(first) >= min && Number(last ?? first) <= max && Number(first) <= Number(last ?? first);
    });
  });
  return valid ? fields.join(" ") : undefined;
}

function readCrons(value: unknown, manifest: FunctionsManifest | undefined): Record<string, CronDefinition> {
  if (!object(value) || value.version !== 1 || !object(value.crons) || Object.keys(value).length !== 2) {
    throw refusal("cron.invalid", "crons.json must be a JSON object with version 1 and a crons object.");
  }
  const declarations = value.crons;
  const ids = Object.keys(declarations).sort(byteOrder);
  if (ids.length > 32) throw refusal("cron.count-over", "crons.json may declare at most 32 jobs.");
  return Object.fromEntries(ids.map((id) => {
    if (!/^[A-Za-z][A-Za-z0-9_-]{0,63}$/.test(id)) throw refusal("cron.id-invalid", `Cron ${id} must have an ID of 1 to 64 ASCII letters, digits, underscores or hyphens, starting with a letter.`);
    const entry = declarations[id];
    if (!object(entry) || Object.keys(entry).length !== 2 || typeof entry.cron !== "string" || typeof entry.function !== "string") {
      throw refusal("cron.definition-invalid", `Cron ${id} must declare a cron string and a function name.`);
    }
    const expression = cronExpression(entry.cron);
    if (!expression) throw refusal("cron.expression-invalid", `Cron ${id} must use a five-field UTC cron expression, such as "0 8 * * 1-5".`);
    if (!manifest || !Object.hasOwn(manifest.functions, entry.function) || manifest.functions[entry.function].access !== "scheduled") {
      throw refusal("cron.target-invalid", `Cron ${id} must name a Function with access scheduled in functions.json. Check ${entry.function}.`);
    }
    if (manifest.functions[entry.function].operations?.length) {
      throw refusal("cron.target-invalid", `Cron ${id} cannot invoke Function ${entry.function} because it declares Intake operations.`);
    }
    return [id, { cron: expression, function: entry.function }];
  }));
}

function parseFunctionSources(functions: string | undefined, crons: string | undefined): FunctionsManifest | undefined {
  const manifest = functions === undefined ? undefined : parseFunctions(functions);
  if (crons !== undefined) {
    let parsed: unknown;
    try { parsed = JSON.parse(crons); } catch { parsed = null; }
    const compiled = readCrons(parsed, manifest);
    if (manifest && Object.keys(compiled).length) {
      manifest.crons = compiled;
      checkManifestSize(manifest);
    }
  }
  return manifest;
}

function parseServerManifest(value: unknown): FunctionsManifest {
  if (!object(value) || !Object.hasOwn(value, "crons")) return parseFunctions(JSON.stringify(value));
  const { crons, ...functions } = value;
  const manifest = parseFunctions(JSON.stringify(functions));
  const declarations = readCrons({ version: 1, crons }, manifest);
  if (Object.keys(declarations).length) manifest.crons = declarations;
  checkManifestSize(manifest);
  return manifest;
}

function withCronModules(
  manifest: FunctionsManifest | undefined,
  modules: Record<string, { on: boolean; [option: string]: unknown }> | undefined,
  actions: Record<string, unknown>,
): typeof modules {
  const crons = Object.values(manifest?.crons ?? {});
  if (!manifest || crons.length === 0) return modules;

  const usesActions = crons.some((cron) => manifest.functions[cron.function].actions.length > 0)
    || (modules?.actions === undefined && Object.keys(actions).length > 0);
  return {
    ...modules,
    functions: { ...modules?.functions, on: true },
    ...(usesActions ? { actions: { ...modules?.actions, on: true } } : {}),
  };
}

function functionsForBuild(
  files: Record<string, string>,
  modules?: Record<string, { on: boolean; [option: string]: unknown }>,
  actionsSource = files["actions.json"],
  paths = Object.keys(files),
) {
  const functions = parseFunctionSources(files["functions.json"], files["crons.json"]);
  const actions = JSON.parse(actionsSource ?? '{"actions":{}}').actions ?? {};
  return { functions, context: { files: paths, modules: withCronModules(functions, modules, actions), actions } };
}

function validateFunctions(manifest: FunctionsManifest, context: FunctionsContext): void {
  const entries = Object.entries(manifest.functions).sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0);
  const files = new Set(context.files);
  for (const [name, fn] of entries) if (!files.has(fn.entry)) throw refusal("function.entry-missing", `Function ${name} entry ${fn.entry} is missing from the app sources.`);
  if (entries.length && context.modules?.functions?.on !== true) throw refusal("module.off", "Module functions is off. Turn it on with module_set or App settings for a published app, or in the folder's konae.json for a local run.");
  for (const required of ["auth", "actions"] as const) {
    const needed = entries.some(([, fn]) => required === "auth" ? fn.access === "authenticated" : fn.actions.length > 0);
    if (needed && context.modules?.[required]?.on !== true) throw refusal("module.requires", `Module functions requires ${required}, which is off. Turn ${required} on first.`);
  }
  for (const [name, fn] of entries) {
    for (const operation of fn.operations ?? []) {
      const required = operationsByName[checkOperation(operation, name, fn.access, fn.methods)].module;
      if (context.modules?.[required]?.on !== true) throw refusal("module.requires", `Module functions requires ${required}, which is off. Turn ${required} on first.`);
    }
  }
  for (const [name, fn] of entries) {
    for (const action of fn.actions) {
      const definition = context.actions && Object.hasOwn(context.actions, action) ? context.actions[action] : undefined;
      if (definition === undefined || definition === null) throw refusal("function.action-missing", `Function ${name} names unknown action ${action}.`);
      const thenTarget = Object.values(context.actions ?? {}).some((other) => object(other) && other.kind === "call" && object(other.then) && other.then.action === action);
      if (!object(definition) || !["query", "mutation"].includes(String(definition.kind)) || definition.access === "granted" || thenTarget || ["notify", "issue", "call", "signal", "schedule", "subscribe", "http", "grants"].some((key) => Object.hasOwn(definition, key))) throw refusal("function.action-unsupported", `Function ${name} action ${action} must be a query or mutation without external effects.`);
      if (fn.access === "scheduled" && definition.access !== "anonymous" && definition.access !== "scheduled") throw refusal("function.scheduled-action", `Scheduled Function ${name} can only call anonymous or scheduled actions. Check ${action}.`);
      if (fn.access !== "scheduled" && definition.access === "scheduled") throw refusal("function.scheduled-action", `Function ${name} cannot call action ${action}. That action runs only inside a scheduled Function.`);
    }
    if (fn.access === "scheduled") continue;
    for (const [other, declaration] of entries) {
      if (other >= name) break;
      if (declaration.access !== "scheduled" && functionPathsOverlap(fn.mount, declaration.mount)) throw refusal("function.mount-conflict", `Function ${name} mount ${fn.mount} overlaps function ${other}.`);
    }
    const paths = [...context.staticPaths ?? []];
    for (const action of Object.values(context.actions ?? {})) {
      if (!object(action)) continue;
      for (const field of ["http", "page"]) {
        const route = action[field];
        if (object(route) && typeof route.path === "string") paths.push(route.path);
      }
    }
    for (const raw of paths.sort(byteOrder)) {
      const path = `/${raw.replace(/^\/+/, "")}`;
      if (functionPathsOverlap(fn.mount, path.split("/:")[0])) throw refusal("function.mount-conflict", `Function ${name} mount ${fn.mount} overlaps route ${path}.`);
    }
  }
}

function validateServerArtifact(manifest: FunctionsManifest | undefined, input: unknown): ServerArtifact | undefined {
  if (input === undefined || input === null) {
    if (manifest && Object.keys(manifest.functions).length) throw refusal("function.artifact-missing", "Declared functions require a Server Artifact.");
    return undefined;
  }
  if (!object(input) || input.version !== 1 || input.abi !== FUNCTIONS_ABI) throw refusal("function.artifact-abi", "Server Artifact requires version 1 and ABI konae-functions/1.");
  keys(input, ["version", "abi", "manifest", "bundles"], "Server Artifact");
  const normalized = parseServerManifest(input.manifest);
  if (canonical(input.manifest) !== canonical(normalized)) throw refusal("function.artifact-manifest", "Server Artifact manifest does not match functions.json.");
  if (!object(input.bundles) || JSON.stringify(Object.keys(input.bundles).sort(byteOrder)) !== JSON.stringify(Object.keys(normalized.functions).sort(byteOrder))) throw refusal("function.artifact-bundles", "Server Artifact bundles must match the declared function names.");
  const bundles: Record<string, string> = {};
  let total = 0;
  for (const name of Object.keys(input.bundles).sort(byteOrder)) {
    const bundle = input.bundles[name];
    const length = typeof bundle === "string" ? new TextEncoder().encode(bundle).length : 0;
    if (typeof bundle !== "string" || length === 0 || length > 1048576) throw refusal("function.bundle-size", `Function ${name} bundle must contain 1 to 1048576 UTF-8 bytes.`);
    total += length;
    Object.defineProperty(bundles, name, { value: bundle, enumerable: true });
  }
  if (total > 8388608) throw refusal("function.artifact-size", "Server Artifact exceeds 8388608 UTF-8 bytes.");
  if (!manifest || canonical(normalized) !== canonical(manifest)) {
    const file = manifest && canonical(normalized.functions) === canonical(manifest.functions) ? "crons.json" : "functions.json";
    throw refusal("function.artifact-manifest", `Server Artifact manifest does not match ${file}.`);
  }
  for (const name of Object.keys(bundles)) {
    const nodeModule = nodeModuleFromSource(bundles[name]);
    if (nodeModule) throw refusal("function.node-module-unsupported", `Server functions cannot import the Node.js module node:${nodeModule}.`);
    if (!validServerBundle(bundles[name])) {
      throw refusal("function.bundle-contract", `Function ${name} bundle must be a self-contained ESM module exporting handle.`);
    }
  }
  return { version: 1, abi: FUNCTIONS_ABI, manifest, bundles };
}

function serverManifestText(manifest: FunctionsManifest, hashes: Record<string, string>): string {
  const ordered = <T>(entries: Record<string, T>) => Object.fromEntries(
    Object.keys(entries).sort(byteOrder).map(key => [key, entries[key]]),
  );
  const functions = Object.fromEntries(Object.keys(manifest.functions).sort(byteOrder).map((name) => {
    const { entry, mount, methods, access, actions, operations, client } = manifest.functions[name];
    return [name, {
      entry, mount, methods, access, actions,
      ...(operations?.length ? { operations } : {}),
      ...(client ? { client: {
        method: client.method,
        input: ordered(client.input),
        responses: ordered(Object.fromEntries(Object.entries(client.responses).map(([status, fields]) => [
          status, fields === null ? null : ordered(fields),
        ]))),
      } } : {}),
    }];
  }));
  const crons = manifest.crons ?? {};
  const cronIds = Object.keys(crons).sort(byteOrder);
  const declarations = {
    version: manifest.version,
    functions,
    ...(cronIds.length ? {
      crons: Object.fromEntries(cronIds.map((id) => {
        const { cron, function: target } = crons[id];
        return [id, { cron, function: target }];
      })),
    } : {}),
  };
  const orderedHashes = Object.fromEntries(Object.keys(hashes).sort(byteOrder).map((name) => [name, hashes[name]]));
  // Match the Kernel's Published structs and BTreeMap ordering.
  return JSON.stringify({ version: 1, abi: FUNCTIONS_ABI, manifest: declarations, hashes: orderedHashes }, null, 2);
}

async function serverEntries(artifact: ServerArtifact, hash: (bundle: string) => string | Promise<string>) {
  const bundles = Object.entries(artifact.bundles);
  const hashes = Object.fromEntries(await Promise.all(bundles.map(async ([name, bundle]) => [name, await hash(bundle)])));
  return [
    { path: "server/manifest.json", contents: serverManifestText(artifact.manifest, hashes) },
    ...bundles.map(([name, contents]) => ({ path: `server/${name}.mjs`, contents })),
  ];
}

  return { parseFunctions, parseFunctionSources, parseServerManifest, withCronModules, validateFunctions, validateServerArtifact, serverManifestText, nodeModuleFromSource, validateFunctionSources, functionsForBuild, serverEntries };
}

const { parseFunctions, parseFunctionSources, parseServerManifest, withCronModules, validateFunctions, validateServerArtifact, serverManifestText, nodeModuleFromSource, validateFunctionSources, functionsForBuild, serverEntries } = functionsContract(refusal, parseEsm, operationContract);
export { parseFunctions, parseFunctionSources, withCronModules, validateFunctions, serverManifestText, validateServerArtifact, nodeModuleFromSource, validateFunctionSources, functionsForBuild };

function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export async function serverFolderEntries(artifact: ServerArtifact): Promise<{ path: string; contents: string }[]> {
  validateServerArtifact(artifact.manifest, artifact);
  return serverEntries(artifact, bundle => checksum(new TextEncoder().encode(bundle)));
}

function readServerFolder(files: Record<string, Uint8Array>) {
  if (!Object.keys(files).length) return undefined;
  const decode = new TextDecoder("utf-8", { fatal: true });
  if (!files["manifest.json"] || files["manifest.json"].length > 262144) throw Error("Invalid server manifest file.");
  const published: unknown = JSON.parse(decode.decode(files["manifest.json"]));
  if (!object(published)) throw Error("Invalid server manifest file.");
  const manifest = parseServerManifest(published.manifest);
  const expected = ["manifest.json", ...Object.keys(manifest.functions).map((name) => `${name}.mjs`)].sort();
  if (JSON.stringify(Object.keys(files).sort()) !== JSON.stringify(expected)) throw Error("Server directory contains a missing or undeclared file.");
  const bundleText = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
  const bundles = Object.fromEntries(Object.keys(manifest.functions).map((name) => [name, bundleText.decode(files[`${name}.mjs`])]));
  const artifact = validateServerArtifact(manifest, { version: published.version, abi: published.abi, manifest: published.manifest, bundles });
  return artifact && { artifact, published };
}

export function serverArtifactFromFolder(files: Record<string, Uint8Array>): ServerArtifact | undefined {
  return readServerFolder(files)?.artifact;
}

async function checkServerFolder(files: Record<string, Uint8Array>) {
  const folder = readServerFolder(files);
  if (!folder) return;
  const { artifact, published } = folder;
  const names = Object.keys(artifact.bundles);
  const declared = published.hashes;
  if (!object(declared) || Object.keys(declared).length !== names.length) throw refusal("function.artifact-digest", "Server Artifact hashes do not match its bundles.");
  const hashes = Object.fromEntries(await Promise.all(names.map(async (name) => [name, await checksum(files[`${name}.mjs`])] as const)));
  if (names.some((name) => declared[name] !== hashes[name])) throw refusal("function.artifact-digest", "Server Artifact hashes do not match its bundles.");
  return { ...folder, hashes };
}

export async function verifyServerFolder(files: Record<string, Uint8Array>): Promise<void> {
  await checkServerFolder(files);
}

export async function canonicalServerOutput(files: Record<string, Uint8Array>, functions: FunctionsManifest | undefined) {
  const folder = await checkServerFolder(files);
  if (folder && Object.keys(folder.published).some((key) => !["version", "abi", "manifest", "hashes"].includes(key))) {
    throw Error("Invalid server manifest file.");
  }
  const artifact = validateServerArtifact(functions, folder?.artifact);
  if (!artifact || !folder) return;
  return { artifact, manifest: serverManifestText(artifact.manifest, folder.hashes) };
}

export function functionsBuildSupport(): string {
  return `const parseEsm = createRequire(import.meta.url)('./babel-parser.cjs').parse;
const { functionsForBuild, validateFunctions, validateServerArtifact, validateFunctionSources, serverEntries } = (${functionsContract.toString()})(undefined, parseEsm, ${JSON.stringify(operationContract)});`;
}
