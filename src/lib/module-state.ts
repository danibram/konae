import { isRelativePath } from "./relative-path";
import registry from "../../kernel-rs/kernel/src/modules.json";
import moduleCheckOrder from "../../kernel-rs/kernel/src/module-release-order.json";

export type ModuleRefusal = { code: string; message: string };

export { moduleCheckOrder };

export function validSignInMethods(value: unknown) {
  return ['["password"]', '["password","google"]', '["passkey"]', '["password","passkey"]', '["password","google","passkey"]'].includes(JSON.stringify(value));
}

/** Folders and Kernels up to 0.28.0 call Invitation only "closed". */
export function currentSignupMode<Mode>(mode: Mode): Exclude<Mode, "closed"> | "invitation" {
  return mode === "closed" ? "invitation" : mode as Exclude<Mode, "closed">;
}

/** The mode of an app saved before Konae recorded one. */
export const unrecordedSignupMode = (visibility: unknown) => visibility === "public" ? "open" as const : "invitation" as const;

type ModuleCase = {
  rule: string;
  module: string;
  state?: unknown;
  expected?: unknown;
  switch?: boolean;
  known?: boolean;
  required?: string;
  requiredState?: { on?: boolean };
  dependent?: string;
  dependentState?: { on?: boolean };
  action?: string;
  used?: boolean;
  option?: string;
  value?: unknown;
  options?: Array<{ key: string; type: string; values?: string[]; default?: unknown }>;
};

const dependencies = Object.entries(registry.modules)
  .filter(([, description]) => description.switch)
  .sort(([left], [right]) => left < right ? -1 : left > right ? 1 : 0);

export function checkModuleRequirements(modules: Record<string, { on: boolean }> | undefined): ModuleRefusal | null {
  for (const [module, description] of dependencies) {
    if (!modules?.[module]?.on) continue;
    for (const required of description.requires) {
      const requiredState = modules[required];
      if (requiredState?.on === false) return checkModuleChange({ rule: "requires", module, required, requiredState });
    }
  }
  return null;
}

function stable(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(stable);
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).sort(([left], [right]) => left.localeCompare(right)).map(([key, item]) => [key, stable(item)]));
  }
  return value;
}

export function checkModuleChange(input: ModuleCase): ModuleRefusal | null {
  if (input.rule === "expected" && JSON.stringify(stable(input.state)) !== JSON.stringify(stable(input.expected))) {
    return { code: "module.changed", message: `Module ${input.module} changed since it was read. Read modules_read and try again.` };
  }
  if (input.rule === "switch" && input.switch !== true) {
    return { code: "module.not-switch", message: `Module ${input.module} cannot be changed yet.` };
  }
  if (input.rule === "known" && input.known !== true) return { code: "module.unknown", message: `Unknown module ${input.module}.` };
  if (input.rule === "on" && (input.state as { on?: boolean } | undefined)?.on !== true) {
    return { code: "module.off", message: `Module ${input.module} is off. Turn it on with module_set or in Settings > Features for a published app, or in the folder's konae.json for a local run.` };
  }
  if (input.rule === "requires" && input.requiredState?.on !== true) {
    return { code: "module.requires", message: `Module ${input.module} requires ${input.required}, which is off. Turn ${input.required} on first.` };
  }
  if (input.rule === "dependent-requires" && input.dependentState?.on === true) {
    return { code: "module.requires", message: `Module ${input.module} is required by ${input.dependent}, which is on. Turn ${input.dependent} off first.` };
  }
  if (input.rule === "passkeys" && input.state && typeof input.state === "object") {
    const auth = input.state as { on?: unknown; signInMethods?: unknown; signupPolicy?: { mode?: unknown; passkeys?: unknown } | null };
    const methods = Array.isArray(auth.signInMethods) ? auth.signInMethods : [];
    const policy = auth.signupPolicy ?? { mode: "invitation" };
    const on = methods.includes("passkey");
    const signup = policy.mode === "open" && policy.passkeys === true;
    if (on && !(validSignInMethods(methods) && auth.on === true && (methods.includes("password") || signup || currentSignupMode(policy.mode) === "invitation"))) {
      return { code: "module.requires", message: "Turn on Auth to use passkeys. When passkeys are the only method, set signup to invitation, or to open with passkeys: true." };
    }
    if (policy.passkeys === true && !(on && signup)) {
      return { code: "module.requires", message: "Turn on passkeys and set signup to open before letting people create an account with only a passkey." };
    }
  }
  if (input.rule === "private-auth" && input.requiredState?.on !== true) {
    return { code: "module.requires", message: "A private app requires auth, which is off. Turn auth on first." };
  }
  if (input.rule === "in-use" && input.used === true) {
    const message = input.module === "actions"
      ? "Module actions is in use by actions.json, which declares Server Actions, HTTP routes, calls, schedules, notices, Signals or page paths, or by schema.sql or miniapp.actions. Remove those uses before turning it off."
      : `Module ${input.module} is in use by the published app. Remove its use before turning it off.`;
    return { code: "module.in-use", message };
  }
  if (input.rule === "in-use-action") {
    const message = input.module === "search"
      ? `Module search is in use by action ${input.action}. Remove its search query before turning it off.`
      : input.module === "http"
        ? `Module http is in use by action ${input.action}, which declares an HTTP route. Remove its route before turning it off.`
        : `Module calls is in use by action ${input.action}, which sends an outgoing call. Remove its call before turning it off.`;
    return { code: "module.in-use", message };
  }
  if (input.rule === "option-unknown" || input.rule === "option-invalid") {
    const option = input.options?.find((candidate) => candidate.key === input.option);
    if (!option) return { code: "module.option-unknown", message: `Unknown option ${input.option} for module ${input.module}.` };
    if (option.type === "visibility") return { code: "module.option-invalid", message: "Module auth option visibility changes a published app and is not saved with the module. Before the first deploy, set visibility in konae.json." };
    const valid = (input.value === null && option.default === null) || (option.type === "boolean" ? typeof input.value === "boolean"
      : option.type === "string" ? typeof input.value === "string"
      : option.type === "number" ? typeof input.value === "number"
      : option.type === "enum" ? option.values?.includes(String(input.value)) === true
      : option.type === "signup-policy" ? isSignupPolicy(input.value)
      : option.type === "sign-in-methods" ? validSignInMethods(input.value)
      : option.type === "path" ? input.value === null || isRelativePath(input.value) : false);
    if (!valid) {
      const message = option.type === "enum"
        ? `Module ${input.module} option ${input.option} must be one of ${option.values?.join(", ") ?? ""}.`
        : option.type === "path"
          ? `Module ${input.module} option ${input.option} must be a relative app path or null.`
          : `Module ${input.module} option ${input.option} must be a ${option.type}.`;
      return { code: "module.option-invalid", message };
    }
  }
  return null;
}

function isSignupPolicy(value: unknown): boolean {
  if (!value || typeof value !== "object" || Array.isArray(value)) return false;
  const policy = value as { mode?: unknown; allowlist?: unknown; passkeys?: unknown };
  return ["open", "invitation", "closed", "allowlist"].includes(String(policy.mode)) && Array.isArray(policy.allowlist) && policy.allowlist.every((entry) => typeof entry === "string")
    && (policy.passkeys === undefined || typeof policy.passkeys === "boolean");
}
