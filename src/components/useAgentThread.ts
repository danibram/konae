import { useEffect, useMemo, useReducer, useRef, useState } from "react";
import { keyState, PROVIDERS, resolveProvider } from "../agent/catalog";
import type {
  AgentKeyStore,
  AgentProposal,
  AgentSessionConfig,
  KonaeAgent,
  ProviderConfig,
} from "../agent/contracts";
import { isAgentSubmissionNotAdmitted } from "../agent/contracts";
import { readDescribeDraft, writeDescribeDraft } from "./project-draft";
import {
  agentThreadReducer,
  canSubmit,
  carriesSnapshot,
  initialAgentThreadState,
  proposalFooter,
  submitBlocker,
  type AgentThreadSnapshot,
  type AgentThreadState,
  type ProposalFooter,
} from "./agent-thread-state";

export type AgentThreadInput = {
  ensureAgent: () => Promise<KonaeAgent | null>;
  agent: KonaeAgent | null;
  sessionConfig: AgentSessionConfig;
  keyStore: AgentKeyStore;
  threadResetToken: number;
  keyVersion: number;
  onApply: (proposal: AgentProposal) => boolean | ProposalApplyResult | Promise<boolean | ProposalApplyResult>;
  onDiscard: () => void | Promise<void>;
  providers?: readonly ProviderConfig[];
  draftKey?: string;
  draftStorage?: DraftStorage;
};

export type ProposalApplyResult = boolean | { applied: boolean; message?: string; preserveProposal?: boolean };

export type DraftStorage = { getItem: (key: string) => string | null; setItem: (key: string, value: string) => void; removeItem: (key: string) => void };

export type AgentThread = {
  state: AgentThreadState;
  draft: string;
  setDraft: (value: string) => void;
  provider: ProviderConfig;
  live: boolean;
  blocker: string;
  footer: ProposalFooter;
  running: boolean;
  canSend: boolean;
  submit: () => Promise<void>;
  recover: () => Promise<void>;
  recoveryAttempted: boolean;
  apply: () => Promise<void>;
  discard: () => Promise<void>;
  dismissError: () => void;
  interrupt: () => void;
};

