import { buildSync } from "esbuild";
import { fileURLToPath } from "node:url";

export function appBuildSupportSource(): string {
  const { outputFiles } = buildSync({
    absWorkingDir: fileURLToPath(new URL("..", import.meta.url)),
    stdin: {
      resolveDir: fileURLToPath(new URL("../src", import.meta.url)),
      contents: `
export { runGeneratedBuild } from "../scripts/standard-build";
`,
    },
    bundle: true,
    loader: { ".sql": "text" },
    format: "iife",
    globalName: "appBuildSupport",
    platform: "node",
    target: "es2022",
    minifySyntax: true,
    legalComments: "none",
    alias: { "@babel/parser": "./babel-parser.cjs" },
    external: ["./babel-parser.cjs", "esbuild", "typescript"],
    write: false,
  });
  return outputFiles[0].text;
}

export function appBuildSupportModule(): string {
  return `export default ${JSON.stringify(appBuildSupportSource())};`;
}
