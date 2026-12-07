import { describe, expect, spyOn, test } from "bun:test";
import { BACKGROUND_CONTEXT } from "@earendil-works/chord/context";
import initSqlJs, { type SqlJsStatic } from "sql.js";
import { MemoryStorage } from "@earendil-works/pi-durable/storage/memory";
import { applyProposal } from "./apply";
import type { SourceFiles } from "../lib/source-files";
import { starterProject } from "../lib/starter";
import { resumeProjectBuild } from "../mcp/project-build";
import { defaultSessionConfig } from "./catalog";
import { AgentSubmissionNotAdmitted } from "./contracts";
import { createDurableKonaeAgent, openLocalDurableEngine } from "./durable-engine";
import { emptyAgentKeyStore } from "./key-store";

let sql: Promise<SqlJsStatic> | undefined;
const loadSql = () => (sql ??= initSqlJs());

test("Durable passes the native build call and the recovered scratch snapshot", async () => {
  const project = {
    ...starterProject,
    files: { ...starterProject.files, "removed.bin": "/w==", "retained.bin": "/g==" },
    encodings: { "removed.bin": "base64" as const, "retained.bin": "base64" as const },
  };
  const callId = "toolu_start_build";
  const identity = { projectId: project.id, buildId: "durable-build", candidateDigest: "a".repeat(64), inputDigest: "b".repeat(64) };
  const storage = new MemoryStorage();
  const keyStore = {
    ...emptyAgentKeyStore(),
    getKey: (provider: string) => provider === "anthropic" ? "synthetic-durable-test-key" : null,
  };
  const modelCalls: { tools?: { name: string }[]; messages?: unknown[] }[] = [];
  const providerErrors: unknown[] = [];
  function providerResponse(tool: boolean) {
    const message = {
      id: "msg_fixture", type: "message", role: "assistant", model: "claude-3-5-sonnet-latest",
      content: [], stop_reason: null, stop_sequence: null, usage: { input_tokens: 1, output_tokens: 1 },
    };
    const content = tool
      ? { type: "tool_use", id: callId, name: "build_candidate", input: {} }
      : { type: "text", text: "" };
    const delta = tool
      ? { type: "input_json_delta", partial_json: JSON.stringify({ kind: "start" }) }
      : { type: "text_delta", text: "Build started." };
    const events = [
      { type: "message_start", message },
      { type: "content_block_start", index: 0, content_block: content },
      { type: "content_block_delta", index: 0, delta },
      { type: "content_block_stop", index: 0 },
      { type: "message_delta", delta: { stop_reason: tool ? "tool_use" : "end_turn", stop_sequence: null }, usage: { output_tokens: 1 } },
      { type: "message_stop" },
    ];
    return new Response(events.map((event) => `event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`).join(""),
      { headers: { "Content-Type": "text/event-stream" } });
  }
  const provider = spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = input instanceof Request ? input.url : String(input);
    if (new URL(url).hostname !== "api.anthropic.com") throw new Error("Unexpected provider endpoint.");
    if (typeof init?.body !== "string") throw new Error("Missing provider request body.");
    modelCalls.push(JSON.parse(init.body));
    return providerResponse(modelCalls.length === 1);
  });
  let observed = 0;
  const engine = await openLocalDurableEngine({
    project, sessionConfig: { provider: "anthropic", modelId: "claude-3-5-sonnet-latest" }, keyStore, storage, localOnly: true, loadSql,
    onModelEvent: (event) => { if (event.type === "error") providerErrors.push(event.error); },
    recoveredFiles: starterProject.files, recoveredBinaryFiles: { "retained.bin": "/g==" }, recoveredEncodings: { "retained.bin": "base64" },
    managedBuild: async (request, _signal, nativeCallId) => {
      expect(nativeCallId).toBe(callId);
      expect(request).toMatchObject({
        kind: "start", files: { ...starterProject.files, "retained.bin": "/g==" },
        encodings: { "retained.bin": "base64" }, changedFiles: ["removed.bin"],
      });
      if (request.kind !== "start") throw new Error("Missing managed start.");
      expect(request.files).not.toHaveProperty("removed.bin");
      observed++;
      return resumeProjectBuild(identity);
    },
  }).catch((error) => { provider.mockRestore(); throw error; });
  try {
    const settled = await engine.send("Compile the recovered proposal.", "durable-build-request");
    if (settled.status !== "done") throw new Error(JSON.stringify({ reason: settled.reason, providerErrors }));
    expect(observed).toBe(1);
    expect(modelCalls[0]?.tools?.map(({ name }) => name)).toContain("build_candidate");
    expect(JSON.stringify(modelCalls[1]?.messages)).toContain(identity.buildId);
  } finally {
    await engine.close();
    provider.mockRestore();
  }
});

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

  test("recovery keeps deletions and a binary replaced by identical base64 text through Apply", async () => {
    const project = {
      ...starterProject,
      files: { ...starterProject.files, "gone.txt": "old", "gone.bin": "/g==", "logo.bin": "/w==" },
      encodings: { "gone.bin": "base64" as const, "logo.bin": "base64" as const },
    };
    const texts = { ...starterProject.files, "logo.bin": "/w==" };
    const agent = createDurableKonaeAgent(project, defaultSessionConfig(), emptyAgentKeyStore(), {
      recoveredFiles: texts, recoveredEncodings: {}, loadSql,
    });
    try {
      await agent.initialize();
      const proposal = agent.proposal()!;
      expect(proposal.files).toEqual(texts);
      expect(proposal.encodings).toEqual({});
      expect([...proposal.changedFiles].sort()).toEqual(["gone.bin", "gone.txt", "logo.bin"]);
      const applied = applyProposal(project, proposal);
      expect(applied?.project.files).toEqual(texts);
      expect(applied?.project.encodings ?? {}).toEqual({});
      const attachment = await agent.exportLocalHistory();
      expect(attachment.files.candidateEncodings).toEqual({});
      expect([...attachment.files.changedFiles].sort()).toEqual(["gone.bin", "gone.txt", "logo.bin"]);
    } finally {
      agent.dispose();
    }
  });

  test("prepares and checkpoints recovered binary bytes after the saved baseline is read back", async () => {
    const project = {
      ...starterProject, files: { ...starterProject.files, "replace.bin": "old text", "gone.bin": "/w==" },
      encodings: { "gone.bin": "base64" as const },
    };
    const texts = {
      ...starterProject.files, "empty.txt": "",
      "functions.json": JSON.stringify({ version: 1, functions: { main: { entry: "functions/main.ts", mount: "/api", methods: ["GET"], access: "anonymous", actions: [] } } }),
      "functions/main.ts": "export const handle = () => new Response('ok');",
    };
    const encodings = { "replace.bin": "base64" as const };
    const binaries = { "replace.bin": "/g==" };
    const expected = { files: { ...texts, ...binaries }, encodings };
    const preparations: SourceFiles[] = [];
    const checkpoints: SourceFiles[] = [];
    const agent = createDurableKonaeAgent(project, defaultSessionConfig(), emptyAgentKeyStore(), {
      recoveredFiles: texts, recoveredBinaryFiles: binaries, recoveredEncodings: encodings, loadSql,
      releaseFacts: async () => ({ modules: { functions: { on: true }, files: { on: true } } }),
      functionPreparation: async (files, encodings) => {
        preparations.push({ files, encodings });
        return { status: "accepted", scratchRevision: "checked", buildFingerprint: "built" };
      },
      onCheckpointStatus: (_status, files, _saved, encodings) => checkpoints.push({ files, encodings }),
    });
    try {
      await agent.initialize();
      expect(preparations).toEqual([expected]);
      expect(agent.applyGateStatus().state).toBe("ready");
      const proposal = agent.proposal()!;
      expect(proposal.files).toEqual(expected.files);
      const applied = applyProposal(project, proposal);
      expect(applied?.project.encodings).toEqual(encodings);
      agent.adoptSavedBaseline(project, 2);
      await agent.recordDisposition!("proposal", proposal.files);
      expect(checkpoints).toEqual([expected]);
      expect(agent.proposal()?.files).toEqual(expected.files);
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
