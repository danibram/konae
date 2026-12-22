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
