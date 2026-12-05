import type { RuntimeActionAccess, RuntimeActionDeclaration } from "../deployments/manifest";
import { unboundedQueryReason } from "../lib/query-bound";
import { assertRuntimeSql, validateRuntimeParams } from "../runtime/security";
import { parseRouteFields, parseRouteSignature, type RouteSignature } from "./route-declaration";
import { refusal } from "./refusal";
import { assertActionStatement } from "./sql-rules";
import { checkSearchStatement } from "./search-index";
import { sqlTokens } from "../lib/sql-tokens";
import { assertCallTargets, assertNoCallKeys, parseCall, type CallDeclaration } from "./calls";
import { readSearch, type SearchDeclaration } from "./search";

type ActionBinding =
  | { source: "input"; key: string; type: "string"; maxLength?: number; nullable?: boolean }
  | { source: "input"; key: string; type: "number" | "boolean"; nullable?: boolean }
  | { source: "actor"; field: "id" }
  | { source: "kernel"; field: "now" }
  | { source: "literal"; value: string | number | null };

export type RouteCaller = "signature" | "key" | "session";

export type HttpBinding = {
  method: "GET" | "POST";
  path: string;
  signature?: RouteSignature;
  callers?: RouteCaller[];
  fields?: Record<string, string>;
};

export type PageBinding = { path: string; file: string; list?: string };

const ROUTE_CALLERS: readonly RouteCaller[] = ["signature", "key", "session"];

export function routeCallers(http: HttpBinding, visibility: "public" | "private"): RouteCaller[] | null {
  if (http.callers) return http.callers;
  if (http.signature) return ["signature", "key"];
  return visibility === "private" ? ["key", "session"] : null;
}

export type SignalDeclaration = { name: string; properties: string[] };

export type NotifyDeclaration = {
  to: "owner" | "actor" | { column: string };
  changes?: string[];
  subject: string;
  body: string;
};

export type ServerActionDefinition = RuntimeActionDeclaration & {
  statement: string;
  bindings: ActionBinding[];
  http?: HttpBinding;
  page?: PageBinding;
  signal?: SignalDeclaration;
  guard?: string;
  notify?: NotifyDeclaration;
  schedule?: ScheduleDeclaration;
  mcp?: { description: string };
  issue?: IssueDeclaration;
  call?: CallDeclaration;
  search?: SearchDeclaration;
};

export type ScheduleDeclaration = { every: string } | { daily: string };
export type IssueDeclaration = { key: string; download: string; snapshot: string[]; template: string; resources?: Record<string, string>; typstVersion?: string };

export type ServerActionProgram = {
  version: 1;
  actions: Record<string, ServerActionDefinition>;
};

export function parseServerActionSource(source: string): ServerActionProgram {
  let candidate: unknown;
  try {
    candidate = JSON.parse(source);
  } catch {
    throw new Error("actions.json must contain valid JSON.");
  }
  if (!candidate || typeof candidate !== "object") throw new Error("actions.json must contain an object.");
  const record = candidate as Record<string, unknown>;
  if (record.version !== 1 || !record.actions || typeof record.actions !== "object" || Array.isArray(record.actions)) {
    throw new Error("actions.json must use server action format version 1.");
  }

  const declared = record.actions as Record<string, unknown>;
  if (Object.keys(declared).length > MAX_ACTIONS) throw refusal("action.count-over", `A project may declare at most ${MAX_ACTIONS} actions.`);
  const invalidNames = Object.keys(declared).filter((name) => !ACTION_NAME.test(name) || name.length > MAX_ACTION_NAME).sort();
  if (invalidNames.length > 1) throw refusal("action.name-invalid", `Invalid server action names: ${invalidNames.join(", ")}`);
  const parsed = new Map(Object.keys(declared).sort().map((name) => [name, parseAction(name, declared[name])]));
  const actions: Record<string, ServerActionDefinition> = {};
  for (const name of Object.keys(declared)) actions[name] = parsed.get(name)!;
  assertDistinctRoutes(actions);
  assertPageLists(actions);
  assertCallTargets(actions);
  for (const [name, action] of Object.entries(actions)) {
    if (!action.issue) continue;
    const rule = actions[action.issue.download];
    if (!rule || rule.kind !== "query" || rule.access !== "authenticated"
      || !rule.bindings.some((binding) => binding.source === "actor" && binding.field === "id")
      || !rule.bindings.some((binding) => binding.source === "input" && binding.key === "issueKey" && binding.type === "string")) {
      throw refusal("documents.download-rule-invalid", `Action ${name} issue.download must name an authenticated query with an actor binding and the issue key input.`);
    }
  }
  return { version: 1, actions };
}

export const MAX_ACTIONS = 100;
const MAX_ACTION_NAME = 100;
const ACTION_NAME = /^[a-z][a-z0-9]*(?:\.[a-z][a-z0-9]*)+$/;
const MAX_STATEMENT_BYTES = 20_000;
const MAX_BINDINGS = 100;

export function actionDeclarations(program: ServerActionProgram): RuntimeActionDeclaration[] {
  return Object.values(program.actions).map(({ name, kind, access }) => ({ name, kind, access }));
}

export type ResolveContext = { actorId: string | null; now?: number };

