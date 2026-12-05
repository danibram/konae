import type { ServerActionDefinition } from "./actions";
import type { FunctionsManifest } from "./functions";
import type { parseFtpsDeclaration } from "./ftps";

export type FileIntakeConsumer = { id: string; source: string; input?: Record<string, unknown> } &
  ({ action: string; function?: never } | { function: string; action?: never });
export type FileIntakeDeclaration = { version: number; sources: Array<{ id: string; version: number; replay?: string; email?: string }>; consumers: FileIntakeConsumer[] };

const idPattern = /^[A-Za-z0-9_-]{1,64}$/;

export function validateFileIntake(value: unknown): FileIntakeDeclaration {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("file-intake.json must be an object.");
  const declaration = value as Partial<FileIntakeDeclaration>;
  if (declaration.version !== 1) throw new Error("file-intake.json version must be 1.");
  if (!Array.isArray(declaration.sources) || declaration.sources.length > 32 || (declaration.sources.length === 0 &&
      !(Array.isArray(declaration.consumers) && declaration.consumers.some((consumer) =>
        typeof consumer?.function === "string" && typeof consumer.source === "string" && consumer.source.startsWith("ftps:"))))) {
    throw new Error("file-intake.json must declare between 1 and 32 sources.");
  }
  if (!Array.isArray(declaration.consumers) || declaration.consumers.length > 32) throw new Error("file-intake.json may declare at most 32 consumers.");
  const sources = new Set<string>();
  const emailAddresses = new Set<string>();
  for (const source of declaration.sources) {
    if (!source || !idPattern.test(source.id)) throw new Error("File intake source ID must use 1 to 64 ASCII letters, digits, '_' or '-'.");
    if (source.version !== 1) throw new Error(`File intake source ${source.id} version must be 1.`);
    if (source.replay && source.replay !== "delivery-key-or-current-path-sha256") throw new Error(`File intake source ${source.id} has an unsupported replay rule.`);
    if (source.email !== undefined && source.email !== null) {
      if (typeof source.email !== "string") throw new Error("file-intake.json is not valid JSON.");
      if (!/^[a-z0-9-]{1,24}$/.test(source.email)) {
        throw new Error(`File intake source ${source.id} email must use 1 to 24 lowercase ASCII letters, digits or hyphens.`);
      }
      if (emailAddresses.has(source.email)) throw new Error(`File intake email address ${source.email} is declared twice.`);
      emailAddresses.add(source.email);
      const consumers = declaration.consumers.filter((consumer) => consumer?.source === source.id);
      if (consumers.length !== 1 || typeof consumers[0].function !== "string" || consumers[0].action != null) {
        throw new Error(`File intake email source ${source.id} must have exactly one Function consumer.`);
      }
    }
    if (sources.has(source.id)) throw new Error(`file-intake.json declares source ${source.id} twice.`);
    sources.add(source.id);
  }
  const consumerIds = new Set<string>();
  const consumers: FileIntakeConsumer[] = [];
  for (const consumer of declaration.consumers) {
    if (!consumer || !idPattern.test(consumer.id)) throw new Error("File intake consumer ID must use 1 to 64 ASCII letters, digits, '_' or '-'.");
    const destination = typeof consumer.source === "string" && consumer.source.startsWith("ftps:");
    const source = destination ? consumer.source.slice(5) : consumer.source;
    if (typeof source !== "string" || !idPattern.test(source)) throw new Error("File intake source ID must use 1 to 64 ASCII letters, digits, '_' or '-'.");
    const action = consumer.action ?? undefined;
    const target = consumer.function ?? undefined;
    if (destination && target === undefined) throw new Error(`File intake consumer ${consumer.id} must name a Function for an FTPS destination.`);
    if (!destination && !sources.has(source)) throw new Error(`File intake consumer ${consumer.id} names undeclared source ${source}.`);
    if ((action === undefined) === (target === undefined)) {
      throw new Error(`File intake consumer ${consumer.id} must declare exactly one of action or function.`);
    }
    if (action !== undefined && (typeof action !== "string" || action.length > 128 || !/^[A-Za-z0-9_-]{1,64}\.[A-Za-z0-9_-]{1,64}$/.test(action))) {
      throw new Error(`File intake consumer ${consumer.id} must name a declared mutation action.`);
    }
    if (target !== undefined && (typeof target !== "string" || !/^[A-Za-z][A-Za-z0-9_-]{0,63}$/.test(target))) {
      throw new Error(`File intake consumer ${consumer.id} must name a Function with access scheduled in functions.json. Check ${target}.`);
    }
    if (consumerIds.has(consumer.id)) throw new Error(`file-intake.json declares consumer ${consumer.id} twice.`);
    if (consumer.input !== undefined && (!consumer.input || typeof consumer.input !== "object" || Array.isArray(consumer.input))) throw new Error("File intake consumer input must be an object.");
    if (target !== undefined && Object.keys(consumer.input ?? {}).length > 0) {
      throw new Error(`File intake consumer ${consumer.id} cannot set input for a Function.`);
    }
    consumerIds.add(consumer.id);
    const input = { id: consumer.id, source: consumer.source, input: consumer.input };
    if (action !== undefined) consumers.push({ ...input, action });
    else if (target !== undefined) consumers.push({ ...input, function: target });
  }
  return { version: declaration.version, sources: declaration.sources, consumers };
}

