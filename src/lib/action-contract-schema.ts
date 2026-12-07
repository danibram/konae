import type { NotifyDeclaration, PageBinding } from "../kernel/actions";
import {
  bool as flag, int, lit as literal, map as mapOf, obj, oneOf as enumeration, opt, str as text, unsafe,
  type Properties, type Schema, type Static, type StaticObject,
} from "@earendil-works/pi-schema";

export type JsonSchema = {
  $schema?: string;
  title?: string;
  description?: string;
  $ref?: string;
  $defs?: Record<string, JsonSchema>;
  type?: string | string[];
  const?: unknown;
  enum?: unknown[];
  properties?: Record<string, JsonSchema>;
  required?: string[];
  additionalProperties?: boolean | JsonSchema;
  items?: JsonSchema;
  minimum?: number;
  minLength?: number;
  maxLength?: number;
  pattern?: string;
  minProperties?: number;
  minItems?: number;
  maxItems?: number;
  uniqueItems?: boolean;
  oneOf?: JsonSchema[];
};

const positiveInteger = () => int({ minimum: 1 });
const ref = <T>(name: string, _schema: Schema<T>) => unsafe<T>({ $ref: `#/$defs/${name}` });
const choice = <const Values extends string[]>(...values: Values) => enumeration(values);
const oneOf = <const Variants extends Schema[]>(...variants: Variants) => unsafe<Static<Variants[number]>>({ oneOf: variants });

function arrayOf<T>(items: Schema<T>, limits: Pick<JsonSchema, "minItems" | "maxItems" | "uniqueItems"> = {}) {
  return unsafe<T[]>({ type: "array", ...limits, items });
}

function closedObject<const Fields extends Properties>(fields: Fields) {
  const { type, required, additionalProperties, properties } = obj(fields);
  return unsafe<StaticObject<Fields>>({ type, required, additionalProperties, properties });
}