export function resolveServerAction(
  program: ServerActionProgram,
  name: string,
  input: unknown,
  context: ResolveContext,
) {
  const action = program.actions[name];
  if (!action) throw new Error("Server action not declared.");
  const values = input === undefined ? {} : input;
  if (!values || typeof values !== "object" || Array.isArray(values)) throw new Error("Action input must be an object.");
  const inputRecord = values as Record<string, unknown>;
  const acceptedKeys = new Set(action.bindings.flatMap((binding) => binding.source === "input" ? [binding.key] : []));
  const unexpected = Object.keys(inputRecord).find((key) => !acceptedKeys.has(key));
  if (unexpected) throw new Error(`Unexpected action input: ${unexpected}`);

  const params = action.bindings.map((binding) => resolveBinding(binding, inputRecord, context));
  validateRuntimeParams(params);
  return { action, params };
}

const ACTION_KEYS: Record<ServerActionDefinition["kind"], readonly string[]> = {
  query: ["kind", "access", "statement", "bindings", "http", "page", "mcp", "search"],
  mutation: ["kind", "access", "statement", "bindings", "http", "page", "signal", "guard", "notify", "schedule", "issue"],
  signal: ["kind", "access", "statement", "bindings", "signal", "page"],
  call: ["kind", "access", "statement", "bindings", "url", "method", "body", "headers", "auth", "then", "page"],
};

function parseAction(name: string, value: unknown): ServerActionDefinition {
  const action = parseActionBody(name, value);
  const record = value as Record<string, unknown>;
  const allowed = ACTION_KEYS[action.kind];
  const extra = Object.keys(record).sort().find((key) => record[key] != null && !allowed.includes(key));
  if (extra !== undefined) {
    throw refusal("action.key-unknown", `Action ${name} has a key ${extra} that a ${action.kind} action does not take.`);
  }
  return action;
}

function parseActionBody(name: string, value: unknown): ServerActionDefinition {
  if (name.length > MAX_ACTION_NAME || !ACTION_NAME.test(name)) throw refusal("action.name-invalid", `Invalid server action name: ${name}`);
  if (!value || typeof value !== "object" || Array.isArray(value)) throw refusal("action.invalid", `Invalid server action: ${name}`);
  const candidate = value as Record<string, unknown>;
  if (candidate.access === "granted") {
    throw refusal("action.access-unsupported", `Action ${name} uses "access": "granted", which the Kernel does not support yet. Use "anonymous" or "authenticated".`);
  }
  const access = candidate.access;
  if (access !== "anonymous" && access !== "authenticated" && access !== "scheduled") throw refusal("action.access-invalid", `Action ${name} has an invalid access. Use "anonymous", "authenticated" or "scheduled".`);
  const kind = candidate.kind === "query" || candidate.kind === "mutation" || candidate.kind === "signal" || candidate.kind === "call" ? candidate.kind : null;
  if (!kind) throw refusal("action.kind-invalid", `Action ${name} has an invalid kind. Use "query", "mutation", "signal" or "call".`);
  if (candidate.page !== undefined && kind !== "query") throw refusal("page.query", `Action ${name} declares a page path, so it must be an anonymous query.`);
  if (!Array.isArray(candidate.bindings)) throw refusal("action.bindings-missing", `Action ${name} requires a bindings array.`);
  const bindings = candidate.bindings.map((binding, index) => parseBinding(name, index, binding));
  if (candidate.mcp != null && (kind !== "query" || access !== "authenticated" || !validMcpDeclaration(candidate.mcp))) {
    throw refusal("action.mcp-shape", `Action ${name} must be an authenticated query with an MCP description.`);
  }
  if (kind !== "signal" && kind !== "call" && typeof candidate.statement !== "string") throw refusal("action.invalid", `Invalid server action: ${name}`);
  if (access === "scheduled" && (kind !== "query" && kind !== "mutation"
    || ["http", "page", "notify", "signal", "schedule", "subscribe", "issue"].some((key) => candidate[key] != null)
    || bindings.some((binding) => binding.source === "actor"))) {
    throw refusal("action.scheduled-shape", `Action ${name} with access scheduled must be a query or mutation without an actor binding, route or external effect.`);
  }
  const statementBytes = typeof candidate.statement === "string" ? new TextEncoder().encode(candidate.statement).length : 0;
  if (statementBytes > MAX_STATEMENT_BYTES || bindings.length > MAX_BINDINGS) throw refusal("action.limits-exceeded", `Action ${name} exceeds statement or binding limits.`);
  if (kind === "call") return { name, kind, access, statement: "", bindings, call: parseCall(name, bindings, candidate) };
  assertNoCallKeys(name, kind, candidate);
  if (kind === "signal") {
    if (candidate.statement !== undefined && !(typeof candidate.statement === "string" && !candidate.statement.trim())) {
      throw refusal("signal.statement", `Action ${name} is a signal action, so it runs no SQL and cannot declare a statement.`);
    }
    const signal = parseSignal(name, kind, bindings, candidate.signal);
    const http = candidate.http === undefined ? undefined : parseHttpBinding(name, kind, access, candidate.http, bindings);
    parseGuard(name, kind, candidate.guard);
    parseNotify(name, kind, bindings, candidate.notify);
    assertNoSubscribe(name, candidate);
    parseSchedule(name, kind, bindings, candidate.schedule);
    return { name, kind, access, statement: "", bindings, ...(signal ? { signal } : {}), ...(http ? { http } : {}) };
  }
  const statement = candidate.statement as string;
  assertActionStatement(name, kind === "query" ? "query" : "mutation", statement);
  assertNoReservedKernelTable(name, statement);
  checkSearchStatement(name, kind, statement);
  assertRuntimeSql(kind === "query" ? "query" : "execute", statement);
  if (kind === "query") {
    const reason = unboundedQueryReason(statement);
    if (reason) {
      throw refusal("query.limit-missing", `Action ${name} ${reason} Add a LIMIT. A total (count, sum, avg, min or max) with no GROUP BY does not need one.`);
    }
  }
  const signal = parseSignal(name, kind, bindings, candidate.signal);
  const http = candidate.http === undefined ? undefined : parseHttpBinding(name, kind, access, candidate.http, bindings);
  const page = candidate.page == null ? undefined : parsePageBinding(name, kind, access, candidate.page, bindings, http, statement);
  const guard = parseGuard(name, kind, candidate.guard);
  assertNoSubscribe(name, candidate);
  const schedule = parseSchedule(name, kind, bindings, candidate.schedule);
  const notify = parseNotify(name, kind, bindings, candidate.notify);
  const issue = parseIssue(name, kind, access, bindings, candidate.issue);
  const search = kind === "query" ? readSearch(name, candidate.search, statement, bindings) : undefined;
  return {
    name, kind, access, statement: statement.trim(), bindings,
    ...(candidate.mcp ? { mcp: candidate.mcp as { description: string } } : {}),
    ...(search ? { search } : {}),
    ...(signal ? { signal } : {}), ...(http ? { http } : {}), ...(page ? { page } : {}), ...(guard ? { guard } : {}), ...(notify ? { notify } : {}), ...(schedule ? { schedule } : {}), ...(issue ? { issue } : {}),
  };
}

