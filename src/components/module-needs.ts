import { McpError } from "../mcp/client";
import { settingsPath } from "./settings-sections";
import { sdkContract, type SdkModule } from "../sdk/contract";

export type ModuleSwitchStates = Record<string, { on: boolean } | undefined>;

const byName = new Map<string, SdkModule>(sdkContract.modules.map((module) => [module.name, module]));

export function moduleTitle(name: string): string {
  return byName.get(name)?.title ?? name;
}

export function missingNeeds(name: string, states: ModuleSwitchStates): string[] {
  const missing: string[] = [];
  const visit = (module: string) => {
    for (const need of byName.get(module)?.requires ?? []) {
      if (missing.includes(need)) continue;
      visit(need);
      if (!states[need]?.on && !missing.includes(need)) missing.push(need);
    }
  };
  visit(name);
  return missing;
}

export function neededBy(name: string, states: ModuleSwitchStates): string[] {
  return sdkContract.modules.filter((module: SdkModule) => module.switch && module.requires.includes(name) && states[module.name]?.on).map((module) => module.name);
}

export function listTitles(names: string[]): string {
  const titles = names.map(moduleTitle);
  return titles.length < 2 ? titles.join("") : `${titles.slice(0, -1).join(", ")} and ${titles.at(-1)}`;
}

export function moduleOffSentence(module: string): string {
  return `${moduleTitle(module)} is off. Turn it on in ${settingsPath(module === "auth" ? "users" : "features")}.`;
}

const inUse: Record<string, (state?: Record<string, unknown>) => string> = {
  auth: () => "The published app needs accounts: it is private, one of its actions asks for a signed-in person, or its pages use sign-in. Change that and deploy, then turn accounts off.",
  actions: () => "The published app has tables or runs actions. Remove the tables from schema.sql and the actions from actions.json, deploy, then turn it off.",
  files: (state) => state?.fileAccess === "app-users"
    ? "Every signed-in person can open its files. Set who can open uploaded files to What the app sets for each file, save, then turn it off."
    : "The published app uses uploads or already holds uploaded files. Whoever uploaded a file deletes it in the app. Once no files are left and no page uses uploads, deploy and turn it off.",
};

export function moduleRefusal(cause: unknown, module?: string, state?: Record<string, unknown>): string | null {
  if (!(cause instanceof McpError)) return null;
  const off = /^Module (\S+) is off\./.exec(cause.message);
  if (off) return moduleOffSentence(off[1]);
  if (module && cause.refusal?.code === "module.in-use" && inUse[module]) return inUse[module](state);
  const dependent = /^Module (\S+) is required by (\S+), which is on\./.exec(cause.message);
  if (dependent) return `${moduleTitle(dependent[2])} needs ${moduleTitle(dependent[1])}. Turn ${moduleTitle(dependent[2])} off first.`;
  return /^Module \S+ is in use by/.test(cause.message) ? cause.message.replace(/^Module (\S+)/, (_, name: string) => moduleTitle(name)) : null;
}
