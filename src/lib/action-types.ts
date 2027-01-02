import type { ActionContract, ContractAction, ContractColumn, ContractInput, ContractOutput } from "./action-contract";
import type { FunctionDefinition, FunctionsManifest } from "../kernel/functions";

export const ACTION_TYPES_FILE = "actions.d.ts";

export function renderActionTypes(contract: ActionContract): string {
  const callable = contract.actions.filter(callableFromPage);
  const lines = [
    "// Generated from actions.json and schema.sql. Do not edit it, because konae dev, konae contract and the export write it again.",
    "// It types miniapp.actions.call by action name, input and the columns a query returns.",
    "",
    "export interface KonaeActions {",
    ...callable.flatMap((action) => [
      `  /** ${action.kind}, ${action.access}${action.actorBound ? ", needs a signed-in caller" : ""}. */`,
      `  ${JSON.stringify(action.name)}: {`,
      `    input: ${inputType(action.inputs)};`,
      `    output: ${outputType(action.output)};`,
      "  };",
    ]),
    "}",
    "",
    "type KonaeInput<Name extends keyof KonaeActions> = KonaeActions[Name][\"input\"];",
    "type KonaeInputArgument<Name extends keyof KonaeActions> = {} extends KonaeInput<Name> ? [input?: KonaeInput<Name>] : [input: KonaeInput<Name>];",
    "",
    "export interface KonaeMiniapp {",
    "  actions: {",
    "    call<Name extends keyof KonaeActions>(name: Name, ...input: KonaeInputArgument<Name>): Promise<KonaeActions[Name][\"output\"]>;",
    "  };",
    "  [module: string]: any;",
    "}",
    "", "declare global {", "  var miniapp: KonaeMiniapp;", "}", ""];
  return lines.join("\n");
}

