import registry from "../../kernel-rs/kernel/src/modules.json";
import moduleCheckOrder from "../../kernel-rs/kernel/src/module-release-order.json";

export type ModuleRefusal = { code: "module.off" | "module.requires"; message: string };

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

type AuthState = {
  on?: boolean;
  signInMethods?: unknown;
  signupPolicy?: { mode?: unknown; passkeys?: unknown } | null;
};

export type ModuleCheck =
  | { rule: "on"; module: string; state: { on: boolean } }
  | { rule: "requirements"; modules: Record<string, { on: boolean }> | undefined }
  | { rule: "passkeys"; module: "auth"; state: AuthState | undefined }
  | { rule: "private-auth"; module: "auth"; requiredState: { on: boolean } };

const dependencies = Object.entries(registry.modules)
  .filter(([, description]) => description.switch)
  .sort(([left], [right]) => left < right ? -1 : left > right ? 1 : 0);

function checkModuleRequirements(modules: Record<string, { on: boolean }> | undefined): ModuleRefusal | null {
  for (const [module, description] of dependencies) {
    if (!modules?.[module]?.on) continue;
    for (const required of description.requires) {
      if (modules[required]?.on === false) {
        return { code: "module.requires", message: `Module ${module} requires ${required}, which is off. Turn ${required} on first.` };
      }
    }
  }
  return null;
}

export function checkModuleChange(input: ModuleCheck): ModuleRefusal | null {
  const { rule } = input;
  switch (rule) {
    case "on":
      if (input.state?.on === true) return null;
      return { code: "module.off", message: `Module ${input.module} is off. Turn it on with module_set or in Settings > Features for a published app, or in the folder's konae.json for a local run.` };
    case "requirements":
      return checkModuleRequirements(input.modules);
    case "passkeys":
      return checkPasskeys(input.state);
    case "private-auth":
      if (input.requiredState?.on === true) return null;
      return { code: "module.requires", message: "A private app requires auth, which is off. Turn auth on first." };
    default:
      throw new Error(`Unknown module rule ${rule satisfies never}.`);
  }
}

function checkPasskeys(auth: AuthState | undefined): ModuleRefusal | null {
  if (!auth) return null;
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
  return null;
}
