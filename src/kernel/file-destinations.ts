import { isRecord } from "../lib/records";
import type { ServerActionProgram } from "./actions";
import { refusal } from "./refusal";

type Destination = { upload: string; read: string; retain?: boolean };
const invalidDeclaration = () => refusal(
  "files.destination-invalid",
  "files.json must declare version 1 and between 1 and 32 named destinations with an upload and a read query.");

export function parseFileDestinations(source: string): Map<string, Destination> {
  if (new TextEncoder().encode(source).length > 64 * 1024) throw invalidDeclaration();
  let value: unknown;
  try {
    value = JSON.parse(source);
  } catch {
    throw invalidDeclaration();
  }
  if (!isRecord(value) || Object.keys(value).length !== 2 || value.version !== 1 || !isRecord(value.destinations)) {
    throw invalidDeclaration();
  }
  const ids = Object.keys(value.destinations).sort();
  if (ids.length < 1 || ids.length > 32) throw invalidDeclaration();
  const destinations = new Map<string, Destination>();
  for (const id of ids) {
    const destination = value.destinations[id];
    if (!/^[A-Za-z0-9_-]{1,64}$/.test(id) || !isRecord(destination) ||
        Object.keys(destination).some(key => !["upload", "read", "retain"].includes(key)) ||
        ("retain" in destination && typeof destination.retain !== "boolean") ||
        typeof destination.upload !== "string" || typeof destination.read !== "string") {
      throw invalidDeclaration();
    }
    destinations.set(id, { upload: destination.upload, read: destination.read, ...(destination.retain ? { retain: true } : {}) });
  }
  return destinations;
}

export function validateFileDestinationActions(destinations: Map<string, Destination>, program: ServerActionProgram): void {
  const continuations = new Set(Object.values(program.actions).flatMap((action) => action.call?.then?.action ?? []));
  const effects = ["notify", "issue", "call", "page", "signal", "schedule", "subscribe", "http", "grants"];
  for (const [id, destination] of destinations) {
    for (const name of [destination.upload, destination.read]) {
      const action = Object.hasOwn(program.actions, name) ? program.actions[name] : undefined;
      if (action?.kind !== "query" || action.access !== "authenticated" ||
          !action.bindings.some((binding) => binding.source === "actor" && binding.field === "id") ||
          continuations.has(name) || effects.some((key) => Object.hasOwn(action, key))) {
        throw refusal("files.destination-invalid", `Files destination ${id} requires ${name} to be an authenticated query with an actor ID binding and no external effects.`);
      }
    }
  }
}
