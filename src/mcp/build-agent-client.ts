import type { DurableEffectReceipt } from "../agent/durable-storage";
import { lookupProjectBuild } from "./project-build";
import { McpClient, platformMcp, type AgentExecution } from "./client";

export function buildAgentClient(execution: AgentExecution, assertCurrent: () => Promise<void>): McpClient {
  return new class extends McpClient {
    private mutationId: string | undefined;
    private observeMutation = false;

    override async call<T>(name: string, args: object = {}, signal?: AbortSignal): Promise<T> {
      await assertCurrent();
      const write = name === "project_build" || name === "project_build_cancel";
      const callId = write && !this.mutationId ? execution.callId : crypto.randomUUID();
      const observesCallId = name === "project_build_read" && this.observeMutation ? this.mutationId : undefined;
      if (write) {
        this.mutationId = callId;
        this.observeMutation = true;
      }
      const result = await platformMcp.callForAgent<T>(name, args, { ...execution, callId, observesCallId }, signal);
      if (observesCallId) this.observeMutation = false;
      return result;
    }
  }();
}

export async function observeBuildEffect(projectId: string, conversationId: string, effect: DurableEffectReceipt) {
  const buildId = effect.tool === "project_build_cancel" ? effect.intent?.buildId : undefined;
  const requestId = effect.tool === "project_build" ? effect.intent?.requestId : undefined;
  if (!buildId && !requestId) throw new Error("The shared build effect has no recorded job or admission ID.");
  let observed = false;
  const client = {
    async call(name: string, args: object, signal?: AbortSignal) {
      if (observed) return platformMcp.call(name, args, signal);
      const readback = await platformMcp.callForAgent(name, args, {
        projectId, conversationId, executorId: effect.executorId, generation: effect.generation,
        observesCallId: effect.callId, callId: crypto.randomUUID(),
      }, signal);
      observed = true;
      return readback;
    },
  };
  return lookupProjectBuild(client, buildId ? { projectId, buildId } : { projectId, requestId: requestId! });
}