function validMcpDeclaration(value: unknown): value is { description: string } {
  if (!value || typeof value !== "object" || Array.isArray(value)) return false;
  const record = value as Record<string, unknown>;
  return typeof record.description === "string" && record.description.length > 0 && record.description.length <= 1000
    && Object.keys(record).every((key) => key === "description");
}

function parseIssue(name: string, kind: string, access: RuntimeActionAccess, bindings: ActionBinding[], value: unknown): IssueDeclaration | undefined {
  if (value === undefined) return undefined;
  if (kind !== "mutation" || access !== "authenticated") throw refusal("documents.issue-key-invalid", `Action ${name} issue.key must name a string input binding on an authenticated mutation.`);
  const invalid = `Action ${name} has an invalid Documents issue declaration.`;
  if (!value || typeof value !== "object" || Array.isArray(value)) throw refusal("documents.issue-key-invalid", invalid);
  const issue = value as Record<string, unknown>;
  if (Object.keys(issue).some((key) => !["key", "download", "snapshot", "template", "resources", "typstVersion"].includes(key))) throw refusal("documents.issue-key-invalid", invalid);
  if (typeof issue.key !== "string" || !bindings.some((binding) => binding.source === "input" && binding.key === issue.key && binding.type === "string")) {
    throw refusal("documents.issue-key-invalid", `Action ${name} issue.key must name a string input binding on an authenticated mutation.`);
  }
  if (typeof issue.download !== "string" || !/^[a-z][a-z0-9]*(?:\.[a-z][a-z0-9]*)+$/.test(issue.download)) throw refusal("documents.download-rule-invalid", `Action ${name} issue.download must name an authenticated query with an actor binding and the issue key input.`);
  if (!Array.isArray(issue.snapshot) || issue.snapshot.length < 1 || issue.snapshot.length > 32 || issue.snapshot.some((column) => typeof column !== "string" || !/^[A-Za-z0-9_]{1,64}$/.test(column))) {
    throw refusal("documents.snapshot-invalid", `Action ${name} issue.snapshot must name 1 to 32 returned columns.`);
  }
  const version = issue.typstVersion ?? "0.14.2";
  if (typeof issue.template !== "string" || issue.template.length < 1 || new TextEncoder().encode(issue.template).length > 64 * 1024 || version !== "0.14.2") {
    throw refusal("documents.template-invalid", `Action ${name} issue must include a template of at most 64 KiB and Typst version 0.14.2.`);
  }
  const resources = issue.resources ?? {};
  if (!resources || typeof resources !== "object" || Array.isArray(resources) || Object.entries(resources).some(([path, content]) =>
    !path || path.length > 200 || path.startsWith("/") || path.split(/[\\/]/).some((part) => part === "" || part === "." || part === "..") || typeof content !== "string"
    || (content.startsWith("base64:") ? !validDocumentBase64(content.slice(7)) : new TextEncoder().encode(content).length > 256 * 1024))) {
    throw refusal("documents.resources-invalid", `Action ${name} issue.resources must use relative paths and values up to 256 KiB.`);
  }
  return { key: issue.key, download: issue.download, snapshot: issue.snapshot as string[], template: issue.template, resources: resources as Record<string, string>, typstVersion: version };
}

function validDocumentBase64(encoded: string): boolean {
  if (!/^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$/.test(encoded)) return false;
  return Math.floor(encoded.length * 3 / 4) - (encoded.endsWith("==") ? 2 : encoded.endsWith("=") ? 1 : 0) <= 256 * 1024;
}