export function renderFunctionContextTypes(contract: ActionContract, manifest: FunctionsManifest): string {
  const actions = new Map(contract.actions.map((action) => [action.name, action]));
  const functions = Object.entries(manifest.functions);
  const functionsWith = (operation: NonNullable<FunctionDefinition["operations"]>[number]) =>
    functions.filter(([, fn]) => fn.operations?.includes(operation)).map(([name]) => JSON.stringify(name));
  const filesOpen = functionsWith("files.open");
  const filesSave = functionsWith("files.save");
  const hasFiles = filesOpen.length > 0 || filesSave.length > 0;
  const withDocuments = functionsWith("documents.render");
  const documentTypes = withDocuments.length === 0 ? [] : [
    "  export interface FunctionDocuments {",
    "    render(template: string, snapshot: Record<string, unknown>, options?: { name?: string; resources?: Record<string, string> }): Promise<FunctionFile>;",
    "  }",
    `  type FunctionsWithDocuments = ${withDocuments.join(" | ")};`,
  ];
  const withOcr = functionsWith("ocr.scan");
  const ocrTypes = withOcr.length === 0 ? [] : [
    "  export interface FunctionOcr {",
    "    scan(range: { id: string; first: number; last: number }, options?: { language?: string }): Promise<{ version: 1; total: number; pages: { page: number; method: 'native' | 'ocr'; status: 'empty' | 'ok'; text: string }[] } | null>;",
    "    scan(id: string, options?: { language?: string }): Promise<string | null>;",
    "  }",
    `  type FunctionsWithOcr = ${withOcr.join(" | ")};`,
  ];
  const clients = [
    ...(hasFiles ? ["(Name extends FunctionsWithFilesOpen | FunctionsWithFilesSave ? { readonly files: FilesFor<Name> } : Record<never, never>)"] : []),
    ...(withOcr.length ? ["(Name extends FunctionsWithOcr ? { readonly ocr: FunctionOcr } : Record<never, never>)"] : []),
    ...(withDocuments.length ? ["(Name extends FunctionsWithDocuments ? { readonly documents: FunctionDocuments } : Record<never, never>)"] : []),
  ];
  const filesTypes = !hasFiles && withDocuments.length === 0 ? [] : [
    "  export interface FunctionFileMetadata {",
    "    readonly id: string;",
    "    readonly name: string;",
    "    readonly type: string;",
    "    readonly size: number;",
    "    readonly folder?: string;",
    "  }",
    "  export interface FunctionFile extends FunctionFileMetadata {",
    "    readonly body: ReadableStream<Uint8Array>;",
    "  }",
    "  export type FunctionFileSaveOptions = { idempotencyKey: string; type?: string } & (",
    '    | { folder?: string; visibility?: "private" | "public" | "app-users"; to?: never; input?: never }',
    "    | { to: string; input: Record<string, string | number | boolean | null>; folder?: never; visibility?: never }",
    "  );",
    "  export interface FunctionFiles {",
    "    open(id: string): Promise<FunctionFile | null>;",
    "    save(name: string, content: string | Uint8Array | ReadableStream<Uint8Array>, options: FunctionFileSaveOptions): Promise<FunctionFileMetadata>;",
    "  }",
    `  type FunctionsWithFilesOpen = ${filesOpen.join(" | ") || "never"};`,
    `  type FunctionsWithFilesSave = ${filesSave.join(" | ") || "never"};`,
    "  type FilesFor<Name> = Pick<FunctionFiles,",
    '    (Name extends FunctionsWithFilesOpen ? "open" : never) | (Name extends FunctionsWithFilesSave ? "save" : never)>;',
  ];
  const lines = [
    "// Generated from functions.json, actions.json and schema.sql. Do not edit.",
    "",
    'declare module "konae:functions" {',
    '  export interface EmailEvent {',
    '    readonly type: "email";',
    '    readonly email: {',
    '      readonly id: string;',
    '      readonly from: string;',
    '      readonly to: readonly string[];',
    '      readonly messageId: string | null;',
    '      readonly subject: string;',
    '      readonly headers: Readonly<Record<string, readonly string[]>>;',
    '      readonly text: string | null;',
    '      readonly html: string | null;',
    '      readonly receivedAt: number;',
    '      readonly authentication: { readonly spf: "unverified"; readonly dkim: "unverified"; readonly dmarc: "unverified" };',
    '      readonly attachments: readonly { readonly id: string; readonly name: string; readonly contentType: string; readonly size: number }[];',
    '    };',
    '  }',
    "  export interface FunctionActionsByName {",
    ...functions.map(([functionName, definition]) => {
      const callable = definition.actions.flatMap((name) => {
        const action = actions.get(name);
        return action && (callableFromPage(action) || definition.access === "scheduled" && action.access === "scheduled") ? [action] : [];
      });
      const argumentBranches = callable.map((action) => `Name extends ${JSON.stringify(action.name)} ? ${inputArgumentType(action.inputs)} : `).join("") + "never";
      const outputBranches = callable.map((action) => `Name extends ${JSON.stringify(action.name)} ? ${outputType(action.output)} : `).join("") + "never";
      const call = callable.length
        ? `call<Name extends ${callable.map((action) => JSON.stringify(action.name)).join(" | ")}>(name: Name, ...input: ${argumentBranches}): Promise<${outputBranches}>;`
        : 'call(name: never): Promise<never>;';
      return `    ${JSON.stringify(functionName)}: { ${call} };`;
    }),
    "  }",
    ...filesTypes,
    ...ocrTypes,
    ...documentTypes,
    "  export type FunctionContext<Name extends keyof FunctionActionsByName> = {",
    "    readonly actor: { readonly userId: string | null };",
    "    readonly actions: FunctionActionsByName[Name];",
    `  }${clients.length ? " & " + clients.join(" & ") : ""};`,
    "}",
    "",
    'declare module "konae:actions" {',
    '  import type { FunctionContext, FunctionActionsByName } from "konae:functions";',
    '  export type * from "konae:functions";',
    "  export function actions<Name extends keyof FunctionActionsByName>(context: FunctionContext<Name>): FunctionContext<Name>[\"actions\"];",
    "}", ""];
  return lines.join("\n");
}

function inputArgumentType(inputs: ContractInput[]): string {
  return inputs.length === 0 ? "[input?: Record<string, never>]" : `[input: ${inputType(inputs)}]`;
}

function callableFromPage(action: ContractAction): boolean {
  return action.access !== "scheduled" && !action.schedule && !action.thenOf && action.http?.onlyDoor !== "always";
}

function inputType(inputs: ContractInput[]): string {
  if (inputs.length === 0) return "Record<string, never>";
  const scalar = { string: "string", number: "number", boolean: "boolean" } as const;
  return `{ ${inputs.map((input) => input.required
    ? `${JSON.stringify(input.key)}: ${scalar[input.type]}${input.nullable ? " | null" : ""}`
    : `${JSON.stringify(input.key)}?: ${scalar[input.type]}${input.nullable ? " | null" : ""}`).join("; ")} }`;
}

function outputType(output: ContractOutput): string {
  switch (output.kind) {
    case "rows": return `Array<{ ${output.columns.map((column) => `${JSON.stringify(column.name)}: ${columnType(column)}`).join("; ")} }>`;
    case "changes": return "{ changes: number; lastInsertId: number }";
    case "signal": return "{ recorded: true }";
    case "queued": return "{ callId: string; queued: true }";
  }
}

function columnType(column: ContractColumn): string {
  const types: Record<ContractColumn["type"], string> = { integer: "number", real: "number", numeric: "number", text: "string", blob: "string", any: "any", unknown: "any" };
  const type = types[column.type];
  return type !== "any" && column.nullable !== false ? `${type} | null` : type;
}
