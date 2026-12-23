import {
  ArrowUp,
  BookOpen,
  Check,
  CircleAlert,
  FilePlus2,
  Loader2,
  PenLine,
  Send,
  Settings2,
  ShieldCheck, Sparkles, Square, Wrench, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { AgentSessionConfig } from "../agent/contracts";
import { validationSummary, type ToolChip } from "./agent-thread-state";
import type { AgentThread } from "./useAgentThread";
import "./agent-panel.css";
import { Button, Textarea } from "./ui";

type Props = {
  thread: AgentThread;
  sessionConfig: AgentSessionConfig;
  onOpenSettings: () => void;
  suggestions?: string[];
  proposalReady?: boolean;
  proposalError?: string;
  recoverAvailable?: boolean;
  historyAvailable?: boolean;
  applyBlocked?: boolean;
  staleRecovery?: { reason: string; checkpointId: string; files: Array<{ path: string; base?: string; candidate?: string }> } | null;
  restoredProposal?: { sourceRevision: number; files: Array<{ path: string; base?: string; candidate?: string }>; provenance: { parentConversationId: string; parentCheckpointId: string; parentSequence: number } } | null;
  onRedoRestore?: () => void;
  onStartLinkedAttempt?: () => void;
  onOpenHistory?: () => void;
};

export function AgentPanel({ thread, sessionConfig, onOpenSettings, suggestions = [], proposalReady = true, proposalError, recoverAvailable = false, historyAvailable = false, applyBlocked = false, staleRecovery, restoredProposal, onRedoRestore, onStartLinkedAttempt, onOpenHistory }: Props) {
  const { state, provider, live, blocker, footer, running } = thread;
  const threadRef = useRef<HTMLDivElement>(null);
  const composerRef = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    const element = threadRef.current;
    if (element) element.scrollTop = state.messages.length > 0 || state.tools.length > 0 ? element.scrollHeight : 0;
  }, [state.messages, state.tools, footer.kind]);

  const model = sessionConfig.modelId || "no model";
  const waiting = state.messages.length === 0 && Boolean(thread.draft.trim());
  const descriptionReady = waiting && !live;

  const wasLive = useRef(live);
  const [justConnected, setJustConnected] = useState(false);
  useEffect(() => {
    if (live && !wasLive.current && thread.draft.trim()) {
      setJustConnected(true);
      requestAnimationFrame(() => composerRef.current?.focus());
    }
    if (!live) setJustConnected(false);
    wasLive.current = live;
  }, [live]);
  const pick = (sentence: string) => {
    thread.setDraft(sentence);
    requestAnimationFrame(() => {
      const element = composerRef.current;
      if (!element) return;
      element.focus();
      element.setSelectionRange(sentence.length, sentence.length);
    });
  };
  const send = () => {
    if (!thread.draft.trim()) return;
    if (!live) { onOpenSettings(); return; }
    void thread.submit();
  };

  return (
    <div className="agent-panel">
      {historyAvailable && onOpenHistory && <div className="agent-history-link"><Button variant="secondary" size="sm" onClick={onOpenHistory}>Read saved conversations</Button><span>Read only. It sends nothing to the model.</span></div>}
      <div className="messages agent-thread" ref={threadRef} aria-live="polite" aria-busy={running}>
        {staleRecovery && (
          <section className="agent-recovery-review" aria-label="Preserved stale proposal">
            <h2>Saved sources changed</h2>
            <p>{staleRecovery.reason}</p>
            <details>
              <summary>Inspect preserved proposal ({staleRecovery.files.length} changed files)</summary>
              {staleRecovery.files.map((file) => <section key={file.path}>
                <h3>{file.path}</h3>
                <strong>Saved base</strong><pre>{file.base ?? "(file did not exist)"}</pre>
                <strong>Candidate</strong><pre>{file.candidate ?? "(file removed)"}</pre>
              </section>)}
            </details>
            <Button variant="secondary" onClick={onStartLinkedAttempt} disabled={!staleRecovery.checkpointId}>Start linked attempt from current saved sources</Button>
          </section>
        )}
        {restoredProposal && (
          <section className="agent-recovery-review" aria-label="Restored proposal diff">
            <h2>Restored as a new proposal</h2>
            <p>Candidate files are compared with the owner's current saved source base at revision {restoredProposal.sourceRevision}. The parent conversation and its records remain unchanged. Only candidate files were restored; real outcomes after the checkpoint remain.</p>
            <details open>
              <summary>Inspect current source and candidate ({restoredProposal.files.length} changed files)</summary>
              {restoredProposal.files.map((file) => <section key={file.path}>
                <h3>{file.path}</h3>
                <strong>Current saved source</strong><pre>{file.base ?? "(file did not exist)"}</pre>
                <strong>Restored candidate</strong><pre>{file.candidate ?? "(file removed)"}</pre>
              </section>)}
            </details>
            <Button variant="secondary" onClick={onRedoRestore}>Redo from checkpoint {restoredProposal.provenance.parentCheckpointId}</Button>
          </section>
        )}
        {state.messages.length === 0 && (
          <div className="agent-thread-empty">
            {descriptionReady ? <>
              <h2 id="agent-start" tabIndex={-1}>Your description is ready</h2>
              <p>Connect a model and Konae builds it from these words.</p>
              <Button variant="primary" className="agent-ready-connect" onClick={onOpenSettings}><Settings2 size={13} aria-hidden="true" /> Connect a model</Button>
            </> : justConnected && waiting && live && !running ? <>
              <h2 id="agent-start" tabIndex={-1}>Your description is ready</h2>
              <p>Send it, and Konae builds the app from these words. A change that passes the Gate appears in Preview before you apply it.</p>
            </> : <>
            <h2 id="agent-start" tabIndex={-1}>What should change?</h2>
            <p>{live
              ? "Describe it in one sentence. A change that passes the Gate appears in Preview before you apply it."
              : "Describe it in one sentence. A model you connect makes the change, and you apply it after you see it."}</p>
            {recoverAvailable && !staleRecovery && !thread.recoveryAttempted && <Button variant="secondary" onClick={() => void thread.recover()} disabled={running}>Continue from saved conversation</Button>}
            {suggestions.length > 0 && <>
              <p className="agent-examples-label">Try one</p>
              <ExamplePrompts sentences={suggestions} onPick={pick} />
            </>}
            </>}
            {live && <p className="agent-empty-note">{provider.label} uses your key, saved in this browser.</p>}
          </div>
        )}
        {state.messages.map((message) => (
          <div key={message.id} className={`message ${message.role === "assistant" ? "agent" : "user"}`}>
            {message.role === "assistant" && <span className="message-avatar"><Sparkles size={13} /></span>}
            <p>{message.text}{message.streaming && <i className="agent-caret" />}</p>
          </div>
        ))}
        {state.tools.length > 0 && (
          <div className="agent-tool-strip">
            {state.tools.map((chip) => <ToolChipView key={chip.id} chip={chip} />)}
          </div>
        )}
        {running && <div className="thinking"><i /><i /><i /></div>}
        {state.error && (
          <div className="agent-error" role="alert">
            <CircleAlert size={14} />
            <span>{state.error}</span>
            <button aria-label="Dismiss error" onClick={thread.dismissError}><X size={12} /></button>
          </div>
        )}
      </div>

      {footer.kind !== "empty" && (
        <div className={`agent-proposal ${footer.kind}`}>
          <div className="agent-proposal-files">
            {footer.changedFiles.map((file) => <span key={file} className="agent-file-chip">{file}</span>)}
          </div>
          <p className="agent-proposal-state">
            {footer.kind === "validated" && <><ShieldCheck size={13} /> {validationSummary(footer.checked)}</>}
            {footer.kind === "unvalidated" && <><Loader2 size={13} className="spin" /> Waiting for the Validation Gate.</>}
            {footer.kind === "blocked" && <><CircleAlert size={13} /> <span>The Gate stopped at {stageName(footer.stage)}. {footer.message}</span></>}
          </p>
          {footer.kind === "blocked" && footer.detail && <p className="agent-proposal-detail">{footer.detail}</p>}
          {footer.kind === "blocked" && footer.hint && <p className="agent-proposal-detail">Try this. {footer.hint.remedy}</p>}
          {footer.kind === "blocked" && footer.code && <p className="agent-proposal-detail">Check code: {footer.code}</p>}
          {footer.kind === "blocked" && footer.remainingErrors > 0 && <p className="agent-proposal-detail">{footer.remainingErrors} more {footer.remainingErrors === 1 ? "problem needs" : "problems need"} fixing.</p>}
          {footer.kind === "validated" && !proposalReady && <p className="agent-proposal-detail" role="status">{proposalError ? `The proposal preview could not be prepared. ${proposalError}` : "Preparing the proposal preview before Apply."}</p>}
          {footer.kind === "validated" && footer.warnings.map((warning, index) => (
            <div className="agent-proposal-warning" role="status" key={`${warning.stage}:${index}`}>
              <p><strong>{stageName(warning.stage)}.</strong> {warning.message}</p>
              {warning.detail && <p>{warning.detail}</p>}
              {warning.hint && <p>Try this. {warning.hint.remedy}</p>}
            </div>
          ))}
          {footer.kind === "validated" && footer.owner && (
            <div className="agent-proposal-owner" role="status">
              <CircleAlert size={13} />
              <p><strong>{footer.owner.message}</strong>{footer.owner.detail && <span>{footer.owner.detail}</span>}</p>
            </div>
          )}
          <div className="agent-proposal-actions">
            <button className="agent-discard" onClick={thread.discard}>Discard</button>
            <button className="agent-apply" disabled={applyBlocked || !footer.canApply || running || (footer.kind === "validated" && !proposalReady)} onClick={() => void thread.apply()}>
              <Send size={12} /> Apply
            </button>
          </div>
        </div>
      )}

      <div className="prompt-box">
        <Textarea id="agent-composer" ref={composerRef} aria-label="Message to agent"
          value={thread.draft}
          rows={2}
          placeholder={blocker || "Describe the change."}
          onChange={(event) => thread.setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key !== "Enter" || event.shiftKey) return;
            event.preventDefault();
            send();
          }}
        />
        <div>
          {live && (
            <button className="agent-model-chip" onClick={onOpenSettings} title="Model settings">
              <Settings2 size={11} />
              <span>{blocker || `${provider.label} · ${model}`}</span>
            </button>
          )}
          {running
            ? <button className="agent-stop" onClick={thread.interrupt}><Square size={11} /> Stop</button>
            : live
              ? (
                <button
                  className="agent-send"
                  aria-label="Send"
                  title={blocker}
                  disabled={!thread.draft.trim() || blocker.length > 0}
                  onClick={send}
                >
                  <ArrowUp size={15} />
                </button>
              )
              : !descriptionReady && <Button variant="primary" size="sm" className="agent-connect" onClick={onOpenSettings}><Settings2 size={13} aria-hidden="true" /> Connect a model to send</Button>}
        </div>
      </div>
    </div>
  );
}