export function useAgentThread({
  ensureAgent,
  agent,
  sessionConfig,
  keyStore,
  threadResetToken,
  keyVersion,
  onApply,
  onDiscard,
  providers = PROVIDERS,
  draftKey,
  draftStorage,
}: AgentThreadInput): AgentThread {
  const [state, dispatch] = useReducer(agentThreadReducer, initialAgentThreadState);
  const [recoveryAttempted, setRecoveryAttempted] = useState(false);
  const [draft, setDraftState] = useState(() => readDescribeDraft(draftStorage, draftKey));
  const submitting = useRef(false);
  const threadScope = useRef({ draftKey, threadResetToken });
  if (threadScope.current.draftKey !== draftKey || threadScope.current.threadResetToken !== threadResetToken) {
    threadScope.current = { draftKey, threadResetToken };
  }
  const draftVersion = useRef(0);
  const pendingPrompt = useRef<{ draft: string; clearedAt: number | null; scope: typeof threadScope.current } | null>(null);
  const setDraft = (value: string) => {
    draftVersion.current++;
    setDraftState(value);
    writeDescribeDraft(draftStorage, threadScope.current.draftKey, value);
  };
  const subscription = useRef<{ agent: KonaeAgent; scope: typeof threadScope.current; off: () => void } | null>(null);

  const provider = resolveProvider(providers, sessionConfig.provider);
  const hasKey = useMemo(() => Boolean(keyStore.getKey(provider.id)), [keyStore, provider.id, keyVersion]);
  const live = keyState(hasKey) !== "missing";
  const blocker = live ? submitBlocker(provider, hasKey, sessionConfig.modelId) : "";
  const footer = proposalFooter(state);
  const running = state.busy;

  function undoUnadmittedPrompt() {
    const pending = pendingPrompt.current;
    pendingPrompt.current = null;
    if (!pending || pending.scope !== threadScope.current) return;
    if (pending.clearedAt === draftVersion.current) setDraft(pending.draft);
    dispatch({ type: "unsubmit", text: pending.draft });
  }

  function attach(next: KonaeAgent) {
    const scope = threadScope.current;
    if (subscription.current?.agent === next && subscription.current.scope === scope) return;
    subscription.current?.off();
    subscription.current = {
      agent: next,
      scope,
      off: next.subscribe((event) => {
        if (scope !== threadScope.current) return;
        if (event.type === "error" && event.submission === "not-admitted") undoUnadmittedPrompt();
        dispatch({ type: "event", event, snapshot: carriesSnapshot(event) ? readSnapshot(next) : undefined, keepBusy: submitting.current });
      }),
    };
    if (!submitting.current) dispatch({ type: "settled", snapshot: readSnapshot(next) });
  }

  useEffect(() => {
    if (agent) attach(agent);
    else {
      subscription.current?.off();
      subscription.current = null;
    }
  }, [agent]);

  useEffect(() => () => {
    threadScope.current = { ...threadScope.current };
    subscription.current?.off();
    subscription.current = null;
  }, []);

  useEffect(() => {
    dispatch({ type: "reset" });
    setRecoveryAttempted(false);
    setDraftState(readDescribeDraft(draftStorage, draftKey));
  }, [threadResetToken, draftKey]);

  async function submit() {
    const submittedDraft = draft;
    const text = submittedDraft.trim();
    if (!text || running || submitting.current || blocker) return;
    const scope = threadScope.current;
    const submittedVersion = draftVersion.current;
    submitting.current = true;
    let handle: KonaeAgent | null = null;
    try {
      handle = await ensureAgent();
      if (scope !== threadScope.current) return;
      if (!handle) {
        dispatch({ type: "event", event: { type: "error", message: "The agent failed to load." }, keepBusy: true });
        return;
      }
      attach(handle);
      const currentDraftWasSubmitted = submittedVersion === draftVersion.current;
      if (currentDraftWasSubmitted) setDraft("");
      pendingPrompt.current = { draft: submittedDraft, clearedAt: currentDraftWasSubmitted ? draftVersion.current : null, scope };
      dispatch({ type: "prompt", text });
      await handle.send(text);
    } catch (error) {
      if (scope !== threadScope.current) return;
      if (isAgentSubmissionNotAdmitted(error)) undoUnadmittedPrompt();
      dispatch({ type: "event", event: { type: "error", message: error instanceof Error ? error.message : String(error) }, keepBusy: true });
    } finally {
      pendingPrompt.current = null;
      submitting.current = false;
      if (scope === threadScope.current) dispatch({ type: "settled", snapshot: handle ? readSnapshot(handle) : undefined });
    }
  }

  async function recover() {
    if (running || submitting.current || recoveryAttempted) return;
    setRecoveryAttempted(true);
    const scope = threadScope.current;
    const handle = await ensureAgent();
    if (scope !== threadScope.current) return;
    if (!handle) {
      setRecoveryAttempted(false);
      dispatch({ type: "event", event: { type: "error", message: "The saved proposal could not be recovered." } });
      return;
    }
    attach(handle);
    dispatch({ type: "settled", snapshot: readSnapshot(handle) });
  }

  async function apply() {
    if (submitting.current || running || !footer.canApply || !state.proposal?.validation?.ok) return;
    const files = state.proposal.changedFiles.join(", ");
    let result: Awaited<ReturnType<typeof onApply>>;
    try { result = await onApply(state.proposal); }
    catch (error) {
      dispatch({ type: "note", text: error instanceof Error ? error.message : "Apply could not be confirmed. The proposal remains available." });
      return;
    }
    const applied = typeof result === "boolean" ? result : result.applied;
    if (!applied) {
      if (typeof result !== "boolean" && result.preserveProposal) {
        if (result.message) dispatch({ type: "note", text: result.message });
        return;
      }
      dispatch({ type: "discard" });
      dispatch({ type: "note", text: "The Capsule changed after this was validated, so nothing was applied. Ask again to redo it against the current files." });
      return;
    }
    dispatch({ type: "discard" });
    dispatch({ type: "note", text: `Applied ${files} to the project.` });
  }

  async function discard() {
    if (submitting.current || running) return;
    try { await onDiscard(); }
    catch (error) {
      dispatch({ type: "event", event: { type: "error", message: error instanceof Error ? error.message : "Discard could not be saved." } });
      return;
    }
    dispatch({ type: "discard" });
    dispatch({ type: "note", text: "Discarded the pending changes." });
  }

  return {
    state,
    draft,
    setDraft,
    provider,
    live,
    blocker,
    footer,
    running,
    canSend: canSubmit(state, draft, false, blocker),
    submit,
    recover,
    recoveryAttempted,
    apply,
    discard,
    dismissError: () => dispatch({ type: "dismiss-error" }),
    interrupt: () => subscription.current?.agent.interrupt(),
  };
}

function readSnapshot(agent: KonaeAgent): AgentThreadSnapshot {
  return { proposal: agent.proposal(), gate: agent.applyGateStatus() };
}