function parsePageBinding(name: string, kind: string, access: string, value: unknown, bindings: ActionBinding[], http?: HttpBinding, statement?: string): PageBinding {
  if (kind !== "query" || access !== "anonymous") throw refusal("page.query", `Action ${name} declares a page path, so it must be an anonymous query.`);
  if (http) throw refusal("page.route-conflict", `Action ${name} declares both http and page. Declare one.`);
  if (statement && selectedColumns(statement)?.has("title") === false) throw refusal("page.title", `Action ${name} has a page query that does not return a title column.`);
  const invalid = `Action ${name} has an invalid page binding.`;
  if (!value || typeof value !== "object" || Array.isArray(value)) throw refusal("page.invalid", invalid);
  const record = value as Record<string, unknown>;
  if (Object.keys(record).some((key) => !["path", "file", "list"].includes(key)) || typeof record.path !== "string" || typeof record.file !== "string") throw refusal("page.invalid", invalid);
  const path = record.path;
  const segments = path.split("/").slice(1);
  if (path.length > 200 || !path.startsWith("/") || segments.some((segment) => !segment || segment === "." || segment === ".." || !/^:[A-Za-z][A-Za-z0-9_]*$/.test(segment) && !/^[A-Za-z0-9._~-]+$/.test(segment)) || segments[0]?.startsWith(":")) {
    throw refusal("page.path-invalid", `Action ${name} has an invalid page path. Use a leading "/" and segments of letters, digits, ".", "_", "~" or "-", with parameters such as ":slug" after the first segment.`);
  }
  const first = segments[0]?.toLowerCase();
  if (["_konae", "oauth", ".well-known", "mcp"].includes(first ?? "")) throw refusal("page.path-reserved", `Action ${name} binds the reserved path ${path}. Paths under /_konae, /oauth, /.well-known and /mcp belong to the Kernel.`);
  const params = segments.filter((segment) => segment.startsWith(":")).map((segment) => segment.slice(1));
  const inputs = bindings.filter((binding): binding is Extract<ActionBinding, { source: "input" }> => binding.source === "input").map((binding) => binding.key);
  if (new Set(params).size !== params.length || [...params].sort().join("\0") !== [...inputs].sort().join("\0")) {
    throw refusal("page.bindings", `Action ${name} declares page parameters that do not match its input bindings.`);
  }
  if (record.file.startsWith("/") || record.file.includes("\\") || record.file.split("/").some((part) => !part || part === "." || part === "..")) throw refusal("page.invalid", invalid);
  if (record.list !== undefined && (typeof record.list !== "string" || !/^[a-z][a-z0-9]*(?:\.[a-z][a-z0-9]*)+$/.test(record.list))) throw refusal("page.list-invalid", `Action ${name} has an invalid page list. Name an anonymous query with no input bindings.`);
  return { path, file: record.file, ...(typeof record.list === "string" ? { list: record.list } : {}) };
}

function selectedColumns(statement: string): Set<string> | null {
  const tokens = sqlTokens(statement);
  const select = tokens.findIndex((token) => token.kind === "word" && token.depth === 0 && token.text.toUpperCase() === "SELECT");
  if (select < 0) return null;
  const end = tokens.findIndex((token, index) => index > select && token.kind === "word" && token.depth === 0 && ["FROM", "WHERE", "GROUP", "ORDER", "LIMIT", "UNION"].includes(token.text.toUpperCase()));
  const projection = tokens.slice(select + 1, end < 0 ? tokens.length : end);
  if (projection.length === 1 && projection[0].kind === "symbol" && projection[0].depth === 0 && projection[0].text === "*") return null;
  const columns = new Set<string>();
  let start = 0;
  for (let end = 0; end <= projection.length; end += 1) {
    const separator = projection[end];
    if (separator && !(separator.kind === "symbol" && separator.depth === 0 && separator.text === ",")) continue;
    const expression = projection.slice(start, end);
    let aliasAt = expression.length - 1;
    while (aliasAt >= 0) {
      const token = expression[aliasAt];
      if (token.kind === "word" && token.depth === 0 && token.text.toUpperCase() === "AS") break;
      aliasAt -= 1;
    }
    const column = aliasAt >= 0 ? expression[aliasAt + 1] : expression.at(-1);
    if (column && (column.kind === "word" || column.kind === "identifier")) columns.add(column.text.toLowerCase());
    start = end + 1;
  }
  return columns;
}

