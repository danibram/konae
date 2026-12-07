export const templatesAsset = "kernel-rs/konae/src/project-templates.json";

export async function readFolderAssets(read: (file: string) => Promise<string>) {
  return {
    runtime: await read("src/mcp/runtime.js"),
    staticArtifact: await read("src/lib/static-artifact.js"),
    localBuilder: await read("src/lib/local-builder.js"),
    typecheckApp: await read("src/lib/typecheck-app.mjs"),
    nodeCompat: await read("src/lib/node-compat.js"),
    nodeCompatProviders: await read("src/lib/node-compat-providers.js"),
    parserSource: await read("node_modules/@babel/parser/lib/index.js"),
    parserLicense: await read("node_modules/@babel/parser/LICENSE"),
  };
}

export type EmbeddedResources = Awaited<ReturnType<typeof readFolderAssets>> & { templates: string; typeScriptLibs: Record<string, string> };