export function validateFileIntakeConsumers(declaration: FileIntakeDeclaration, actions: Record<string, ServerActionDefinition>): void {
  for (const consumer of declaration.consumers) {
    if (consumer.action === undefined) continue;
    const action = actions[consumer.action];
    if (!action) throw new Error(`File intake consumer ${consumer.id} names missing action ${consumer.action}.`);
    if (action.kind !== "mutation") throw new Error(`File intake consumer ${consumer.id} action ${consumer.action} must be a mutation.`);
    if (action.guard || action.issue || action.notify || action.signal) {
      throw new Error(`File intake consumer ${consumer.id} action cannot declare guard, issue, notify or signal.`);
    }
    if ((action.bindings ?? []).some((binding) => binding.source === "actor")) throw new Error(`File intake consumer ${consumer.id} action cannot bind a human actor.`);
    const allowed = new Set((action.bindings ?? []).filter((binding) => binding.source === "input").map((binding) => binding.key));
    if (Object.keys(consumer.input ?? {}).some((key) => ["versionId", "sourceId", "path", "sha256", "size"].includes(key))) throw new Error(`File intake consumer ${consumer.id} input uses a reserved version field.`);
    if (Object.keys(consumer.input ?? {}).some((key) => !allowed.has(key))) throw new Error(`File intake consumer ${consumer.id} input has an undeclared action field.`);
    for (const binding of (action.bindings ?? []).filter((item) => item.source === "input")) {
      if (binding.key && !binding.nullable && !(binding.key in (consumer.input ?? {})) && !["versionId", "sourceId", "path", "sha256", "size"].includes(binding.key)) {
        throw new Error(`File intake consumer ${consumer.id} does not supply action input ${binding.key}.`);
      }
    }
  }
}

export function validateFileIntakeFunctions(
  declaration: FileIntakeDeclaration,
  functions: FunctionsManifest | undefined,
  ftps: ReturnType<typeof parseFtpsDeclaration> | undefined,
): void {
  for (const consumer of declaration.consumers) {
    const name = consumer.function;
    if (name === undefined) continue;
    if (!functions || !Object.hasOwn(functions.functions, name) || functions.functions[name].access !== "scheduled") {
      throw new Error(`File intake consumer ${consumer.id} must name a Function with access scheduled in functions.json. Check ${name}.`);
    }
    if (consumer.source.startsWith("ftps:")) {
      const id = consumer.source.slice(5);
      if (!ftps || !Object.hasOwn(ftps.destinations, id) || ftps.destinations[id].kind !== "device") {
        throw new Error(`File intake consumer ${consumer.id} must name an FTPS device destination. Check ${id}.`);
      }
    }
  }
}
