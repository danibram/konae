import { randomUUID } from "node:crypto";
import { stripVTControlCharacters } from "node:util";
import { sourcePathHeld } from "../src/lib/source-rules";

type Channel = "stdout" | "stderr";
type Diagnostic = { phase: string; code: string; severity: "error"; message: string; path?: string; line?: number; column?: number };
type Result = {
  status: "succeeded" | "failed" | "cancelled";
  cause: string;
  exitCode?: number;
  signal?: string | number;
  inventory?: { path: string; size: number; sha256: string }[];
  artifactDigest?: string;
  dependencyDiff?: { files: Record<string, string> };
};

export function terminalText(text: string) {
  return stripVTControlCharacters(text).replace(/[\x00-\x08\x0b-\x1f\x7f-\x9f]/g, "");
}

export class BuildConsole {
  private seq = 0;
  private readonly buildId = randomUUID();
  candidateDigest = "0".repeat(64);
  inputDigest = "0".repeat(64);
  phaseName = "admission";
  private diagnostics: Diagnostic[] = [];
  private tail = { stdout: "", stderr: "" };
  constructor(private readonly jsonl: boolean, private readonly terminal: Record<Channel, NodeJS.WritableStream> = process) {}

  private event(kind: string, fields: object) {
    this.seq++;
    if (this.jsonl) process.stdout.write(JSON.stringify({
      v: 1, buildId: this.buildId, candidateDigest: this.candidateDigest, seq: this.seq, kind,...fields }) + "\n");
  }

  phase(phase: string) {
    this.phaseName = phase;
    this.event("phase", { phase });
  }

  output(stream: Channel, text: string) {
    if (!text) return;
    this.tail[stream] = (this.tail[stream] + text).slice(-16_384);
    if (!this.jsonl) this.terminal[stream].write(terminalText(text));
    let offset = 0;
    while (offset < text.length) {
      // A UTF-16 code unit takes at most three UTF-8 bytes.
      let end = Math.min(offset + 2700, text.length);
      if (end < text.length && /[\uD800-\uDBFF]/.test(text[end - 1]!)) end--;
      this.event("output", { stream, text: text.slice(offset, end) });
      offset = end;
    }
  }

  diagnostic(message: string) {
    const clean = stripVTControlCharacters(this.tail.stderr + "\n" + this.tail.stdout);
    const locations = /^(?:\/tmp\/work\/)?([^\r\n]+?)(?:\((\d+),(\d+)\):|:(\d+):(\d+)\s*[-:]?)\s*error\s+(TS\d+):\s*([^\r\n]+)/gm;
    const items: Diagnostic[] = [];
    for (const match of clean.matchAll(locations)) {
      const [, path, row, col, altRow, altCol, code, diagnostic] = match;
      if (!path || !sourcePathHeld(path) || path.includes(":") || !code || !diagnostic) continue;
      const line = Number(row ?? altRow);
      const column = Number(col ?? altCol);
      if (!Number.isSafeInteger(line) || line < 1 || !Number.isSafeInteger(column) || column < 1) continue;
      items.push({ phase: "types", severity: "error", code, message: diagnostic.trim().slice(0, 1024), path, line, column });
      if (items.length === 16) break;
    }
    if (!items.length) items.push({ phase: this.phaseName, severity: "error", code: "build." + this.phaseName, message: message.slice(0, 2048) });
    for (const item of items) {
      this.diagnostics.push(item);
      this.event("diagnostic", item);
      if (!this.jsonl) this.terminal.stderr.write(terminalText(item.message) + "\n");
    }
  }

  result(result: Result) {
    this.event("result", { ...result, inputDigest: this.inputDigest, lastSeq: this.seq + 1, diagnostics: this.diagnostics });
    if (!this.jsonl && result.status === "succeeded") {
      this.terminal.stdout.write(result.dependencyDiff ? JSON.stringify(result.dependencyDiff) + "\n" : `Built dist/ with artifact digest ${result.artifactDigest}\n`);
    }
  }
}
