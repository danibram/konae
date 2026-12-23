type ModuleSwitches = Record<string, { on?: boolean }> | undefined;
type Sources = Iterable<string> | Record<string, string>;
type ModuleUse = "actions" | "auth" | "files" | "http" | "calls" | "mcp" | "documents";

const sourceDetector = (module: ModuleUse) => (sources: Sources) => inspectSourceUse(undefined, sources, undefined, module);
export const sourcesUseFiles: (sources: Iterable<string>) => boolean = sourceDetector("files");
export const sourcesUseAuth: (sources: Iterable<string>) => boolean = sourceDetector("auth");
export const sourcesUseActions = sourceDetector("actions");
export const sourcesUseHttp = sourceDetector("http");
export const sourcesUseCalls = sourceDetector("calls");
export const sourcesUseMcp = sourceDetector("mcp");
export const sourcesUseDocuments = sourceDetector("documents");

export function usedModules(files: Record<string, string>) {
  const destinations = files["files.json"] !== undefined;
  return {
    auth: sourcesUseAuth(Object.values(files)),
    files: sourcesUseFiles(Object.values(files)) || destinations,
    actions: sourcesUseActions(files) || destinations || files["search.json"] !== undefined,
    http: sourcesUseHttp(files),
    calls: sourcesUseCalls(files),
    mcp: sourcesUseMcp(files),
    documents: sourcesUseDocuments(files),
    "file-intake": files["file-intake.json"] !== undefined,
  };
}

const inspectSourceUse = function sdkRequired(
  modules: ModuleSwitches, sources: Sources, visibility?: string, module: ModuleUse | undefined = undefined,
): boolean {
  const unnamed = module === "files" || module === "auth" || Symbol.iterator in Object(sources);
  const files = unnamed ? Array.from(sources as Iterable<string>) : module === undefined ? Object.values(sources) : [];
  const filesMarker = (source: string) => source.includes("miniapp.files") || source.includes("/_konae/files/");
  const authUsed = () => files.some((source) => source.includes("miniapp.auth") || filesMarker(source) || /"access"\s*:\s*"authenticated"/.test(source) || /"source"\s*:\s*"actor"/.test(source));
  const filesUsed = () => files.some(filesMarker);
  if (module === "auth") return authUsed();
  if (module === "files") return filesUsed();

  const entries = unnamed ? files.map((source) => ["", source] as const) : Object.entries(sources as Record<string, string>);
  const actionsFrom = (source: string): unknown[] => {
    try {
      const value = JSON.parse(source);
      const actions = value && typeof value === "object" && !Array.isArray(value) ? value.actions : undefined;
      return actions && typeof actions === "object" && !Array.isArray(actions) ? Object.values(actions) : [];
    } catch { return []; }
  };
  if (module && module !== "actions") {
    const declarations = entries.flatMap(([name, text]) => unnamed || name === "actions.json" ? actionsFrom(text) : []);
    return declarations.some((entry) => {
      if (!entry || typeof entry !== "object" || Array.isArray(entry)) return false;
      const action = entry as Record<string, unknown>;
      if (module === "http") return action.http !== null && typeof action.http === "object" && !Array.isArray(action.http);
      if (module === "calls") return action.kind === "call";
      return action[module === "mcp" ? "mcp" : "issue"] != null;
    });
  }
  const actionsUsed = () => entries.some(([name, source]) =>
    source.includes("miniapp.actions")
    || (name === "schema.sql" && /\bCREATE\s+(?:(?:TEMP(?:ORARY)?|UNIQUE)\s+)*(?:TABLE|INDEX)\b/i.test(source))
    || ((name === "actions.json" || name === "" && module === undefined) && actionsFrom(source).length > 0));
  if (module === "actions") return actionsUsed();

  const sdkMentions = entries.some(([name, source]) => name !== "actions.json" && name !== "schema.sql" && /\bminiapp\b/.test(source));
  const browserCall = (name: string) => files.some((source) => new RegExp(`(?:miniapp\\s*\\.\\s*${name}\\b|miniapp\\s*\\[\\s*["']${name}["']\\s*\\]|window\\s*\\[\\s*["']miniapp["']\\s*\\]\\s*\\.\\s*${name}\\b|window\\s*\\[\\s*["']miniapp["']\\s*\\]\\s*\\[\\s*["']${name}["']\\s*\\])`).test(source));
  const on = (name: string, inferred: boolean) => modules?.[name] ? modules[name].on === true : inferred;
  const inferred = { actions: actionsUsed(), auth: authUsed(), files: filesUsed() };
  const moduleUsesSdk = on("actions", inferred.actions)
    || on("auth", visibility === "private" || inferred.auth) || on("files", inferred.files);
  return browserCall("page") || browserCall("functions") || (moduleUsesSdk && sdkMentions);
};

export const sdkRequired: (modules: ModuleSwitches, sources: Sources, visibility?: string) => boolean = inspectSourceUse;