function stageName(stage: "sources" | "schema" | "preview-rows" | "actions") {
  return stage === "preview-rows" ? "Preview rows" : stage === "schema" ? "Schema" : stage === "sources" ? "Sources" : "Actions";
}

function ExamplePrompts({ sentences, onPick }: { sentences: string[]; onPick: (sentence: string) => void }) {
  return (
    <div className="agent-examples">
      {sentences.map((sentence) => (
        <button key={sentence} type="button" onClick={() => onPick(sentence)}>{sentence}</button>
      ))}
    </div>
  );
}

function ToolChipView({ chip }: { chip: ToolChip }) {
  const Icon = toolIcon(chip.name);
  return (
    <span className={`agent-tool-chip ${chip.state}`} title={chip.detail}>
      {chip.state === "running" ? <Loader2 size={10} className="spin" /> : <Icon size={10} />}
      <strong>{chip.name}</strong>
      {chip.detail && <small>{chip.detail}</small>}
      {chip.state === "ok" && <Check size={10} />}
      {chip.state === "fail" && <CircleAlert size={10} />}
    </span>
  );
}

function toolIcon(name: string) {
  if (name.startsWith("read")) return BookOpen;
  if (name.startsWith("edit")) return PenLine;
  if (name.startsWith("write")) return FilePlus2;
  if (name.startsWith("validate")) return ShieldCheck;
  if (name.startsWith("preview")) return Wrench;
  return Wrench;
}