function assertPageLists(actions: Record<string, ServerActionDefinition>) {
  const paths: [string, string][] = [];
  const files = new Map<string, { name: string; depth: number }>();
  for (const [name, action] of Object.entries(actions).sort(([left], [right]) => left < right ? -1 : left > right ? 1 : 0)) {
    if (action.page) {
      if (action.page.file === "index.html") throw refusal("page.file-invalid", `Action ${name} names index.html as a page file, but index.html is the app entry page.`);
      const depth = action.page.path.split("/").filter(Boolean).length;
      const earlierFile = files.get(action.page.file);
      if (earlierFile && earlierFile.depth !== depth) throw refusal("page.file-depth", `Actions ${earlierFile.name} and ${name} name the same page file at different path depths.`);
      files.set(action.page.file, { name: earlierFile?.name ?? name, depth });
      const earlier = paths.find(([, prior]) => pagePathsOverlap(prior, action.page!.path))?.[0];
      if (earlier) throw refusal("page.duplicate", `Actions ${earlier} and ${name} both bind page path ${action.page.path}.`);
      paths.push([name, action.page.path]);
    }
    const page = action.page;
    const listName = page?.list;
    if (!page || !listName) continue;
    const list = actions[listName];
    if (!list) throw refusal("page.list-undeclared", `Action ${name} names ${listName} as its page list, which is not declared.`);
    if (list.kind !== "query" || list.access !== "anonymous" || list.bindings.some((binding) => binding.source === "input")) {
      throw refusal("page.list-invalid", `Action ${name} has an invalid page list. Name an anonymous query with no input bindings.`);
    }
    const columns = selectedColumns(list.statement);
    if (!columns) continue;
    const expected = new Set((page.path.match(/:[A-Za-z][A-Za-z0-9_]*/g) ?? []).map((part) => part.slice(1)));
    if (columns.has("updated")) expected.add("updated");
    if (columns.size !== expected.size || [...columns].some((column) => !expected.has(column))) {
      throw refusal("page.list-columns", `Action ${name} names ${listName} as its page list, whose columns must match the page parameters and optional updated.`);
    }
  }
}

function pagePathsOverlap(left: string, right: string): boolean {
  const a = left.split("/").slice(1);
  const b = right.split("/").slice(1);
  return a.length === b.length && a.every((segment, index) => segment.startsWith(":") || b[index].startsWith(":") || segment === b[index]);
}

function assertNoReservedKernelTable(name: string, statement: string) {
  const tokens = sqlTokens(statement);
  const tableKeywords = new Set(["FROM", "JOIN", "UPDATE", "INTO", "TABLE", "REFERENCES"]);
  const reserved = new Set(["__konae_schema_state", "__konae_schema_history", "__konae_function_receipts"]);
  for (let index = 0; index < tokens.length; index += 1) {
    const token = tokens[index]!;
    if (token.kind !== "word" || !tableKeywords.has(token.text.toUpperCase())) continue;
    let targetAt = index + 1;
    const modifier = tokens[targetAt];
    if (token.text.toUpperCase() === "UPDATE" && modifier?.kind === "word" && modifier.text.toUpperCase() === "OR") targetAt += 2;
    const target = tokens[targetAt];
    if (!target || (target.kind !== "word" && target.kind !== "identifier")) continue;
    const separator = tokens[targetAt + 1];
    const nameAt = separator?.kind === "symbol" && separator.text === "." ? targetAt + 2 : targetAt;
    const table = tokens[nameAt];
    if ((table?.kind === "word" || table?.kind === "identifier") && reserved.has(table.text.toLowerCase())) {
      throw refusal("schema-transform.statement-refused", `Action ${name} cannot read or write a reserved Kernel table.`);
    }
  }
}

const MIN_SCHEDULE_MINUTES = 5;
const MAX_SCHEDULE_MINUTES = 24 * 60;

function assertNoSubscribe(name: string, candidate: Record<string, unknown>) {
  if (candidate.subscribe !== undefined) {
    throw refusal("action.subscribe-unsupported", `Action ${name} declares subscribe, but the Kernel pushes no updates to a page. Poll a query that reads rows after a cursor instead.`);
  }
}

function parseSchedule(name: string, kind: "query" | "mutation" | "signal", bindings: ActionBinding[], value: unknown): ScheduleDeclaration | undefined {
  if (value === undefined) return undefined;
  if (kind !== "mutation") throw refusal("schedule.not-mutation", `Action ${name} is a ${kind === "query" ? "query" : "signal action"}, so it cannot declare a schedule. Declare it on a mutation.`);
  if (bindings.some((binding) => binding.source === "input")) {
    throw refusal("schedule.input", `Action ${name} declares a schedule, so it cannot take input. A scheduled run has no caller to supply it; bind only actor, kernel and literal values.`);
  }
  const invalid = `Action ${name} has an invalid schedule. Declare "every" with minutes or hours, such as "15m" or "6h", or "daily" with a UTC time, such as "02:00".`;
  if (!value || typeof value !== "object" || Array.isArray(value) || Object.keys(value).length !== 1) throw refusal("schedule.invalid", invalid);
  const [key, text] = Object.entries(value)[0];
  if (typeof text !== "string") throw refusal("schedule.invalid", invalid);
  if (key === "every") {
    const match = /^([1-9][0-9]{0,4})([mh])$/.exec(text);
    if (!match) throw refusal("schedule.invalid", invalid);
    const minutes = Number(match[1]) * (match[2] === "h" ? 60 : 1);
    if (minutes < MIN_SCHEDULE_MINUTES) throw refusal("schedule.too-often", `Action ${name} runs every ${text}, more often than every 5 minutes. Use "5m" or longer.`);
    if (minutes > MAX_SCHEDULE_MINUTES) throw refusal("schedule.too-rare", `Action ${name} runs every ${text}, less often than once a day. Use "daily" or a period of 24 hours or less.`);
    return { every: text };
  }
  if (key === "daily") {
    const match = /^([0-9]{2}):([0-9]{2})$/.exec(text);
    if (!match || Number(match[1]) > 23 || Number(match[2]) > 59) throw refusal("schedule.daily-invalid", `Action ${name} has an invalid daily time. Use HH:MM in UTC, from 00:00 to 23:59.`);
    return { daily: text };
  }
  throw refusal("schedule.invalid", invalid);
}

