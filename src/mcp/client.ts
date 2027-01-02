import type { PackageComponentName } from "../lib/portable-package";
import { decodeBase64, encodeBase64, sha256Hex as checksum } from "../lib/bytes";

import { UPLOAD_BYTES, uploadRefused } from "../lib/size";
import type { RefusalHint } from "../kernel/refusal";

export { checksum, decodeBase64, encodeBase64 };

export type Transfer = { transferId: string; size: number; sha256: string; chunkBytes: number };
export type AgentExecution = { projectId: string; conversationId: string; executorId: string; generation: number; callId: string; observesCallId?: string };

export function observeAgentCall({ projectId, conversationId, executorId, generation, callId }: AgentExecution): AgentExecution {
  return { projectId, conversationId, executorId, generation, callId: crypto.randomUUID(), observesCallId: callId };
}

export type McpRefusal = { code: string; message: string; hint?: RefusalHint };

export function readMcpRefusal(value: unknown): McpRefusal | undefined {
  if (!value || typeof value !== "object" || !("code" in value) || !("message" in value)) return undefined;
  const { code, message } = value;
  if (typeof code !== "string" || !code.trim() || typeof message !== "string" || !message.trim()) return undefined;
  const hint = "hint" in value ? value.hint : undefined;
  if (!hint || typeof hint !== "object" || !("fix" in hint) || !("remedy" in hint)) return { code, message };
  const { fix, remedy } = hint;
  if ((fix !== "capsule" && fix !== "owner" && fix !== "operator") || typeof remedy !== "string" || !remedy.trim()) {
    return { code, message };
  }
  const tool = "tool" in hint && typeof hint.tool === "string" ? hint.tool : undefined;
  return { code, message, hint: { fix, remedy, ...(tool === undefined ? {} : { tool }) } };
}

export class McpError extends Error {
  constructor(message: string, readonly status?: number, readonly refusal?: McpRefusal, readonly toolFailure = false) { super(message); }
}

const transportCodes = new Set(["ECONNRESET", "ECONNREFUSED", "ECONNABORTED", "EPIPE", "ETIMEDOUT", "EAI_AGAIN", "ERR_STREAM_PREMATURE_CLOSE"]);

export function isMcpTransportError(error: unknown) {
  return error instanceof TypeError || error instanceof DOMException && error.name === "TimeoutError"
    || error instanceof Error && "code" in error && typeof error.code === "string" && transportCodes.has(error.code);
}

export function isUnanswered(error: unknown) {
  return isMcpTransportError(error) || error instanceof McpError && [502, 503, 504].includes(error.status ?? 0);
}

export async function cancelTransfers(client: Pick<McpClient, "cancel">, transfers: readonly Transfer[], onError?: (error: unknown) => void) {
  for (const { transferId } of transfers) await client.cancel(transferId).catch((error: unknown) => onError?.(error));
}

type ProjectExport = { manifest: { contents: { name: PackageComponentName }[] }; downloads: Record<string, Transfer>; folder: Transfer; sourcesAhead: boolean };

export async function withProjectExport<T>(client: Pick<McpClient, "call" | "cancel">, projectId: string, use: (output: ProjectExport) => Promise<T>): Promise<T> {
  const output = await client.call<ProjectExport>("project_export", { projectId });
  try {
    return await use(output);
  } finally {
    await cancelTransfers(client, [output.folder, ...Object.values(output.downloads)]);
  }
}

export class McpClient {
  private connecting?: Promise<void>;

  constructor(
    readonly endpoint = "/mcp",
    private readonly options: { token?: string; ownerId?: string; fetch?: typeof fetch } = {},
  ) {}

  async connect() {
    if (!this.connecting) {
      this.connecting = (async () => {
        const result = await this.request("initialize", {
          protocolVersion: "2025-11-25", capabilities: {}, clientInfo: { name: "konae", version: "0.1.0" } });
        if (result.protocolVersion !== "2025-11-25") throw new McpError("Unsupported MCP protocol version.");
        await this.request("notifications/initialized", undefined, true);
      })().catch((error) => { this.connecting = undefined; throw error; });
    }
    return this.connecting;
  }

