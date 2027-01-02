import { expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import ts from "typescript";
import { configOf, initLocal, manifestSignupPolicy } from "../scripts/konae";
import { usedModules } from "../src/lib/module-use";
import { publishFixture, readUsage, setSignupPolicy, waitForKernel } from "./replay-support";
import { showcaseSettings } from "./showcase/settings";

test("the CLI picks up each showcase's signup policy and modules on first publish", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "konae-showcase-settings-"));
  try {
    const initial = await initLocal(root);
    for (const [name, settings] of Object.entries(showcaseSettings)) {
      const config = configOf({ ...initial, ...settings });
      const policy = manifestSignupPolicy(config.project.manifest);
      expect(policy, name).toEqual(settings.signupPolicy);
      if (name === "booking") expect(policy).toEqual({ mode: "allowlist", allowlist: ["@office.example"] });
      expect(settings.modules.auth, name).toEqual({ on: true });
      const folder = path.join(import.meta.dir, "showcase", name);
      const files = Object.fromEntries(await Promise.all(["actions.json", "app.js"].map(async file =>
        [file, await Bun.file(path.join(folder, file)).text()])));
      for (const [module, used] of Object.entries(usedModules(files))) {
        if (used) expect(config.modules?.[module]?.on, name + "/" + module).toBe(true);
      }
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

function replayOwner(...answers: unknown[]) {
  const calls: [string, object][] = [];
  return {
    calls,
    async call<T>(name: string, args: object = {}) {
      calls.push([name, args]);
      const answer = answers.shift();
      if (answer instanceof Error) throw answer;
      return answer as T;
    },
  };
}

test("a repeat publish uses the current revision and checks the receipt even if the apply response is lost", async () => {
  const projectId = "club";
  const planId = "plan";
  const receipt = { projectId, id: projectId, hostname: "club.localhost", url: "http://club.localhost" };
  const confirmed = { planId, projectId, sourcesRevision: 4, receipt };
  const owner = replayOwner({ sourcesRevision: 3 }, { planId }, Error("Connection lost"), confirmed);
  expect(await publishFixture(owner, projectId, "upload")).toEqual(receipt);
  expect(owner.calls).toEqual([
    ["project_inspect", { projectId }],
    ["release_plan", { transferId: "upload", observedSourcesRevision: 3 }],
    ["release_apply", { planId }],
    ["release_read", { projectId, planId }],
  ]);

  const missing = replayOwner({ sourcesRevision: 3 }, { planId }, receipt, { ...confirmed, receipt: null, sourcesRevision: null });
  await expect(publishFixture(missing, projectId, "upload")).rejects.toThrow("No confirmed receipt");
});

test("usage totals and runs come from the project's summary", async () => {
  const range = { projectId: "club", from: "2026-01-01", to: "2026-01-02" };
  const usage = { totals: [{ kind: "action", name: "books.schedule", count: 1 }], scheduled: [] };
  const owner = replayOwner({ usage, metrics: [] });
  expect(await readUsage(owner, range)).toEqual(usage);
  expect(owner.calls).toEqual([["usage_summary", range]]);
});

test("signup changes require permission, the current auth state and a matching read-back", async () => {
  const signupPolicy = { mode: "allowlist" as const, allowlist: ["@team.example"] };
  const denied = replayOwner({ can: { read: true, manage_users: false } });
  await expect(setSignupPolicy(denied, "club", signupPolicy)).rejects.toThrow("manage_users");
  expect(denied.calls).toHaveLength(1);
  const permissions = { can: { read: true, manage_users: true } };
  const state = { on: true, signupPolicy: { mode: "invitation", allowlist: [] }, signInMethods: ["password"] };
  const before = { modules: { auth: { state } } };
  const after = { modules: { auth: { state: { ...state, signupPolicy } } } };
  const owner = replayOwner(permissions, before, after.modules.auth, after);
  await setSignupPolicy(owner, "club", signupPolicy);
  const project = { projectId: "club" };
  expect(owner.calls).toEqual([
    ["session_inspect", {}],
    ["modules_read", project],
    ["module_set", { ...project, module: "auth", expected: state, options: { signupPolicy } }],
    ["modules_read", project],
  ]);
  const normalized = replayOwner(permissions, before, after.modules.auth, after);
  const mixedCase = { ...signupPolicy, allowlist: ["@TEAM.example"] };
  expect(await setSignupPolicy(normalized, "club", mixedCase)).toEqual(signupPolicy);
  const unchanged = replayOwner(permissions, before, after.modules.auth, before);
  await expect(setSignupPolicy(unchanged, "club", signupPolicy)).rejects.toThrow();
});

test("replays use the current MCP tool name and project argument", async () => {
  const replays = new Bun.Glob("**/replay.ts");
  for (const file of [...replays.scanSync(import.meta.dir), "probes/_kit.ts", "product-fit/smoke.ts"]) {
    const source = await Bun.file(path.join(import.meta.dir, file)).text();
    const tree = ts.createSourceFile(file, source, ts.ScriptTarget.Latest);
    function inspect(node: ts.Node) {
      if (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression) && node.expression.name.text === "call") {
        const [tool, args] = node.arguments;
        if (tool && ts.isStringLiteral(tool)) {
          expect(tool.text, file).not.toBe("usage_read");
          if (args && ts.isObjectLiteralExpression(args)) {
            for (const property of args.properties) {
              if (property.name && (ts.isIdentifier(property.name) || ts.isStringLiteral(property.name))) {
                expect(property.name.text, file + " " + tool.text).not.toBe("deploymentId");
              }
            }
          }
        }
      }
      ts.forEachChild(node, inspect);
    }
    inspect(tree);
  }
});


test("an existing server cannot pass the startup check for a different process", async () => {
  let requests = 0;
  const server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch() {
    requests++;
    return new Response("OK");
  } });
  const child = Bun.spawn([process.execPath, "-e", "process.exit(1)"], { stdout: "pipe", stderr: "inherit" });
  try {
    await expect(waitForKernel(child, server.url.origin, 20)).rejects.toThrow("stopped before startup");
    expect(requests).toBe(0);
  } finally {
    server.stop(true);
    await child.exited;
  }
});

test("example call continuations can run without a user session", async () => {
  const sources = new Bun.Glob("{probes,showcase}/**/actions.json");
  const targets = new Set<string>();
  for (const file of sources.scanSync(import.meta.dir)) {
    const { actions } = await Bun.file(path.join(import.meta.dir, file)).json();
    for (const action of Object.values<{ then?: { action: string } }>(actions)) {
      if (!action.then) continue;
      const name = action.then.action;
      expect(actions[name], file + " " + name).toMatchObject({ access: "anonymous", kind: "mutation" });
      targets.add(name);
    }
  }
  expect(targets.has("status.escalated")).toBe(true);
});