const MAX_GUARD_LENGTH = 200;

function parseGuard(name: string, kind: "query" | "mutation" | "signal", value: unknown): string | undefined {
  if (value === undefined) return undefined;
  if (kind !== "mutation") throw refusal("guard.not-mutation", `Action ${name} is a ${kind === "query" ? "query" : "signal action"}, so it cannot declare a guard. Declare it on a mutation.`);
  if (typeof value !== "string" || !value.trim() || [...value].length > MAX_GUARD_LENGTH || /[\u0000-\u001f\u007f]/.test(value)) {
    throw refusal("guard.invalid", `Action ${name} has an invalid guard. Use a message of 1 to ${MAX_GUARD_LENGTH} characters on one line.`);
  }
  return value;
}

const MAX_NOTIFY_SUBJECT = 120;
const MAX_NOTIFY_BODY = 2000;
const MAX_NOTIFY_CHANGES = 8;
const NOTIFY_COLUMN = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/;

function parseNotify(name: string, kind: "query" | "mutation" | "signal", bindings: ActionBinding[], value: unknown): NotifyDeclaration | undefined {
  if (value === undefined) return undefined;
  if (kind !== "mutation") throw refusal("notify.not-mutation", `Action ${name} is a ${kind === "query" ? "query" : "signal action"}, so it cannot declare notify. Declare it on a mutation.`);
  const record = value as Record<string, unknown> | null;
  if (!record || typeof record !== "object" || Array.isArray(record)
    || Object.keys(record).some((key) => !["to", "subject", "body", "changes"].includes(key))
    || typeof record.subject !== "string" || typeof record.body !== "string") {
    throw refusal("notify.invalid", `Action ${name} has an invalid notify declaration. Give "to", "subject", "body" and, to list changed rows, "changes", and nothing else.`);
  }
  const to = notifyRecipient(record.to);
  if (!to) throw refusal("notify.recipient-invalid", `Action ${name} has an invalid notify recipient. Use "owner", "actor" or {"column": "<name>"} for a column of account IDs.`);
  const changes = record.changes;
  if (changes !== undefined && (!Array.isArray(changes) || changes.length < 1 || changes.length > MAX_NOTIFY_CHANGES
    || changes.some((column, index) => typeof column !== "string" || !NOTIFY_COLUMN.test(column) || changes.indexOf(column) !== index))) {
    throw refusal("notify.changes-invalid", `Action ${name} has an invalid notify changes list. Name 1 to ${MAX_NOTIFY_CHANGES} columns of the changed table, each once, in letters, digits and underscores.`);
  }
  const { subject, body } = record;
  if (!subject.trim() || [...subject].length > MAX_NOTIFY_SUBJECT || /[\u0000-\u001f\u007f]/.test(subject)) {
    throw refusal("notify.subject-invalid", `Action ${name} has an invalid notify subject. Use 1 to ${MAX_NOTIFY_SUBJECT} characters on one line.`);
  }
  if (!body.trim() || [...body].length > MAX_NOTIFY_BODY || /[\u0000-\u0009\u000b-\u001f\u007f]/.test(body)) {
    throw refusal("notify.body-invalid", `Action ${name} has an invalid notify body. Use 1 to ${MAX_NOTIFY_BODY} characters, with line breaks and no other control characters.`);
  }
  const inputs = new Set(bindings.flatMap((binding) => binding.source === "input" ? [binding.key] : []));
  const inSubject = assertPlaceholders(name, "subject", subject, inputs);
  const inBody = assertPlaceholders(name, "body", body, inputs);
  if (inSubject.has("changes")) {
    throw refusal("notify.changes-in-subject", `Action ${name} puts {changes} in its notify subject. Put {changes} in the body, and {changes.count} in the subject.`);
  }
  if (inBody.has("changes") && changes === undefined) {
    throw refusal("notify.changes-undeclared", `Action ${name} uses {changes} in its notify body without a changes list. Name the columns to show in notify "changes".`);
  }
  return { to, ...(changes ? { changes: changes as string[] } : {}), subject, body };
}

function notifyRecipient(value: unknown): NotifyDeclaration["to"] | undefined {
  if (value === "owner" || value === "actor") return value;
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const record = value as Record<string, unknown>;
  const keys = Object.keys(record);
  if (keys.length !== 1 || typeof record.column !== "string" || !NOTIFY_COLUMN.test(record.column)) return undefined;
  return { column: record.column };
}

export function notifyReturningStatement(statement: string, columns: readonly string[]): string {
  const end = sqlTokens(statement).find((token) => token.kind === "symbol" && token.text === ";")?.start ?? statement.length;
  return `${statement.slice(0, end).trimEnd()}\nRETURNING ${columns.map((column) => `[${column}]`).join(", ")}`;
}

export function notifyColumnRefusal(name: string) {
  return refusal("notify.column-unknown", `Action ${name} names a notify column its statement cannot return. Name columns of the table the statement changes.`);
}