  call<T = unknown>(name: string, args: object = {}, signal?: AbortSignal): Promise<T> {
    return this.callTool(name, args, signal);
  }

  callForAgent<T = unknown>(name: string, args: object, execution: AgentExecution, signal?: AbortSignal): Promise<T> {
    return this.callTool(name, args, signal, execution);
  }

  private async callTool<T>(name: string, args: object, signal?: AbortSignal, execution?: AgentExecution): Promise<T> {
    await this.connect();
    const headers: Record<string, string> = execution ? {
      "x-konae-execution-project": execution.projectId,
      "x-konae-execution-conversation": execution.conversationId,
      "x-konae-execution-id": execution.executorId,
      "x-konae-execution-generation": String(execution.generation),
      "x-konae-execution-call": execution.callId,
...(execution.observesCallId ? { "x-konae-execution-observes": execution.observesCallId } : {}) } : {};
    const result = await this.request("tools/call", { name, arguments: args }, false, signal, headers);
    if (result.isError) throw new McpError(result.content?.[0]?.text ?? "MCP tool failed.", undefined, readMcpRefusal(result.structuredContent?.error), true);
    if (!result.structuredContent || typeof result.structuredContent !== "object" || !("result" in result.structuredContent)) {
      throw new McpError("The MCP tool returned no structured result.");
    }
    return result.structuredContent.result as T;
  }

  async listTools(signal?: AbortSignal): Promise<{ name: string; description?: string; inputSchema?: Record<string, unknown> }[]> {
    await this.connect();
    const result = await this.request("tools/list", {}, false, signal);
    return Array.isArray(result?.tools) ? result.tools : [];
  }

  async upload(bytes: Uint8Array, projectId?: string, component?: string, signal?: AbortSignal): Promise<Transfer> {
    if (!component && (bytes.length === 0 || bytes.length > UPLOAD_BYTES)) throw new McpError(uploadRefused(bytes.length));
    const sha256 = await checksum(bytes);
    signal?.throwIfAborted();
    const transfer = await this.call<Transfer>("transfer_begin", { size: bytes.length, sha256, ...(projectId ? { projectId } : {}), ...(component ? { component } : {}) }, signal && AbortSignal.timeout(30_000));
    try {
      signal?.throwIfAborted();
      blockLimit(transfer);
      for (let offset = 0; offset < bytes.length; offset += transfer.chunkBytes) {
        await this.call("transfer_write", { transferId: transfer.transferId, offset, data: encodeBase64(bytes.subarray(offset, offset + transfer.chunkBytes)) }, signal);
      }
      await this.call("transfer_complete", { transferId: transfer.transferId }, signal);
      if (component === "assets") {
        const status = await this.call<{ complete: boolean; sha256: string; size: number }>("transfer_status", { transferId: transfer.transferId }, signal);
        if (!status.complete || status.sha256 !== sha256 || status.size !== bytes.length) throw new McpError("The assets upload did not match its checksum or size.");
      }
      return transfer;
    } catch (error) {
      await this.cancel(transfer.transferId, AbortSignal.timeout(5_000)).catch(() => {});
      throw error;
    }
  }

