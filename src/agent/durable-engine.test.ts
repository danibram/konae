import { describe, expect, spyOn, test } from "bun:test";
import { BACKGROUND_CONTEXT } from "@earendil-works/chord/context";
import initSqlJs, { type SqlJsStatic } from "sql.js";
import { MemoryStorage } from "@earendil-works/pi-durable/storage/memory";
import { starterProject } from "../lib/starter";
import { defaultSessionConfig } from "./catalog";
import { AgentSubmissionNotAdmitted } from "./contracts";
import { createDurableKonaeAgent, openLocalDurableEngine } from "./durable-engine";
import { emptyAgentKeyStore } from "./key-store";

let sql: Promise<SqlJsStatic> | undefined;
const loadSql = () => (sql ??= initSqlJs());

test("stopping while Durable reads the preceding turn returns an unadmitted prompt", async () => {
  const storage = new MemoryStorage();
  const agent = createDurableKonaeAgent(starterProject, defaultSessionConfig(), emptyAgentKeyStore(), { storage });
  await agent.initialize();
  const read = storage.scanEntries.bind(storage);
  let reading!: () => void;
  const started = new Promise<void>((resolve) => { reading = resolve; });
  let unblock!: () => void;
  const barrier = new Promise<void>((resolve) => { unblock = resolve; });
  spyOn(storage, "scanEntries").mockImplementationOnce(async (...args) => {
    reading();
    await barrier;
    return read(...args);
  });
  const sent = agent.send("Prompt kept in the composer");
  try {
    await started;
    agent.interrupt();
    unblock();
    await expect(sent).rejects.toBeInstanceOf(AgentSubmissionNotAdmitted);
    expect((await storage.scanSubmissions({}, 10, undefined, BACKGROUND_CONTEXT)).items).toHaveLength(0);
  } finally {
    unblock();
    agent.dispose();
  }
});

describe("durable Apply gate", () => {
  test("closes storage when recovered proposal initialization fails", async () => {
    const storage = new MemoryStorage();
    const close = spyOn(storage, "close");
    const project = starterProject;
    await expect(openLocalDurableEngine({
      project, storage, sessionConfig: defaultSessionConfig(), keyStore: emptyAgentKeyStore(),
      recoveredFiles: project.files, loadSql,
      onValidation: () => { throw new Error("Recovered proposal failed to open."); },
    })).rejects.toThrow("Recovered proposal failed to open.");
    expect(close).toHaveBeenCalledTimes(1);
  });

  test("reseed after Apply drops deleted files from the Durable baseline", async () => {
    const project = { ...starterProject, files: { ...starterProject.files, "obsolete.txt": "old" } };
    const agent = createDurableKonaeAgent(project, defaultSessionConfig(), emptyAgentKeyStore(), {
      recoveredFiles: starterProject.files, loadSql,
    });
    try {
      await agent.initialize();
      expect(agent.proposal()?.changedFiles).toContain("obsolete.txt");
      agent.reseed(starterProject.files);
      expect(agent.proposal()).toBeNull();
    } finally {
      agent.dispose();
    }
  });

  test("keeps a recovered function candidate blocked when preparation is pending", async () => {
    const candidate = {
      ...starterProject.files,
      "functions.json": JSON.stringify({ version: 1, functions: { main: { entry: "functions/main.ts", mount: "/api", methods: ["GET"], access: "anonymous", actions: [] } } }),
      "functions/main.ts": "export const handle = () => new Response('ok');",
    };
    const agent = createDurableKonaeAgent(starterProject, defaultSessionConfig(), emptyAgentKeyStore(), {
      recoveredFiles: candidate,
      loadSql,
      releaseFacts: async () => ({ modules: { functions: { on: true }, auth: { on: true }, files: { on: true } } }),
      functionPreparation: async () => { throw new Error("owner MCP disconnected"); },
    });
    try {
      await agent.initialize();
      expect(agent.proposal()?.validation).toMatchObject({ ok: true, functionPreparation: { status: "pending" } });
      expect(agent.applyGateStatus()).toMatchObject({ state: "blocked" });
    } finally {
      agent.dispose();
    }
  });
});