export function notifyReturning(notify: NotifyDeclaration | undefined): string[] {
  if (!notify) return [];
  const columns = [...(notify.changes ?? [])];
  if (typeof notify.to === "object" && !columns.includes(notify.to.column)) columns.push(notify.to.column);
  return columns;
}

const NOTIFY_PLACEHOLDERS = new Set(["actor.id", "kernel.now", "changes", "changes.count"]);

function assertPlaceholders(name: string, field: "subject" | "body", template: string, inputs: Set<string>): Set<string> {
  const named = new Set<string>();
  let rest = template;
  for (let open = rest.indexOf("{"); open >= 0; open = rest.indexOf("{")) {
    const close = rest.indexOf("}", open);
    if (close < 0) throw refusal("notify.placeholder-unclosed", `Action ${name} has an unclosed placeholder in its notify ${field}. Close it with "}".`);
    const token = rest.slice(open + 1, close);
    const known = NOTIFY_PLACEHOLDERS.has(token) || (token.startsWith("input.") && inputs.has(token.slice("input.".length)));
    if (!known) {
      throw refusal("notify.placeholder-unknown", `Action ${name} names an unknown placeholder {${token}} in its notify ${field}. Use {input.<key>} for one of its input bindings, {actor.id}, {kernel.now}, {changes} or {changes.count}.`);
    }
    named.add(token);
    rest = rest.slice(close + 1);
  }
  return named;
}

const SIGNAL_NAME = /^[a-z][a-z0-9]*(?:\.[a-z][a-z0-9]*)+$/;
const MAX_SIGNAL_PROPERTIES = 8;
const SIGNAL_ACTOR = "actor";

function parseSignal(name: string, kind: "query" | "mutation" | "signal", bindings: ActionBinding[], value: unknown): SignalDeclaration | undefined {
  if (value === undefined) {
    if (kind === "signal") throw refusal("signal.missing", `Action ${name} is a signal action, so it must declare a signal.`);
    return undefined;
  }
  if (kind === "query") {
    throw refusal("signal.on-query", `Action ${name} is a query, so it cannot declare a signal. Declare it on a mutation or on a "kind": "signal" action.`);
  }
  const invalid = `Action ${name} has an invalid signal declaration.`;
  if (!value || typeof value !== "object" || Array.isArray(value)) throw refusal("signal.invalid", invalid);
  const record = value as Record<string, unknown>;
  if (Object.keys(record).some((key) => key !== "name" && key !== "properties")) throw refusal("signal.invalid", invalid);
  if (typeof record.name !== "string") throw refusal("signal.invalid", invalid);
  if (record.name.length > 64 || !SIGNAL_NAME.test(record.name)) {
    throw refusal("signal.name-invalid", `Action ${name} names an invalid signal. Use dot-separated lowercase words, such as "order.placed", up to 64 characters.`);
  }
  const properties = record.properties === undefined ? [] : record.properties;
  if (!Array.isArray(properties) || properties.some((key) => typeof key !== "string")) throw refusal("signal.invalid", invalid);
  if (properties.length > MAX_SIGNAL_PROPERTIES) throw refusal("signal.properties-too-many", `Action ${name} names more than ${MAX_SIGNAL_PROPERTIES} signal properties.`);
  const inputs = new Set(bindings.flatMap((binding) => binding.source === "input" ? [binding.key] : []));
  const seen = new Set<string>();
  for (const key of properties as string[]) {
    if (seen.has(key)) throw refusal("signal.property-twice", `Action ${name} names signal property ${key} twice.`);
    if (key === SIGNAL_ACTOR && inputs.has(key)) {
      throw refusal("signal.property-actor-input", `Action ${name} names signal property actor, which records the caller's ID, and also has an input named actor. Rename the input.`);
    }
    if (key !== SIGNAL_ACTOR && !inputs.has(key)) throw refusal("signal.property-unbound", `Action ${name} names signal property ${key}, which is not one of its input bindings.`);
    seen.add(key);
  }
  return { name: record.name, properties: properties as string[] };
}

const HTTP_PATH = /^(\/[A-Za-z0-9._~-]+)+$/;
const RESERVED_SEGMENTS = new Set(["_konae", "oauth", ".well-known", "mcp"]);

