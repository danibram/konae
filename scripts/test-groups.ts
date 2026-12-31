export const guestTimings = {
  "scripts/guest-build-cli.test.ts": 135000,
  "scripts/build-local.test.ts": 125000,
  "scripts/guest-generated.test.ts": 81000,
  "scripts/guest-npm.test.ts": 80000,
  "scripts/guest-lock.test.ts": 31000,
  "scripts/guest-bun.test.ts": 3000,
};

export function otherGroups(split: boolean, cwd = process.cwd(), exclude: string[] = []): string[][] {
  const rest = ["--path-ignore-patterns", "tests/**"];
  for (const file of exclude) rest.push("--path-ignore-patterns", file);
  if (!split) return [rest];
  const local = ["scripts/konae-export.test.ts", ...new Bun.Glob("scripts/*.integration.test.ts").scanSync({ cwd })];
  for (const file of local) rest.push("--path-ignore-patterns", file);
  return [local.map(file => `./${file}`), rest];
}

const integrationFile = (name: string) => `./tests/${name}.integration.test.ts`;

export function integrationGroups(split = true, exclude: string[] = []): string[][] {
  const rest = ["./tests/"];
  for (const file of exclude) rest.push("--path-ignore-patterns", file);
  if (!split) return [rest];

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

  const groups = [mcp, apps].map(files => files.filter(file => !exclude.includes(file.slice(2))));
  for (const file of groups.flat()) rest.push("--path-ignore-patterns", file.slice(2));
  return [...groups, rest];
}

export const managedFile = "tests/managed-release.integration.test.ts";
export const copyFile = "tests/copy-restore.integration.test.ts";

export function hostGroups(split: boolean, splitIntegrations: boolean, cwd = process.cwd()) {
  return [
    ...otherGroups(split, cwd, Object.keys(guestTimings)),
    ...integrationGroups(splitIntegrations, [managedFile, copyFile]),
  ];
}
