const integrationFile = (name: string) => `./tests/${name}.integration.test.ts`;

export function integrationGroups(): string[][] {
  // Keep overlapping listener ranges in one process. New files run in the last group.
  const mcp = [
    "mcp", "mcp-walkthrough", "security-review-accounts", "security-review-routes",
    "security-review-sessions",
  ].map(integrationFile);
  const apps = [
    "passkeys", "app-access", "build-jobs", "managed-release", "project-assets", "gallery-release",
    "security-review-sql",
  ].map(integrationFile);
  apps.push("./tests/browser-harness.test.ts");

  const rest = ["./tests/"];
  for (const file of [...mcp, ...apps]) rest.push("--path-ignore-patterns", file.slice(2));
  return [mcp, apps, rest];
}