  async download(transfer: Transfer, signal?: AbortSignal, { parallel = false, appFolder = false } = {}): Promise<Uint8Array> {
    try {
      if (!Number.isSafeInteger(transfer.size) || transfer.size < 0 || transfer.size > (appFolder ? 384 : 32) * 1024 * 1024) throw new McpError("Invalid MCP download size.");
      const blockBytes = blockLimit(transfer);
      const bytes = new Uint8Array(transfer.size);
      const fill = async (start: number, end: number) => {
        let offset = start;
        while (offset < end) {
          signal?.throwIfAborted();
          const block = await this.call<{ data: string; offset: number; nextOffset: number }>("transfer_read", { transferId: transfer.transferId, offset }, signal);
          const data = decodeBase64(block.data);
          if (block.offset !== offset || !data.length || data.length > blockBytes || block.nextOffset !== offset + data.length || block.nextOffset > bytes.length) throw new McpError("Invalid MCP download block.");
          bytes.set(data.subarray(0, end - offset), offset);
          offset = block.nextOffset;
        }
      };
      if (parallel && bytes.length > blockBytes) {
        const batchBytes = 3 * blockBytes;
        for (let start = 0; start < bytes.length; start += batchBytes) {
          const end = Math.min(start + batchBytes, bytes.length);
          const reads: Promise<void>[] = [];
          for (let offset = start; offset < end; offset += blockBytes) {
            reads.push(fill(offset, Math.min(offset + blockBytes, end)));
          }
          const failure = (await Promise.allSettled(reads)).find((read) => read.status === "rejected");
          if (failure) throw failure.reason;
        }
      } else {
        await fill(0, bytes.length);
      }
      signal?.throwIfAborted();
      if (await checksum(bytes) !== transfer.sha256) throw new McpError("MCP download checksum mismatch.");
      return bytes;
    } finally {
      await this.cancel(transfer.transferId).catch(() => {});
    }
  }

  cancel(transferId: string, signal?: AbortSignal) { return this.call("transfer_cancel", { transferId }, signal); }

  cancelSourceRead(projectId: string, requestId: string) {
    const params = { name: "project_sources_read", arguments: { projectId, cancelRequestId: requestId } };
    return this.connecting ? this.request("tools/call", params) : this.call("project_sources_read", params.arguments);
  }

  private async request(method: string, params?: object, notification = false, signal?: AbortSignal, extraHeaders: Record<string,string> = {}): Promise<any> {
    const id = crypto.randomUUID();
    const toolCall = params as { name?: string; arguments?: { cancelRequestId?: string } } | undefined;
    const response = await (this.options.fetch ?? globalThis.fetch)(this.endpoint, {
      method: "POST", credentials: "same-origin", signal,
      keepalive: toolCall?.name === "transfer_cancel" || (toolCall?.name === "project_sources_read" && Boolean(toolCall.arguments?.cancelRequestId)),
      headers: {
        "content-type": "application/json", accept: "application/json, text/event-stream", "MCP-Protocol-Version": "2025-11-25",
        ...(this.options.token ? { authorization: `Bearer ${this.options.token}` } : {}),
        ...(this.options.ownerId ? { "x-konae-owner-id": this.options.ownerId } : {}),
        ...extraHeaders,
      },
      body: JSON.stringify({ jsonrpc: "2.0", ...(!notification ? { id } : {}), method, ...(params ? { params } : {}) }),
    }).catch((error: unknown) => {
      throw error instanceof TypeError ? new TypeError("Konae did not answer. Check your connection and try again.", { cause: error }) : error;
    });
    if (notification && response.status === 202) return;
    const body = await response.json().catch((error: unknown) => {
      signal?.throwIfAborted();
      if (response.ok && isMcpTransportError(error)) throw error;
      return {};
    });
    if (!response.ok) {
      if (response.status === 401) this.connecting = undefined;
      throw new McpError(typeof body?.error === "string" ? body.error : body?.error?.message ?? "MCP request failed.", response.status);
    }
    if (body?.jsonrpc !== "2.0" || body.id !== id) throw new McpError("Invalid MCP response ID.");
    if (body.error) throw new McpError(body.error.message ?? "MCP protocol error.");
    if (!body.result || typeof body.result !== "object" || Array.isArray(body.result)) throw new McpError("Invalid MCP response result.");
    return body.result;
  }
}

export const platformMcp = new McpClient();

export function blockLimit(transfer: Pick<Transfer, "chunkBytes">): number {
  if (!Number.isSafeInteger(transfer.chunkBytes) || transfer.chunkBytes <= 0) throw new McpError("Invalid MCP transfer block size.");
  return transfer.chunkBytes;
}
