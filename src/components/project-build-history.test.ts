import { expect, test } from "bun:test";
import { resumeProjectBuild } from "../mcp/project-build";
import { ProjectBuildHistory } from "./project-build-history";

function memory(): Storage {
  const values = new Map<string, string>();
  return {
    get length() { return values.size; },
    clear: () => { values.clear(); },
    getItem: (key) => values.get(key) ?? null,
    key: (index) => [...values.keys()][index] ?? null,
    removeItem: (key) => { values.delete(key); },
    setItem: (key, value) => { values.set(key, value); },
  };
}

function fixture(buildId: string, projectId = "project") {
  return resumeProjectBuild({ projectId, buildId, inputDigest: "a".repeat(64), candidateDigest: "b".repeat(64) });
}

test("a late admission or cancel read-back cannot replace the selected build", () => {
  const history = new ProjectBuildHistory("owner", "project", memory());
  const a = fixture("A");
  const b = fixture("B");
  const first = history.beginSelection();
  const second = history.beginSelection();
  history.record(b, 1, second);
  history.record(a, 1, first);
  history.record({ ...a, state: "running", cancelRequested: true }, 1);
  history.record(a, 1);
  expect(history.snapshot().selectedId).toBe("B");
  expect(history.get("A").run).toMatchObject({ state: "running", cancelRequested: true });
});

test("reopening restores the cursor and plain log in the same owner project", () => {
  const storage = memory();
  const history = new ProjectBuildHistory("owner", "project", storage);
  const a = fixture("A");
  history.setOpen(true);
  const output = [{ seq: 2, stream: "stderr" as const, text: "compiler diagnosis" }];
  history.record({ ...a, cursor: 3, output }, 3, history.beginSelection());
  const reopened = new ProjectBuildHistory("owner", "project", storage);
  expect(reopened.wasOpen()).toBe(true);
  expect(reopened.get("A")).toMatchObject({ run: { cursor: 3, output, result: null }, baseRevision: 3 });
  expect(new ProjectBuildHistory("other-owner", "project", storage).snapshot().entries).toBeEmpty();
  expect(new ProjectBuildHistory("owner", "other-project", storage).snapshot().entries).toBeEmpty();
  expect(() => reopened.record(fixture("foreign", "other-project"), 3)).toThrow("another project");
});

test("an unobserved request key survives a reload until admission is confirmed", () => {
  const storage = memory();
  const history = new ProjectBuildHistory("owner", "project", storage);
  const request = history.requestId("candidate");
  expect(new ProjectBuildHistory("owner", "project", storage).requestId("candidate")).toBe(request);
  history.admitted(request);
  expect(history.requestId("candidate")).not.toBe(request);
});
