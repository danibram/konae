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

const text = (rules: Pick<JsonSchema, "minLength" | "maxLength" | "pattern"> = {}): JsonSchema => ({ type: "string", ...rules });
const flag = (): JsonSchema => ({ type: "boolean" });
const positiveInteger = (): JsonSchema => ({ type: "integer", minimum: 1 });
const ref = (name: string): JsonSchema => ({ $ref: `#/$defs/${name}` });
const literal = (value: string | number | boolean): JsonSchema => ({ const: value });
const choice = (...values: string[]): JsonSchema => ({ enum: values });
const oneOf = (...variants: JsonSchema[]): JsonSchema => ({ oneOf: variants });
const mapOf = (items: JsonSchema): JsonSchema => ({ type: "object", additionalProperties: items });

function arrayOf(items: JsonSchema, limits: Pick<JsonSchema, "minItems" | "maxItems" | "uniqueItems"> = {}): JsonSchema {
  return { type: "array", ...limits, items };
}

function closedObject<Fields extends Record<string, JsonSchema>>(properties: Fields, optional: (keyof Fields & string)[] = []) {
  const optionalKeys = new Set<string>(optional);
  const required = Object.keys(properties).filter(key => !optionalKeys.has(key));
  return { type: "object", required, additionalProperties: false, properties };
}

const searchIdentifier = "^[a-z][a-z0-9_]{0,62}$";

export const actionContractSchema: JsonSchema = {
  $schema: "https://json-schema.org/draft/2020-12/schema",
  title: "Konae Action Contract",
  description: "Every Server Action of one Capsule: inputs, output shape, callers, HTTP binding, errors and limits. Generated from actions.json and schema.sql by src/lib/action-contract.ts.",
  ...closedObject({
    $schema: text(),
    format: literal("konae-action-contract"),
    version: literal(1),
    project: closedObject({ id: text(), name: text() }),
    errors: arrayOf(ref("error")),
    actions: arrayOf(ref("action"), { maxItems: 50 }),
    notes: arrayOf(text()),
  }, ["$schema", "project"]),
  $defs: {
    action: closedObject({
      name: text(),
      kind: choice("query", "mutation", "signal", "call"),
      access: choice("anonymous", "authenticated"),
      actorBound: flag(),
      inputs: arrayOf(ref("input")),
      output: oneOf(ref("rows"), ref("changes"), ref("signal"), ref("queued")),
      signal: closedObject({ name: text(), properties: arrayOf(text()) }),
      guard: text({ minLength: 1, maxLength: 200 }),
      notify: closedObject({
        to: choice("owner", "actor"),
        subject: text({ minLength: 1, maxLength: 120 }),
        body: text({ minLength: 1, maxLength: 2000 }),
      }),
      schedule: oneOf(
        closedObject({ every: text({ pattern: "^[1-9][0-9]{0,4}[mh]$" }) }),
        closedObject({ daily: text({ pattern: "^([01][0-9]|2[0-3]):[0-5][0-9]$" }) }),
      ),
      call: ref("call"),
      search: closedObject({
        table: text({ pattern: searchIdentifier }),
        columns: arrayOf(text({ pattern: searchIdentifier }), { minItems: 1, maxItems: 8, uniqueItems: true }),
        input: text(),
      }),
      thenOf: text(),
      page: {
        type: "object", additionalProperties: false, required: ["path", "file"],
        properties: { path: text(), file: text(), list: text() },
      },
      runtime: closedObject({
        endpoint: text(),
        tool: text(),
        sdk: text(),
        callers: arrayOf(ref("caller")),
      }),
      http: ref("http"),
      errors: arrayOf(ref("error")),
      limits: ref("limits"),
      statement: text(),
      bindings: arrayOf(ref("binding")),
    }, ["signal", "guard", "notify", "schedule", "call", "search", "thenOf", "page", "http"]),
    input: closedObject({
      key: text(),
      type: choice("string", "number", "boolean"),
      required: flag(),
      nullable: flag(),
      maxLength: positiveInteger(),
    }, ["maxLength"]),
    column: closedObject({
      name: text(),
      type: choice("integer", "real", "text", "blob", "numeric", "any", "unknown"),
      nullable: { type: ["boolean", "null"] },
      from: closedObject({ table: text(), column: text() }),
    }, ["from"]),
    rows: closedObject({
      kind: literal("rows"),
      columns: arrayOf(ref("column")),
      unnamed: arrayOf(closedObject({ expression: text() })),
    }),
    changes: closedObject({
      kind: literal("changes"),
      fields: arrayOf(choice("changes", "lastInsertId"), { minItems: 2, maxItems: 2 }),
    }),
    signal: closedObject({ kind: literal("signal"), signal: text() }),
    queued: closedObject({
      kind: literal("queued"),
      fields: arrayOf(choice("callId", "queued"), { minItems: 2, maxItems: 2 }),
    }),
    call: closedObject({
      method: choice("GET", "POST"),
      url: text(),
      body: mapOf(oneOf(text(), closedObject({ value: { type: ["string", "number", "boolean", "null"] } }))),
      auth: oneOf(
        closedObject({ secret: text(), header: text(), scheme: text() }),
        closedObject({ key: text() }),
      ),
      then: closedObject({ action: text(), inputs: mapOf(text()) }),
      answer: text(),
    }, ["auth", "then"]),
    caller: closedObject({
      kind: choice("visitor", "person", "service"),
      proof: text(),
      actor: choice("none", "user id", "key id"),
    }),
    http: closedObject({
      method: choice("GET", "POST"),
      path: text(),
      input: text(),
      signature: closedObject({
        scheme: choice("konae", "hmac-body", "timestamped", "svix"),
        header: text(),
        headers: arrayOf(text(), { minItems: 1 }),
        secret: text(),
        format: text(),
        windowSeconds: { type: ["integer", "null"], minimum: 1 },
        acceptedOnce: literal(true),
        replay: text(),
        algorithm: choice("sha256", "sha1"),
        encoding: choice("hex", "base64"),
        prefix: text(),
        tag: text(),
      }, ["algorithm", "encoding", "prefix", "tag"]),
      fields: { type: "object", minProperties: 1, additionalProperties: text() },
      callers: arrayOf(ref("caller"), { minItems: 1, maxItems: 3 }),
      declaredCallers: arrayOf(choice("signature", "key", "session"), { minItems: 1, maxItems: 3, uniqueItems: true }),
      onlyDoor: choice("always", "on a private Deployment"),
    }, ["signature", "fields", "declaredCallers"]),
    error: closedObject({
      message: text(),
      when: text(),
      via: choice("runtime", "http", "both"),
      status: { type: "integer", minimum: 100 },
    }, ["status"]),
    limits: closedObject({
      limit: { type: ["integer", "null"], minimum: 0 },
      bound: choice("limit", "single-row", "none"),
      maxRows: positiveInteger(),
      maxResultBytes: positiveInteger(),
      statementSeconds: positiveInteger(),
      rate: arrayOf(closedObject({ caller: text(), calls: positiveInteger(), seconds: positiveInteger() })),
      maxRequestBytes: positiveInteger(),
    }, ["maxRequestBytes"]),
    binding: oneOf(
      closedObject({ source: literal("input"), key: text() }),
      closedObject({ source: literal("actor"), field: choice("id", "role") }),
      closedObject({ source: literal("kernel"), field: literal("now") }),
      closedObject({ source: literal("literal"), value: { type: ["string", "number", "null"] } }),
    ),
  },
};