function parseHttpBinding(name: string, kind: "query" | "mutation" | "signal", access: RuntimeActionAccess, value: unknown, bindings: ActionBinding[]): HttpBinding {
  if (kind === "signal") {
    throw refusal("signal.route", `Action ${name} is a signal action, so it takes no route. To record a signal from an HTTP route, declare the signal on a mutation with a POST route.`);
  }
  const invalid = `Action ${name} has an invalid http binding.`;
  if (!value || typeof value !== "object" || Array.isArray(value)) throw refusal("route.invalid", invalid);
  const record = value as Record<string, unknown>;
  if (Object.keys(record).some((key) => !["method", "path", "signature", "callers", "fields"].includes(key))) throw refusal("route.invalid", invalid);
  if (typeof record.path !== "string") throw refusal("route.invalid", invalid);
  if (!((record.method === "GET" && kind === "query") || (record.method === "POST" && kind === "mutation"))) {
    throw refusal("route.method-mismatch", `Action ${name} must bind GET for a query and POST for a mutation.`);
  }
  if (access !== "anonymous") {
    throw refusal("route.authenticated", `Action ${name} is authenticated, so it cannot declare http. Only anonymous actions answer on an HTTP route.`);
  }
  const path = record.path;
  const segments = path.split("/").slice(1);
  if (path.length > 200 || !HTTP_PATH.test(path) || segments.some((segment) => segment === "." || segment === "..")) {
    throw refusal("route.path-invalid", `Action ${name} has an invalid http path. Use a leading "/" and segments of letters, digits, ".", "_", "~" or "-", up to 200 characters.`);
  }
  if (RESERVED_SEGMENTS.has(segments[0].toLowerCase())) {
    throw refusal("route.path-reserved", `Action ${name} binds the reserved path ${path}. Paths under /_konae, /oauth, /.well-known and /mcp belong to the Kernel.`);
  }
  const binding: HttpBinding = { method: record.method, path };
  if (record.signature !== undefined) binding.signature = parseRouteSignature(name, record.method, record.signature);
  if (record.callers !== undefined) {
    const callers = record.callers;
    if (!Array.isArray(callers) || callers.length === 0 || new Set(callers).size !== callers.length
      || callers.some((caller) => !ROUTE_CALLERS.includes(caller as RouteCaller))) {
      throw refusal("route.callers-invalid", `Action ${name} has an invalid callers list. List one or more of "signature", "key" and "session", each once.`);
    }
    if (callers.includes("signature") && !binding.signature) {
      throw refusal("route.callers-no-signature", `Action ${name} lists "signature" among its callers but declares no signature.`);
    }
    if (binding.signature && !callers.includes("signature")) {
      throw refusal("route.callers-without-signature", `Action ${name} declares a signature, so its callers must include "signature".`);
    }
    binding.callers = callers as RouteCaller[];
  }
  if (record.fields !== undefined) {
    const inputs = new Set(bindings.flatMap((binding) => binding.source === "input" ? [binding.key] : []));
    binding.fields = parseRouteFields(name, record.method, inputs, record.fields);
  }
  return binding;
}

function assertDistinctRoutes(actions: Record<string, ServerActionDefinition>) {
  const seen = new Map<string, string>();
  for (const name of Object.keys(actions).sort()) {
    const http = actions[name].http;
    if (!http) continue;
    const route = `${http.method} ${http.path}`;
    const earlier = seen.get(route);
    if (earlier) throw refusal("route.duplicate", `Actions ${earlier} and ${name} both bind ${route}.`);
    seen.set(route, name);
  }
}

function parseBinding(actionName: string, index: number, value: unknown): ActionBinding {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw refusal("action.binding-invalid", `Invalid binding ${index} in ${actionName}.`);
  const binding = value as Record<string, unknown>;
  if (binding.nullable !== undefined && typeof binding.nullable !== "boolean" || binding.nullable === true && binding.source !== "input") {
    throw refusal("action.binding-nullable-invalid", `Action ${actionName} has an invalid nullable input binding.`);
  }
  if (binding.source === "input" && typeof binding.key === "string") {
    const nullable = typeof binding.nullable === "boolean" ? binding.nullable : undefined;
    if (binding.type === "string") {
      const maxLength = binding.maxLength === undefined ? 10_000 : binding.maxLength;
      if (typeof maxLength !== "number" || !Number.isInteger(maxLength) || maxLength < 1 || maxLength > 100_000) throw refusal("action.max-length-invalid", `Invalid maxLength in ${actionName}.`);
      return { source: "input", key: binding.key, type: "string", maxLength, ...(nullable === undefined ? {} : { nullable }) };
    }
    if (binding.type === "number" || binding.type === "boolean") return { source: "input", key: binding.key, type: binding.type, ...(nullable === undefined ? {} : { nullable }) };
  }
  if (binding.source === "actor" && binding.field === "id") return { source: "actor", field: "id" };
  if (binding.source === "kernel" && binding.field === "now") return { source: "kernel", field: "now" };
  if (binding.source === "literal" && (binding.value === undefined || binding.value === null || typeof binding.value === "string" || typeof binding.value === "number")) {
    return { source: "literal", value: binding.value ?? null };
  }
  throw refusal("action.binding-invalid", `Invalid binding ${index} in ${actionName}.`);
}

function resolveBinding(binding: ActionBinding, input: Record<string, unknown>, context: ResolveContext) {
  if (binding.source === "literal") return binding.value;
  if (binding.source === "kernel") return context.now ?? Date.now();
  if (binding.source === "actor") {
    if (!context.actorId) throw new Error("This action requires an authenticated actor.");
    return context.actorId;
  }
  const value = input[binding.key];
  if (binding.nullable && (value === undefined || value === null)) return null;
  if (value === undefined) throw new Error(`Missing action input: ${binding.key}`);
  if (binding.type === "string") {
    if (typeof value !== "string" || !value.trim()) throw new Error(`${binding.key} must be a non-empty string.`);
    if (value.length > (binding.maxLength ?? 10_000)) throw new Error(`${binding.key} is too long.`);
    return value;
  }
  if (binding.type === "number") {
    if (typeof value !== "number" || !Number.isFinite(value)) throw new Error(`${binding.key} must be a number.`);
    return value;
  }
  if (typeof value !== "boolean") throw new Error(`${binding.key} must be a boolean.`);
  return value ? 1 : 0;
}