function describeContract() {
  const searchIdentifier = "^[a-z][a-z0-9_]{0,62}$";

  const input = closedObject({
    key: text(),
    type: choice("string", "number", "boolean"),
    required: flag(),
    nullable: flag(),
    maxLength: opt(positiveInteger()),
  });

  const column = closedObject({
    name: text(),
    type: choice("integer", "real", "text", "blob", "numeric", "any", "unknown"),
    nullable: unsafe<boolean | null>({ type: ["boolean", "null"] }),
    from: opt(closedObject({ table: text(), column: text() })),
  });

  const call = closedObject({
    method: choice("GET", "POST"),
    url: text(),
    body: mapOf(oneOf(text(), closedObject({ value: unsafe<string | number | boolean | null>({ type: ["string", "number", "boolean", "null"] }) }))),
    auth: opt(oneOf(
      closedObject({ secret: text(), header: text(), scheme: text() }),
      closedObject({ key: text() }),
    )),
    then: opt(closedObject({ action: text(), inputs: mapOf(text()) })),
    answer: text(),
  });

  const caller = closedObject({
    kind: choice("visitor", "person", "service"),
    proof: text(),
    actor: choice("none", "user id", "key id"),
  });

  const http = closedObject({
    method: choice("GET", "POST"),
    path: text(),
    input: text(),
    signature: opt(closedObject({
      scheme: choice("konae", "hmac-body", "timestamped", "svix"),
      header: text(),
      headers: arrayOf(text(), { minItems: 1 }),
      secret: text(),
      format: text(),
      windowSeconds: unsafe<number | null>({ type: ["integer", "null"], minimum: 1 }),
      acceptedOnce: literal(true),
      replay: text(),
      algorithm: opt(choice("sha256", "sha1")),
      encoding: opt(choice("hex", "base64")),
      prefix: opt(text()),
      tag: opt(text()),
    })),
    fields: opt(unsafe<Record<string, string>>({ type: "object", minProperties: 1, additionalProperties: text() })),
    callers: arrayOf(ref("caller", caller), { minItems: 1, maxItems: 3 }),
    declaredCallers: opt(arrayOf(choice("signature", "key", "session"), { minItems: 1, maxItems: 3, uniqueItems: true })),
    onlyDoor: choice("always", "on a private Deployment"),
  });

  const error = closedObject({
    message: text(),
    when: text(),
    via: choice("runtime", "http", "both"),
    status: opt(int({ minimum: 100 })),
  });

  const limits = closedObject({
    limit: unsafe<number | null>({ type: ["integer", "null"], minimum: 0 }),
    bound: choice("limit", "single-row", "none"),
    maxRows: positiveInteger(),
    maxResultBytes: positiveInteger(),
    statementSeconds: positiveInteger(),
    rate: arrayOf(closedObject({ caller: text(), calls: positiveInteger(), seconds: positiveInteger() })),
    maxRequestBytes: opt(positiveInteger()),
  });

  const binding = oneOf(
    closedObject({ source: literal("input"), key: text() }),
    closedObject({ source: literal("actor"), field: choice("id", "role") }),
    closedObject({ source: literal("kernel"), field: literal("now") }),
    closedObject({ source: literal("literal"), value: unsafe<string | number | null>({ type: ["string", "number", "null"] }) }),
  );

  const rows = closedObject({
    kind: literal("rows"),
    columns: arrayOf(ref("column", column)),
    unnamed: arrayOf(closedObject({ expression: text() })),
  });
  const changes = closedObject({
    kind: literal("changes"),
    fields: unsafe<["changes", "lastInsertId"]>(arrayOf(choice("changes", "lastInsertId"), { minItems: 2, maxItems: 2 })),
  });
  const signal = closedObject({ kind: literal("signal"), signal: text() });
  const queued = closedObject({
    kind: literal("queued"),
    fields: unsafe<["callId", "queued"]>(arrayOf(choice("callId", "queued"), { minItems: 2, maxItems: 2 })),
  });

  // The published schema keeps its original access and notice fields.
  const action = closedObject({
    name: text(),
    kind: choice("query", "mutation", "signal", "call"),
    access: unsafe<"anonymous" | "authenticated" | "scheduled">(choice("anonymous", "authenticated")),
    actorBound: flag(),
    inputs: arrayOf(ref("input", input)),
    output: oneOf(ref("rows", rows), ref("changes", changes), ref("signal", signal), ref("queued", queued)),
    signal: opt(closedObject({ name: text(), properties: arrayOf(text()) })),
    guard: opt(text({ minLength: 1, maxLength: 200 })),
    notify: opt(unsafe<NotifyDeclaration>(closedObject({
      to: choice("owner", "actor"),
      subject: text({ minLength: 1, maxLength: 120 }),
      body: text({ minLength: 1, maxLength: 2000 }),
    }))),
    schedule: opt(oneOf(
      closedObject({ every: text({ pattern: "^[1-9][0-9]{0,4}[mh]$" }) }),
      closedObject({ daily: text({ pattern: "^([01][0-9]|2[0-3]):[0-5][0-9]$" }) }),
    )),
    call: opt(ref("call", call)),
    search: opt(closedObject({
      table: text({ pattern: searchIdentifier }),
      columns: arrayOf(text({ pattern: searchIdentifier }), { minItems: 1, maxItems: 8, uniqueItems: true }),
      input: text(),
    })),
    thenOf: opt(text()),
    page: opt(unsafe<PageBinding>({
      type: "object", additionalProperties: false, required: ["path", "file"],
      properties: { path: text(), file: text(), list: text() },
    })),
    runtime: closedObject({
      endpoint: text(),
      tool: text(),
      sdk: text(),
      callers: arrayOf(ref("caller", caller)),
    }),
    http: opt(ref("http", http)),
    errors: arrayOf(ref("error", error)),
    limits: ref("limits", limits),
    statement: text(),
    bindings: arrayOf(ref("binding", binding)),
  });

  const contract = closedObject({
    $schema: opt(text()),
    format: literal("konae-action-contract"),
    version: literal(1),
    project: opt(closedObject({ id: text(), name: text() })),
    errors: arrayOf(ref("error", error)),
    actions: arrayOf(ref("action", action), { maxItems: 50 }),
    notes: arrayOf(text()),
  });

  return {
    $schema: "https://json-schema.org/draft/2020-12/schema",
    title: "Konae Action Contract",
    description: "Every Server Action of one Capsule: inputs, output shape, callers, HTTP binding, errors and limits. Generated from actions.json and schema.sql by src/lib/action-contract.ts.",
    ...contract,
    $defs: {
      action,
      input,
      column,
      rows,
      changes,
      signal,
      queued,
      call,
      caller,
      http,
      error,
      limits,
      binding,
    },
  };
}

type ContractDefinitions = ReturnType<typeof describeContract>["$defs"];
export type ContractOutput = Static<ContractDefinitions["action"]>["output"];
export type ContractAction = Static<ContractDefinitions["action"]>;
export type ActionContract = Omit<Static<ReturnType<typeof describeContract>>, "$schema">;
export type ContractInput = Static<ContractDefinitions["input"]>;
export type ContractColumn = Static<ContractDefinitions["column"]>;
export type ContractCall = Static<ContractDefinitions["call"]>;
export type ContractCaller = Static<ContractDefinitions["caller"]>;
export type ContractHttp = Static<ContractDefinitions["http"]>;
export type ContractError = Static<ContractDefinitions["error"]>;
export type ContractLimits = Static<ContractDefinitions["limits"]>;
export type ContractBinding = Static<ContractDefinitions["binding"]>;

export const actionContractSchema = /* @__PURE__ */ describeContract() as JsonSchema;
