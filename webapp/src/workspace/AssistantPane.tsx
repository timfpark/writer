import { useNavigate, useParams } from "@tanstack/react-router";
import {
  ArrowLeft,
  ArrowUp,
  Download,
  FileText,
  Pause,
  Play,
  Plus,
  RotateCcw,
  SlidersHorizontal,
  Square,
  Trash2,
  X,
} from "lucide-react";
import {
  Fragment,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type KeyboardEvent,
} from "react";
import {
  Button,
  Dialog,
  DialogTrigger,
  Form,
  Menu,
  MenuItem,
  MenuTrigger,
  Popover,
  Tab,
  TabList,
  TabPanel,
  Tabs,
  Text,
  TextArea,
  TextField,
  Tooltip,
  TooltipTrigger,
} from "react-aria-components";
import {
  client,
  type PairWriterStatus,
  type PowerPolicyStatus,
  type ReadSource,
  type ThreadExportFormat,
} from "../api/client";
import { read } from "../api/queries";
import { useWorkspaceTree } from "../api/workspaceChanges";
import controls from "../shell/controls.module.css";
import { regionElement } from "../shell/regions";
import { ariaKeys, keyLabel, pauseKeys } from "../shell/shortcuts";
import {
  chatLivingArtifactSummaries,
  resolveBookRootId,
  type ArtifactsStore,
} from "./artifacts";
import styles from "./AssistantPane.module.css";
import {
  READING_LIMIT_WORDS,
  selectionKey,
  STARTER_PROMPTS,
  type AssistantMessage,
  type ChatThread,
  type ConversationStore,
} from "./conversation";
import { useEditorBridge, useEditorSummary } from "./editorBridge";
import type { FindingsStore, ReviewStatus, TrackedFinding } from "./findings";
import { FindingsTab } from "./FindingsTab";
import {
  countWords,
  formatWords,
  parseReplyInline,
  scopeLabel,
} from "./reading";
import { ReferenceTab } from "./ReferenceTab";

export type AssistantTab = "findings" | "reference" | "chat";

function statusLabel(
  reviewStatus: ReviewStatus,
  power: PowerPolicyStatus,
  showSetupNotice: boolean,
  readinessStatus: PairWriterStatus | null,
): string {
  if (showSetupNotice && readinessStatus) {
    switch (readinessStatus.issue) {
      case "notConfigured":
        return "Not configured";
      case "modelMissing":
        return "Model missing";
      case "runtimeUnreachable":
        return readinessStatus.provider === "ollama"
          ? "Ollama unavailable"
          : "Unavailable";
      default:
        return "Not ready";
    }
  }
  switch (reviewStatus) {
    case "paused":
      return "Paused by you";
    case "autoPausedLowBattery":
      return "Auto-paused on low battery";
    case "reviewing":
      return power.source === "battery"
        ? "Reviewing prose · On battery"
        : "Reviewing prose";
    case "waiting":
      return power.source === "battery"
        ? "Waiting for pause · On battery"
        : "Waiting for pause";
    default:
      return power.source === "battery" ? "Idle · On battery" : "Idle";
  }
}

function truncate(text: string, max: number): string {
  const collapsed = text.replace(/\s+/g, " ").trim();
  if (collapsed.length <= max) return collapsed;
  return `${collapsed.slice(0, max - 1).trimEnd()}…`;
}

function setupHeading(status: PairWriterStatus): string {
  switch (status.issue) {
    case "notConfigured":
      return "Pair writer is not configured";
    case "modelMissing":
      return status.model
        ? `Model “${status.model}” is not available`
        : "Pair-writer model is missing";
    case "runtimeUnreachable":
      return status.provider === "ollama"
        ? "Ollama is not reachable"
        : "Pair writer is unreachable";
    default:
      return "Pair writer is not ready";
  }
}

// ADR 0011 and ADR 0012's assistant pane: top status line with global Pause,
// Findings and Chat tabs, passage-finding handoffs, threads, reading summary,
// mirrored selection chip, `+ Context`, streaming with `Stop`, quote links,
// `What it read` disclosures, edited-document revival, and setup/error states.
export function AssistantPane({
  store,
  findingsStore,
  artifactsStore,
  activeTab,
  onTabChange,
  onOpenModelSettings,
  onRevealWriting,
}: {
  store: ConversationStore;
  findingsStore: FindingsStore;
  artifactsStore: ArtifactsStore;
  activeTab: AssistantTab;
  onTabChange: (tab: AssistantTab) => void;
  onOpenModelSettings?: () => void;
  onRevealWriting?: () => void;
}) {
  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const findingsSnapshot = useSyncExternalStore(
    findingsStore.subscribe,
    findingsStore.getSnapshot,
  );
  const artifactsSnapshot = useSyncExternalStore(
    artifactsStore.subscribe,
    artifactsStore.getSnapshot,
  );
  const bridge = useEditorBridge();
  const editorSummary = useEditorSummary();
  const { items } = useWorkspaceTree();
  const { documentId } = useParams({ strict: false });
  const navigate = useNavigate();

  const openDocumentId = documentId ?? null;
  const workspaceDocs = useMemo(
    () => (items ?? []).filter((item) => item.kind === "document"),
    [items],
  );
  const docsById = useMemo(
    () => new Map(workspaceDocs.map((doc) => [doc.id, doc])),
    [workspaceDocs],
  );
  const docTitlesById = useMemo(
    () => new Map(workspaceDocs.map((doc) => [doc.id, doc.title])),
    [workspaceDocs],
  );
  const openDoc = openDocumentId
    ? (docsById.get(openDocumentId) ?? null)
    : null;
  const activeBookRootId = useMemo(
    () => resolveBookRootId(items, openDocumentId),
    [items, openDocumentId],
  );
  const scopeTitle = useMemo(() => {
    if (!activeBookRootId) {
      return openDocumentId
        ? "Loading book…"
        : "Open a document to view reference notes";
    }
    const rootItem = items?.find((item) => item.id === activeBookRootId);
    return rootItem ? `Book: ${rootItem.title}` : "Active book";
  }, [items, activeBookRootId, openDocumentId]);
  const scopedArtifactEntries = useMemo(
    () =>
      activeBookRootId && artifactsSnapshot.bookRootId === activeBookRootId
        ? artifactsSnapshot.entries
        : [],
    [activeBookRootId, artifactsSnapshot.bookRootId, artifactsSnapshot.entries],
  );
  const chatArtifacts = useMemo(
    () =>
      openDocumentId ? chatLivingArtifactSummaries(scopedArtifactEntries) : [],
    [openDocumentId, scopedArtifactEntries],
  );

  const activeThread = snapshot.activeThread;
  const streamingThread = snapshot.streamingThread;

  const [confirmingDeleteKey, setConfirmingDeleteKey] = useState<string | null>(
    null,
  );
  const confirmingHeaderDelete =
    activeThread !== null &&
    confirmingDeleteKey === `header:${activeThread.id}`;
  const [contextOpen, setContextOpen] = useState(false);
  const [contextNote, setContextNote] = useState<string | null>(null);
  const [loadingContextId, setLoadingContextId] = useState<string | null>(null);
  const [exporting, setExporting] = useState(false);
  const [draftHashState, setDraftHashState] = useState<{
    documentId: string;
    version: string;
    sha256: string;
  } | null>(null);

  const transcriptRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const backButtonRef = useRef<HTMLButtonElement>(null);
  const newChatButtonRef = useRef<HTMLButtonElement>(null);
  const listViewRef = useRef<HTMLDivElement>(null);
  // Set only by explicit navigation clicks inside the pane so switching
  // documents in the navigator never steals focus from the editor.
  const pendingFocusViewRef = useRef<"list" | "thread" | null>(null);

  // If F6 landed on the assistant landmark before this lazy chunk mounted,
  // move focus straight to the active view's focus target.
  useEffect(() => {
    if (document.activeElement !== regionElement("assistant")) return;
    const target = regionElement("assistant")?.querySelector<HTMLElement>(
      "[data-focus-target]",
    );
    target?.focus({ preventScroll: true });
  }, []);

  useEffect(() => {
    const requested = pendingFocusViewRef.current;
    if (!requested || activeTab !== "chat" || requested !== snapshot.view) {
      return;
    }
    pendingFocusViewRef.current = null;
    if (snapshot.view === "list") {
      if (newChatButtonRef.current && !newChatButtonRef.current.disabled) {
        newChatButtonRef.current.focus({ preventScroll: true });
      } else {
        listViewRef.current?.focus({ preventScroll: true });
      }
    } else if (
      inputRef.current &&
      openDocumentId !== null &&
      !(activeThread !== null && activeThread.documentId !== openDocumentId)
    ) {
      inputRef.current.focus({ preventScroll: true });
    } else {
      backButtonRef.current?.focus({ preventScroll: true });
    }
  }, [activeTab, snapshot.view, activeThread, openDocumentId]);

  useEffect(() => {
    const transcript = transcriptRef.current;
    if (!transcript || !activeThread || activeThread.messages.length === 0) {
      return;
    }
    transcript.scrollTop = transcript.scrollHeight;
  }, [activeThread]);

  // Grow the message box with its text up to its maximum height, then scroll.
  useLayoutEffect(() => {
    const input = inputRef.current;
    if (!input) return;
    input.style.blockSize = "";
    if (snapshot.draft) input.style.blockSize = `${input.scrollHeight}px`;
  }, [snapshot.draft]);

  const activeSelection = useMemo(() => {
    if (!openDocumentId || editorSummary?.documentId !== openDocumentId) {
      return null;
    }
    const sel = editorSummary.selection;
    const key = selectionKey(sel);
    if (!sel || !key || key === snapshot.ignoredSelectionKey) return null;
    return { ...sel, key };
  }, [openDocumentId, editorSummary, snapshot.ignoredSelectionKey]);

  // Reading plan preview shown above the composer before sending.
  const openDocWordCount =
    openDocumentId && editorSummary?.documentId === openDocumentId
      ? editorSummary.wordCount
      : 0;
  const openDocScope =
    openDocWordCount > READING_LIMIT_WORDS
      ? activeSelection
        ? "aroundSelection"
        : "aroundCursor"
      : "whole";
  const openDocReadWords = Math.min(openDocWordCount, READING_LIMIT_WORDS);
  const artifactReadingWords = chatArtifacts.reduce(
    (sum, item) => sum + item.wordCount,
    0,
  );
  const extraContextWords = snapshot.extraContext.reduce(
    (sum, doc) => sum + doc.wordCount,
    0,
  );
  const readingTotalWords =
    openDocReadWords + artifactReadingWords + extraContextWords;
  const remainingContextWords = Math.max(
    0,
    READING_LIMIT_WORDS - readingTotalWords,
  );

  const isPendingHere =
    snapshot.pendingSend !== null &&
    snapshot.pendingSend.documentId === openDocumentId &&
    snapshot.pendingSend.threadId === (activeThread?.id ?? null);
  const isStreamingAny =
    snapshot.streamingThreadId !== null || snapshot.pendingSend !== null;
  const isStreamingHere =
    (activeThread !== null &&
      (snapshot.streamingThreadId === activeThread.id ||
        activeThread.streaming)) ||
    isPendingHere;

  // Compute the current draft's SHA-256 lazily when editorSummary.version
  // changes so revival detection compares full SHA-256 digests against
  // `thread.lastTurnDraftSnapshotId` without slicing opaque revisions.
  const editorVersion =
    openDocumentId && editorSummary?.documentId === openDocumentId
      ? editorSummary.version
      : null;
  const lastTurnDraftSnapshotId = activeThread?.lastTurnDraftSnapshotId ?? null;
  useEffect(() => {
    if (
      !openDocumentId ||
      !editorVersion ||
      !activeThread ||
      activeThread.documentId !== openDocumentId ||
      !lastTurnDraftSnapshotId ||
      isStreamingHere
    ) {
      return undefined;
    }
    let cancelled = false;
    void store.getDraftSha256(openDocumentId, editorVersion).then((sha256) => {
      if (cancelled || !sha256) return;
      setDraftHashState({
        documentId: openDocumentId,
        version: editorVersion,
        sha256,
      });
    });
    return () => {
      cancelled = true;
    };
  }, [
    store,
    openDocumentId,
    editorVersion,
    activeThread,
    lastTurnDraftSnapshotId,
    isStreamingHere,
  ]);

  const currentDraftSha256 =
    openDocumentId &&
    editorVersion &&
    draftHashState &&
    draftHashState.documentId === openDocumentId &&
    draftHashState.version === editorVersion
      ? draftHashState.sha256
      : null;

  const documentEditedSinceChat =
    activeThread !== null &&
    openDocumentId !== null &&
    activeThread.documentId === openDocumentId &&
    !activeThread.documentDeleted &&
    activeThread.lastTurnDraftSnapshotId !== null &&
    !isStreamingHere &&
    currentDraftSha256 !== null &&
    currentDraftSha256 !== activeThread.lastTurnDraftSnapshotId;

  const isOtherDocThread =
    activeThread !== null &&
    (activeThread.documentDeleted ||
      activeThread.documentId !== openDocumentId);
  const otherDocExists =
    activeThread !== null &&
    !activeThread.documentDeleted &&
    (items === undefined || docsById.has(activeThread.documentId));
  const isReady = snapshot.readiness.status?.ready === true;
  const showSetupNotice =
    snapshot.readiness.checked &&
    snapshot.readiness.status !== null &&
    !snapshot.readiness.status.ready;

  // When a setup notice is visible, recheck readiness whenever the window
  // regains focus or becomes visible so starting Ollama or pulling the model
  // clears the notice without reloading the page.
  useEffect(() => {
    if (!showSetupNotice) return undefined;
    function recheck() {
      if (document.visibilityState === "hidden") return;
      if (store.getSnapshot().readiness.checking) return;
      void store.checkReadiness();
    }
    globalThis.addEventListener("focus", recheck);
    document.addEventListener("visibilitychange", recheck);
    return () => {
      globalThis.removeEventListener("focus", recheck);
      document.removeEventListener("visibilitychange", recheck);
    };
  }, [showSetupNotice, store]);

  const hasPendingAbChoice =
    activeThread?.messages.some(
      (m) =>
        m.role === "assistant" &&
        m.abComparison !== null &&
        m.abComparison !== undefined,
    ) ?? false;

  const canSendInCurrentContext =
    openDocumentId !== null &&
    !isOtherDocThread &&
    !isStreamingAny &&
    !hasPendingAbChoice;
  const sendDisabled =
    !canSendInCurrentContext || !isReady || !snapshot.draft.trim();

  const thisDocThreads = snapshot.docThreads;
  const otherStreaming =
    (snapshot.streamingThreadId !== null &&
      snapshot.streamingThreadId !== activeThread?.id) ||
    (snapshot.pendingSend !== null && !isPendingHere) ||
    snapshot.threads.some((t) => t.id !== activeThread?.id && t.streaming);
  const otherUnread =
    snapshot.threads.some((t) => t.id !== activeThread?.id && t.unread) ||
    snapshot.docThreads.some((t) => t.id !== activeThread?.id && t.unread);
  const otherActivitySignal = otherStreaming
    ? "streaming"
    : otherUnread
      ? "unread"
      : null;

  function handleShowThreadList() {
    setConfirmingDeleteKey(null);
    pendingFocusViewRef.current = "list";
    store.showThreadList();
  }

  function handleSelectThread(threadId: string) {
    setConfirmingDeleteKey(null);
    pendingFocusViewRef.current = "thread";
    store.selectThread(threadId);
  }

  function focusAfterConfirmClose(section: "header" | "doc" | "all") {
    if (section === "header") {
      if (inputRef.current && openDocumentId !== null) {
        inputRef.current.focus({ preventScroll: true });
      } else {
        backButtonRef.current?.focus({ preventScroll: true });
      }
    } else if (newChatButtonRef.current && !newChatButtonRef.current.disabled) {
      newChatButtonRef.current.focus({ preventScroll: true });
    } else {
      listViewRef.current?.focus({ preventScroll: true });
    }
  }

  function handleStartNewThread() {
    setConfirmingDeleteKey(null);
    pendingFocusViewRef.current = "thread";
    store.startNewThread();
  }

  function handleDiscussFinding(finding: TrackedFinding) {
    setConfirmingDeleteKey(null);
    pendingFocusViewRef.current = "thread";
    store.openFindingThread({
      findingId: finding.findingId,
      documentId: finding.documentId,
      agent: finding.agent,
      agentLabel: finding.agentLabel,
      quote: finding.quote,
      note: finding.note,
      passages: finding.passages.map((p) => ({
        documentId: p.documentId,
        contentHash: p.contentHash,
        blockKind: p.blockKind,
        quote: p.quote,
        snapshotId: p.snapshotId,
      })),
    });
    onTabChange("chat");
  }

  async function openFindingSource(
    source: ReadSource,
    finding: TrackedFinding,
  ) {
    if (!source.snapshotId) return;
    const title = source.title ?? openDoc?.title ?? "Document";
    const subtitle = `${scopeLabel(source.scope ?? "whole")} · ${formatWords(source.wordCount)} · as read`;
    const opened = await store.openSnapshotSource({
      snapshotId: source.snapshotId,
      documentId: source.documentId ?? finding.documentId,
      title,
      subtitle,
    });
    if (opened) onRevealWriting?.();
  }

  function onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (event.key !== "Enter" || event.shiftKey) return;
    if (event.nativeEvent.isComposing) return;
    event.preventDefault();
    if (!sendDisabled) void store.send();
  }

  async function toggleContextDocument(docId: string, title: string) {
    setContextNote(null);
    if (snapshot.extraContext.some((c) => c.documentId === docId)) {
      store.removeContextDocument(docId);
      return;
    }
    setLoadingContextId(docId);
    try {
      const content = await read(
        client.GET("/api/v1/documents/{documentId}/content", {
          params: { path: { documentId: docId } },
        }),
      );
      const words = countWords(content.markdown);
      if (readingTotalWords + words > READING_LIMIT_WORDS) {
        setContextNote(
          `“${title}” (${formatWords(words)}) would exceed the ${formatWords(READING_LIMIT_WORDS)} limit.`,
        );
        return;
      }
      store.addContextDocument({
        documentId: docId,
        title,
        markdown: content.markdown,
        wordCount: words,
      });
      setContextOpen(false);
    } catch {
      setContextNote(`Could not read “${title}”.`);
    } finally {
      setLoadingContextId(null);
    }
  }

  function handleJumpToPassage(targetDocId: string, quote: string) {
    if (targetDocId === openDocumentId) {
      bridge.highlightQuote(targetDocId, quote);
      return;
    }
    bridge.highlightQuote(targetDocId, quote);
    void navigate({
      to: "/documents/$documentId",
      params: { documentId: targetDocId },
    });
  }

  function openThreadDocument(thread: ChatThread) {
    const targetId = store.prepareOpenDocumentForThread(thread.id);
    if (!targetId) return;
    void navigate({
      to: "/documents/$documentId",
      params: { documentId: targetId },
    });
  }

  async function viewTextThen() {
    if (!activeThread || !activeThread.lastTurnDocumentSnapshotId) return;
    const snapshotId = activeThread.lastTurnDocumentSnapshotId;
    let subtitle: string | undefined;
    let title = activeThread.documentTitle;
    for (let i = activeThread.messages.length - 1; i >= 0; i -= 1) {
      const msg = activeThread.messages[i];
      if (msg?.role === "assistant" && msg.whatItRead) {
        const docSource = msg.whatItRead.sources.find(
          (source) =>
            source.kind === "document" && source.snapshotId === snapshotId,
        );
        if (docSource) {
          title = docSource.title ?? title;
          subtitle = `${scopeLabel(docSource.scope ?? "whole")} · ${formatWords(docSource.wordCount)} · as read`;
          break;
        }
      }
    }
    const opened = await store.openSnapshotSource({
      snapshotId,
      documentId: activeThread.documentId,
      title,
      ...(subtitle ? { subtitle } : {}),
    });
    if (opened) onRevealWriting?.();
  }

  async function openReadSource(source: ReadSource) {
    if (!source.snapshotId || !activeThread) return;
    const title = source.title ?? activeThread.documentTitle;
    const subtitle =
      source.kind === "contextDocument"
        ? `added · ${formatWords(source.wordCount)} · as read`
        : `${scopeLabel(source.scope ?? "whole")} · ${formatWords(source.wordCount)} · as read`;
    const opened = await store.openSnapshotSource({
      snapshotId: source.snapshotId,
      documentId: source.documentId ?? activeThread.documentId,
      title,
      subtitle,
    });
    if (opened) onRevealWriting?.();
  }

  async function handleExportThread(format: ThreadExportFormat) {
    if (!activeThread || exporting) return;
    setExporting(true);
    try {
      await store.exportThread(activeThread.id, format);
    } finally {
      setExporting(false);
    }
  }

  function renderFormattedProse(text: string, canLinkQuotes: boolean) {
    const lines = text.split("\n");
    return (
      <div className={styles.replyBody}>
        {lines.map((line, lineIndex) => {
          if (!line.trim()) return null;
          const segments = parseReplyInline(line);
          return (
            <p key={lineIndex} className={styles.replyParagraph}>
              {segments.map((segment, segIndex) => {
                if (segment.kind === "italic") {
                  return <em key={segIndex}>{segment.text}</em>;
                }
                if (segment.kind === "quote") {
                  const matches =
                    canLinkQuotes &&
                    openDocumentId !== null &&
                    bridge.hasExactQuote(openDocumentId, segment.text);
                  if (matches && openDocumentId !== null) {
                    return (
                      <Button
                        key={segIndex}
                        className={styles.quoteLink}
                        onPress={() => {
                          bridge.highlightQuote(openDocumentId, segment.text);
                          onRevealWriting?.();
                        }}
                      >
                        {`“${segment.text}”`}
                      </Button>
                    );
                  }
                  return (
                    <Fragment key={segIndex}>{`“${segment.text}”`}</Fragment>
                  );
                }
                return <Fragment key={segIndex}>{segment.text}</Fragment>;
              })}
            </p>
          );
        })}
      </div>
    );
  }

  function renderReplyText(message: AssistantMessage) {
    if (message.abComparison && activeThread) {
      const cmp = message.abComparison;
      const submitting = cmp.submittingChoice !== null;
      return (
        <div
          className={styles.abCompare}
          aria-label="Blind A/B reply comparison"
        >
          <p className={styles.abBanner}>
            {cmp.ready
              ? "Blind comparison: choose the reply to keep in this chat (Tie keeps the baseline)."
              : "Running two blind replies sequentially…"}
          </p>
          <div className={styles.abGrid}>
            <section className={styles.abColumn} aria-label="Option A">
              <h4 className={styles.abColumnTitle}>Option A</h4>
              {cmp.replyA ? (
                renderFormattedProse(cmp.replyA, false)
              ) : (
                <p className={styles.readingStatus}>
                  {cmp.activeSlot === "a"
                    ? "Generating Option A…"
                    : "Waiting for Option A…"}
                </p>
              )}
            </section>
            <section className={styles.abColumn} aria-label="Option B">
              <h4 className={styles.abColumnTitle}>Option B</h4>
              {cmp.replyB ? (
                renderFormattedProse(cmp.replyB, false)
              ) : (
                <p className={styles.readingStatus}>
                  {cmp.activeSlot === "b"
                    ? "Generating Option B…"
                    : "Waiting for Option A…"}
                </p>
              )}
            </section>
          </div>
          {cmp.choiceError ? (
            <div className={styles.inlineError} role="alert">
              <span>{cmp.choiceError}</span>
            </div>
          ) : null}
          {cmp.ready ? (
            <div className={styles.abActions}>
              <Button
                className={styles.abChoiceButton}
                isDisabled={submitting}
                onPress={() =>
                  void store.submitAbChoice(
                    activeThread.id,
                    message.turnId,
                    "a",
                  )
                }
              >
                {cmp.submittingChoice === "a" ? "Saving…" : "Prefer A"}
              </Button>
              <Button
                className={styles.abChoiceButton}
                isDisabled={submitting}
                onPress={() =>
                  void store.submitAbChoice(
                    activeThread.id,
                    message.turnId,
                    "b",
                  )
                }
              >
                {cmp.submittingChoice === "b" ? "Saving…" : "Prefer B"}
              </Button>
              <Button
                className={styles.abChoiceButton}
                isDisabled={submitting}
                onPress={() =>
                  void store.submitAbChoice(
                    activeThread.id,
                    message.turnId,
                    "tie",
                  )
                }
              >
                {cmp.submittingChoice === "tie" ? "Saving…" : "Tie"}
              </Button>
            </div>
          ) : null}
        </div>
      );
    }
    if (message.streaming && !message.text) {
      return (
        <p className={styles.readingStatus}>
          {`Reading ${formatWords(message.readingWords)}…`}
        </p>
      );
    }
    if (!message.text && message.stopped) {
      return (
        <p className={styles.stoppedNote}>Stopped before the reply started.</p>
      );
    }
    // Defer exact-quote matching until streaming ends so rapid token updates
    // never scan a large manuscript while the writer is typing.
    const canLinkQuotes =
      !message.streaming &&
      openDocumentId !== null &&
      activeThread?.documentId === openDocumentId;
    // Depend on editorSummary?.version via render so quote links downgrade to
    // plain text once a passage is edited.
    void editorSummary?.version;

    return renderFormattedProse(message.text, canLinkQuotes);
  }

  const otherContextCandidates = workspaceDocs.filter(
    (doc) => doc.id !== openDocumentId,
  );

  const setupNotice =
    showSetupNotice && snapshot.readiness.status ? (
      <output className={styles.notice}>
        <div className={styles.noticeBody}>
          <p className={styles.noticeTitle}>
            {setupHeading(snapshot.readiness.status)}
          </p>
          <p className={styles.noticeText}>
            {snapshot.readiness.status.detail ??
              "Configure a pair-writer provider in the service."}{" "}
            See <code>service/README.md</code> for setup steps.
          </p>
        </div>
        <Button
          className={styles.smallButton}
          isDisabled={snapshot.readiness.checking}
          onPress={() => void store.checkReadiness()}
        >
          Check again
        </Button>
      </output>
    ) : null;

  function renderThreadRow(
    thread: ChatThread,
    section: "doc" | "all",
    meta: string,
  ) {
    const confirmKey = `${section}:${thread.id}`;
    const confirmingRowDelete = confirmingDeleteKey === confirmKey;
    const isThreadStreaming =
      snapshot.streamingThreadId === thread.id || thread.streaming;
    const signal = isThreadStreaming
      ? "streaming"
      : thread.unread
        ? "unread"
        : null;

    if (confirmingRowDelete) {
      return (
        <li key={thread.id} className={styles.rowConfirm}>
          <span className={styles.confirmText}>
            {`Delete “${truncate(thread.title, 32)}”?`}
          </span>
          <div className={styles.confirmButtons}>
            <Button
              className={styles.smallButton}
              onPress={() => {
                setConfirmingDeleteKey(null);
                focusAfterConfirmClose(section);
              }}
            >
              Cancel
            </Button>
            <Button
              className={`${styles.smallButton} ${styles.confirmDelete}`}
              onPress={() => {
                store.deleteThread(thread.id);
                setConfirmingDeleteKey(null);
                focusAfterConfirmClose(section);
              }}
            >
              Confirm delete
            </Button>
          </div>
        </li>
      );
    }

    return (
      <li key={thread.id} className={styles.threadRow}>
        <Button
          className={styles.threadItem}
          data-current={thread.id === activeThread?.id ? "true" : undefined}
          onPress={() => handleSelectThread(thread.id)}
        >
          <span className={styles.threadItemBody}>
            <span className={styles.threadItemTitle}>{thread.title}</span>
            <span className={styles.threadItemMeta}>{meta}</span>
          </span>
          {signal ? (
            <>
              <span className={styles.srOnly}>
                {signal === "streaming" ? " (replying)" : " (unread reply)"}
              </span>
              <span
                className={styles.dot}
                data-signal={signal}
                aria-hidden="true"
              />
            </>
          ) : null}
        </Button>
        <Button
          className={styles.rowDeleteButton}
          aria-label={`Delete ${thread.title}`}
          onPress={() => setConfirmingDeleteKey(confirmKey)}
        >
          <Trash2 aria-hidden size={14} />
        </Button>
      </li>
    );
  }

  const pinnedFinding = activeThread?.pinnedFinding ?? null;
  void editorSummary?.version;
  const pinnedQuoteMatches =
    pinnedFinding !== null &&
    !isOtherDocThread &&
    openDocumentId !== null &&
    bridge.hasExactQuote(openDocumentId, pinnedFinding.quote);

  const chatContent =
    snapshot.view === "list" ? (
      <div ref={listViewRef} className={styles.tabBody} tabIndex={-1}>
        <div className={styles.header}>
          <div className={styles.headerRow}>
            <h2 className={styles.listHeading}>Chats</h2>
            <Button
              ref={newChatButtonRef}
              className={styles.newChatButton}
              onPress={handleStartNewThread}
              isDisabled={!openDocumentId}
              data-focus-target={openDocumentId ? "" : undefined}
            >
              <Plus aria-hidden size={14} />
              <span>New chat</span>
            </Button>
          </div>
        </div>

        {setupNotice}

        <div className={styles.listBody}>
          {openDocumentId ? (
            <section className={styles.threadSection}>
              <h3 className={styles.sectionHeading}>This document</h3>
              {thisDocThreads.length === 0 ? (
                <p className={styles.emptySection}>
                  No chats for this document yet.
                </p>
              ) : (
                <>
                  <ul className={styles.threadList}>
                    {thisDocThreads.map((thread) => {
                      const turns = Math.max(
                        thread.turnCount,
                        thread.messages.filter((m) => m.role === "writer")
                          .length,
                      );
                      const meta =
                        snapshot.streamingThreadId === thread.id ||
                        thread.streaming
                          ? "Replying…"
                          : turns === 1
                            ? "1 message"
                            : `${turns} messages`;
                      return renderThreadRow(thread, "doc", meta);
                    })}
                  </ul>
                  {snapshot.docNextCursor ? (
                    <Button
                      className={styles.loadMoreButton}
                      isDisabled={snapshot.loadingMoreDoc}
                      onPress={() => void store.loadMoreDocumentThreads()}
                    >
                      {snapshot.loadingMoreDoc
                        ? "Loading…"
                        : "Load more chats for this document"}
                    </Button>
                  ) : null}
                </>
              )}
            </section>
          ) : null}

          <section className={styles.threadSection}>
            <h3 className={styles.sectionHeading}>All chats</h3>
            {snapshot.threads.length === 0 ? (
              <p className={styles.emptySection}>No chats yet.</p>
            ) : (
              <>
                <ul className={styles.threadList}>
                  {snapshot.threads.map((thread) => {
                    const deleted =
                      thread.documentDeleted ||
                      (items !== undefined && !docsById.has(thread.documentId));
                    const meta = deleted
                      ? `${thread.documentTitle} · Deleted document`
                      : thread.documentTitle;
                    return renderThreadRow(thread, "all", meta);
                  })}
                </ul>
                {snapshot.allNextCursor ? (
                  <Button
                    className={styles.loadMoreButton}
                    isDisabled={snapshot.loadingMoreAll}
                    onPress={() => void store.loadMoreAllThreads()}
                  >
                    {snapshot.loadingMoreAll ? "Loading…" : "Load more chats"}
                  </Button>
                ) : null}
              </>
            )}
          </section>
        </div>
      </div>
    ) : (
      <div className={styles.tabBody}>
        <div className={styles.header}>
          <div className={styles.headerRow}>
            <Button
              ref={backButtonRef}
              className={styles.backButton}
              onPress={handleShowThreadList}
            >
              <ArrowLeft aria-hidden size={14} />
              <span>Chats</span>
              {otherActivitySignal ? (
                <>
                  <span className={styles.srOnly}>
                    {otherActivitySignal === "streaming"
                      ? " (replying in another chat)"
                      : " (unread reply in another chat)"}
                  </span>
                  <span
                    className={styles.dot}
                    data-signal={otherActivitySignal}
                    aria-hidden="true"
                  />
                </>
              ) : null}
            </Button>

            <div className={styles.headerActions}>
              <Button
                className={styles.headerButton}
                onPress={handleStartNewThread}
                isDisabled={!openDocumentId}
              >
                <Plus aria-hidden size={14} />
                <span>New</span>
              </Button>
              {activeThread &&
              activeThread.persisted &&
              !confirmingHeaderDelete ? (
                <MenuTrigger>
                  <Button
                    className={styles.headerButton}
                    aria-label="Export chat"
                    isDisabled={exporting}
                  >
                    <Download aria-hidden size={14} />
                    <span>Export</span>
                  </Button>
                  <Popover
                    className={styles.exportPopover}
                    placement="bottom end"
                    offset={4}
                  >
                    <Menu
                      className={styles.exportMenu}
                      aria-label="Export format"
                      onAction={(key) => {
                        if (key === "markdown" || key === "json") {
                          void handleExportThread(key);
                        }
                      }}
                    >
                      <MenuItem
                        id="markdown"
                        className={styles.exportMenuItem}
                        textValue="Export as Markdown"
                      >
                        <Text slot="label">Markdown (.md)</Text>
                      </MenuItem>
                      <MenuItem
                        id="json"
                        className={styles.exportMenuItem}
                        textValue="Export as JSON"
                      >
                        <Text slot="label">JSON with snapshots (.json)</Text>
                      </MenuItem>
                    </Menu>
                  </Popover>
                </MenuTrigger>
              ) : null}
              {activeThread && !confirmingHeaderDelete ? (
                <Button
                  className={styles.headerButton}
                  aria-label="Delete chat"
                  onPress={() =>
                    setConfirmingDeleteKey(`header:${activeThread.id}`)
                  }
                >
                  <Trash2 aria-hidden size={14} />
                  <span>Delete</span>
                </Button>
              ) : null}
            </div>
          </div>
          <h2 className={styles.threadHeading}>
            {activeThread ? activeThread.title : "New chat"}
          </h2>
        </div>

        {activeThread && confirmingHeaderDelete ? (
          <section
            className={styles.inlineConfirm}
            aria-label="Confirm delete chat"
          >
            <span className={styles.confirmText}>
              Delete this chat and what it recorded?
            </span>
            <div className={styles.confirmButtons}>
              <Button
                className={styles.smallButton}
                onPress={() => {
                  setConfirmingDeleteKey(null);
                  focusAfterConfirmClose("header");
                }}
              >
                Cancel
              </Button>
              <Button
                className={`${styles.smallButton} ${styles.confirmDelete}`}
                onPress={() => {
                  store.deleteThread(activeThread.id);
                  setConfirmingDeleteKey(null);
                  focusAfterConfirmClose("header");
                }}
              >
                Confirm delete
              </Button>
            </div>
          </section>
        ) : null}

        {setupNotice}

        {isOtherDocThread && activeThread ? (
          <div className={styles.banner}>
            <p className={styles.bannerText}>
              {otherDocExists
                ? `This chat belongs to “${activeThread.documentTitle}”.`
                : `This chat belongs to “${activeThread.documentTitle}” (deleted document).`}
            </p>
            {otherDocExists ? (
              <Button
                className={styles.smallButton}
                onPress={() => openThreadDocument(activeThread)}
              >
                Open document
              </Button>
            ) : activeThread.lastTurnDocumentSnapshotId ? (
              <Button
                className={styles.smallButton}
                onPress={() => void viewTextThen()}
              >
                View text then
              </Button>
            ) : null}
          </div>
        ) : null}

        {documentEditedSinceChat ? (
          <div className={styles.banner}>
            <p className={styles.bannerText}>Document edited since this chat</p>
            <Button
              className={styles.smallButton}
              onPress={() => void viewTextThen()}
            >
              View text then
            </Button>
          </div>
        ) : null}

        {pinnedFinding ? (
          <section
            className={styles.pinnedFinding}
            aria-label={`Pinned ${pinnedFinding.agentLabel} finding`}
          >
            <div className={styles.pinnedHeader}>
              <span className={styles.pinnedAgent}>
                {pinnedFinding.agentLabel}
              </span>
              {pinnedQuoteMatches && openDocumentId !== null ? (
                <Button
                  className={styles.quoteLink}
                  onPress={() => {
                    bridge.highlightQuote(openDocumentId, pinnedFinding.quote);
                    onRevealWriting?.();
                  }}
                >
                  {`“${pinnedFinding.quote}”`}
                </Button>
              ) : (
                <span className={styles.pinnedQuote}>
                  {`“${pinnedFinding.quote}”`}
                </span>
              )}
            </div>
            <p className={styles.pinnedNote}>
              {parseReplyInline(pinnedFinding.note).map((seg, idx) =>
                seg.kind === "italic" ? (
                  <em key={idx}>{seg.text}</em>
                ) : seg.kind === "quote" ? (
                  <Fragment key={idx}>{`“${seg.text}”`}</Fragment>
                ) : (
                  <Fragment key={idx}>{seg.text}</Fragment>
                ),
              )}
            </p>
          </section>
        ) : null}

        <div
          ref={transcriptRef}
          className={styles.transcript}
          role="log"
          aria-label="Conversation"
        >
          {!activeThread ? (
            openDocumentId ? (
              <div className={styles.emptyState}>
                <p className={styles.emptyHint}>
                  Ask your pair writer for advice on this draft. Suggestions
                  stay advice; nothing edits your document.
                </p>
                {!showSetupNotice ? (
                  <div className={styles.starters}>
                    {STARTER_PROMPTS.map((prompt) => (
                      <Button
                        key={prompt}
                        className={styles.starter}
                        isDisabled={!isReady || isStreamingAny}
                        onPress={() => void store.send(prompt)}
                      >
                        {prompt}
                      </Button>
                    ))}
                  </div>
                ) : null}
              </div>
            ) : (
              <p className={styles.emptyHint}>
                Open a document in the navigator to chat with your pair writer.
                Every turn reads the open document as it stands.
              </p>
            )
          ) : activeThread.messages.length === 0 ? (
            <p className={styles.emptyHint}>
              {snapshot.loadingThreadId === activeThread.id ||
              (!activeThread.turnsLoaded && activeThread.turnCount > 0)
                ? "Loading conversation…"
                : pinnedFinding?.agent === "openQuestions"
                  ? "Answer this question below to explore where the scene could go."
                  : "Discuss this finding below. Suggestions stay advice; nothing edits your document."}
            </p>
          ) : (
            <ol className={styles.messages}>
              {activeThread.messages.map((message, messageIndex) => {
                if (message.role === "divider") {
                  return (
                    <li key={message.id} className={styles.divider}>
                      <span>{message.text}</span>
                    </li>
                  );
                }
                if (message.role === "writer") {
                  return (
                    <li
                      key={message.id}
                      className={styles.message}
                      data-role="writer"
                    >
                      <span className={styles.speaker}>You</span>
                      {message.selectionQuote ? (
                        <span className={styles.turnMeta}>
                          {`Selection: “${truncate(message.selectionQuote, 60)}”`}
                        </span>
                      ) : null}
                      {message.contextTitles.length > 0 ? (
                        <span className={styles.turnMeta}>
                          {`Context: ${message.contextTitles.join(", ")}`}
                        </span>
                      ) : null}
                      <p className={styles.text}>{message.text}</p>
                    </li>
                  );
                }
                const isLatestMessage =
                  messageIndex === activeThread.messages.length - 1;
                return (
                  <li
                    key={message.id}
                    className={styles.message}
                    data-role="assistant"
                  >
                    <span className={styles.speaker}>Pair writer</span>
                    <div className={styles.assistantCard}>
                      {renderReplyText(message)}
                      {message.stopped ? (
                        <p className={styles.stoppedBadge}>Stopped</p>
                      ) : null}
                      {message.error ? (
                        <div className={styles.inlineError} role="alert">
                          <span>{message.error}</span>
                          {isLatestMessage ? (
                            <Button
                              className={styles.smallButton}
                              isDisabled={
                                isStreamingAny ||
                                !openDocumentId ||
                                isOtherDocThread
                              }
                              onPress={() =>
                                void store.retry(activeThread.id, message.id)
                              }
                            >
                              <RotateCcw aria-hidden size={13} />
                              <span>Retry</span>
                            </Button>
                          ) : null}
                        </div>
                      ) : null}
                      {!message.streaming &&
                      !message.error &&
                      message.whatItRead ? (
                        <details className={styles.audit}>
                          <summary className={styles.auditSummary}>
                            What it read
                          </summary>
                          <div className={styles.auditBody}>
                            <ul className={styles.sourceList}>
                              {message.whatItRead.sources.map((source, idx) => {
                                const canOpen =
                                  (source.kind === "document" ||
                                    source.kind === "contextDocument") &&
                                  source.snapshotId !== null;
                                return (
                                  <li key={idx} className={styles.sourceItem}>
                                    {canOpen ? (
                                      <Button
                                        className={styles.sourceLink}
                                        onPress={() =>
                                          void openReadSource(source)
                                        }
                                      >
                                        <FileText aria-hidden size={13} />
                                        <span>{source.label}</span>
                                      </Button>
                                    ) : (
                                      <span>{source.label}</span>
                                    )}
                                  </li>
                                );
                              })}
                            </ul>
                            <p className={styles.auditFact}>
                              {`Why it ran: ${message.whatItRead.reason}`}
                            </p>
                            <p className={styles.auditFact}>
                              {`Model: ${message.whatItRead.model}`}
                            </p>
                            {message.whatItRead.promptVersion ? (
                              <p className={styles.auditFact}>
                                {`Prompt: ${message.whatItRead.promptVersion}`}
                              </p>
                            ) : null}
                          </div>
                        </details>
                      ) : null}
                    </div>
                  </li>
                );
              })}
            </ol>
          )}
        </div>

        {openDocumentId && !isOtherDocThread ? (
          <div className={styles.readingBar}>
            <div className={styles.readingSummary}>
              <span>
                {[
                  openDoc?.title ?? "Document",
                  scopeLabel(openDocScope),
                  ...chatArtifacts.map((a) => a.title),
                  formatWords(openDocReadWords + artifactReadingWords),
                ].join(" · ")}
              </span>
              {snapshot.extraContext.length > 0 ? (
                <span className={styles.readingTotal}>
                  {`Total ${formatWords(readingTotalWords)}`}
                </span>
              ) : null}
            </div>
            <div className={styles.chips}>
              {activeSelection ? (
                <span className={styles.chip} data-kind="selection">
                  <span className={styles.chipLabel}>
                    {`Selection: “${truncate(activeSelection.text, 34)}”`}
                  </span>
                  <Button
                    className={styles.chipRemove}
                    aria-label="Ignore selection for next message"
                    onPress={() => store.ignoreSelection(activeSelection.key)}
                  >
                    <X aria-hidden size={12} />
                  </Button>
                </span>
              ) : null}
              {snapshot.extraContext.map((doc) => (
                <span key={doc.documentId} className={styles.chip}>
                  <span className={styles.chipLabel}>
                    {`${doc.title} (${formatWords(doc.wordCount)})`}
                  </span>
                  <Button
                    className={styles.chipRemove}
                    aria-label={`Remove ${doc.title} from context`}
                    onPress={() => store.removeContextDocument(doc.documentId)}
                  >
                    <X aria-hidden size={12} />
                  </Button>
                </span>
              ))}
              <DialogTrigger
                isOpen={contextOpen}
                onOpenChange={(open) => {
                  setContextOpen(open);
                  if (!open) setContextNote(null);
                }}
              >
                <Button
                  className={styles.addContext}
                  isDisabled={otherContextCandidates.length === 0}
                >
                  <Plus aria-hidden size={12} />
                  <span>Context</span>
                </Button>
                <Popover
                  className={styles.popover}
                  placement="top start"
                  offset={4}
                >
                  <Dialog
                    className={styles.popoverDialog}
                    aria-label="Add documents to context"
                  >
                    <h3 className={styles.sectionHeading}>
                      {`Add documents (${formatWords(remainingContextWords)} remaining)`}
                    </h3>
                    {contextNote ? (
                      <output className={styles.contextError}>
                        {contextNote}
                      </output>
                    ) : null}
                    <ul className={styles.threadList}>
                      {otherContextCandidates.map((doc) => {
                        const added = snapshot.extraContext.some(
                          (c) => c.documentId === doc.id,
                        );
                        const disabled =
                          loadingContextId === doc.id ||
                          (!added && remainingContextWords === 0);
                        return (
                          <li key={doc.id}>
                            <Button
                              className={styles.threadItem}
                              data-current={added ? "true" : undefined}
                              isDisabled={disabled}
                              onPress={() =>
                                void toggleContextDocument(doc.id, doc.title)
                              }
                            >
                              <span className={styles.threadItemTitle}>
                                {doc.title}
                              </span>
                              <span className={styles.threadItemMeta}>
                                {added
                                  ? "Added"
                                  : remainingContextWords === 0
                                    ? "Limit reached"
                                    : "Add"}
                              </span>
                            </Button>
                          </li>
                        );
                      })}
                    </ul>
                  </Dialog>
                </Popover>
              </DialogTrigger>
            </div>
          </div>
        ) : null}

        {isStreamingAny && !isStreamingHere && streamingThread ? (
          <div className={styles.streamingElsewhere}>
            <span>{`Replying in “${streamingThread.title}”…`}</span>
            <Button
              className={styles.smallButton}
              onPress={() => handleSelectThread(streamingThread.id)}
            >
              View
            </Button>
          </div>
        ) : null}

        <Form
          className={styles.composer}
          onSubmit={(event) => {
            event.preventDefault();
            if (!sendDisabled) void store.send();
          }}
        >
          <TextField
            className={styles.field}
            aria-label="Message the assistant"
            value={snapshot.draft}
            onChange={(value) => store.setDraft(value)}
          >
            <TextArea
              ref={inputRef}
              className={styles.input}
              rows={2}
              placeholder={
                openDocumentId
                  ? isOtherDocThread
                    ? "Open this chat’s document to continue"
                    : "Ask your pair writer"
                  : "Open a document to ask your pair writer"
              }
              data-focus-target=""
              onKeyDown={onKeyDown}
            />
          </TextField>
          <div className={styles.actions}>
            {isStreamingHere ? (
              <Button
                type="button"
                className={styles.stopButton}
                onPress={() => store.stopStreaming()}
              >
                <Square aria-hidden size={13} />
                <span>Stop</span>
              </Button>
            ) : (
              <Button
                type="submit"
                className={`${controls.iconButton} ${styles.send}`}
                aria-label="Send"
                isDisabled={sendDisabled}
              >
                <ArrowUp aria-hidden size={16} strokeWidth={2.5} />
              </Button>
            )}
          </div>
        </Form>
      </div>
    );

  const paneStatus = statusLabel(
    findingsSnapshot.reviewStatus,
    findingsSnapshot.power,
    showSetupNotice,
    snapshot.readiness.status,
  );

  return (
    <div className={styles.assistant}>
      <div className={styles.statusBar}>
        <span
          className={styles.statusText}
          data-status={
            showSetupNotice ? "error" : findingsSnapshot.reviewStatus
          }
        >
          {paneStatus}
        </span>
        <div className={styles.statusActions}>
          {!showSetupNotice ? (
            <TooltipTrigger delay={600}>
              <Button
                className={styles.pauseButton}
                aria-keyshortcuts={ariaKeys(pauseKeys)}
                onPress={() => {
                  if (findingsSnapshot.autoPausedLowBattery) {
                    findingsStore.resumeOnLowBattery();
                  } else {
                    findingsStore.togglePaused();
                  }
                }}
              >
                {findingsSnapshot.autoPausedLowBattery ? (
                  <>
                    <Play aria-hidden size={13} />
                    <span>Resume anyway</span>
                  </>
                ) : findingsSnapshot.paused ? (
                  <>
                    <Play aria-hidden size={13} />
                    <span>Resume</span>
                  </>
                ) : (
                  <>
                    <Pause aria-hidden size={13} />
                    <span>Pause</span>
                  </>
                )}
              </Button>
              <Tooltip className={controls.tooltip} offset={6}>
                {findingsSnapshot.autoPausedLowBattery
                  ? `Resume background review for this session (${keyLabel(pauseKeys)})`
                  : `${findingsSnapshot.paused ? "Resume" : "Pause"} background review (${keyLabel(pauseKeys)})`}
              </Tooltip>
            </TooltipTrigger>
          ) : null}
          {snapshot.abTrialActive && onOpenModelSettings ? (
            <Button
              className={styles.abTrialBadge}
              onPress={onOpenModelSettings}
            >
              A/B trial
            </Button>
          ) : null}
          {onOpenModelSettings ? (
            <TooltipTrigger delay={600}>
              <Button
                className={styles.settingsButton}
                aria-label="Model settings"
                onPress={onOpenModelSettings}
              >
                <SlidersHorizontal aria-hidden size={14} />
              </Button>
              <Tooltip className={controls.tooltip} offset={6}>
                Model settings
              </Tooltip>
            </TooltipTrigger>
          ) : null}
        </div>
      </div>

      <Tabs
        className={styles.tabs}
        selectedKey={activeTab}
        onSelectionChange={(key) => {
          onTabChange(
            key === "findings"
              ? "findings"
              : key === "reference"
                ? "reference"
                : "chat",
          );
        }}
      >
        <TabList className={styles.tabList} aria-label="Assistant views">
          <Tab id="findings" className={styles.tab}>
            <span>Findings</span>
            {findingsSnapshot.activeCount > 0 ? (
              <span className={styles.tabCount}>
                {findingsSnapshot.activeCount}
              </span>
            ) : null}
          </Tab>
          <Tab id="reference" className={styles.tab}>
            <span>Reference</span>
            {scopedArtifactEntries.length > 0 ? (
              <span className={styles.tabCount}>
                {scopedArtifactEntries.length}
              </span>
            ) : null}
          </Tab>
          <Tab id="chat" className={styles.tab}>
            <span>Chat</span>
            {snapshot.signal !== "idle" ? (
              <>
                <span className={styles.srOnly}>
                  {snapshot.signal === "streaming"
                    ? " (replying)"
                    : " (unread reply)"}
                </span>
                <span
                  className={styles.dot}
                  data-signal={snapshot.signal}
                  aria-hidden="true"
                />
              </>
            ) : null}
          </Tab>
        </TabList>

        <TabPanel id="findings" className={styles.tabPanel}>
          <FindingsTab
            store={findingsStore}
            openDocumentId={openDocumentId}
            documentTitles={docTitlesById}
            setupNotice={setupNotice}
            onDiscussFinding={handleDiscussFinding}
            onOpenSnapshotSource={(source, finding) =>
              void openFindingSource(source, finding)
            }
            onJumpToPassage={handleJumpToPassage}
            {...(onRevealWriting ? { onRevealWriting } : {})}
          />
        </TabPanel>

        <TabPanel id="reference" className={styles.tabPanel}>
          <ReferenceTab
            store={artifactsStore}
            bookRootId={activeBookRootId}
            scopeTitle={scopeTitle}
            documentTitles={docTitlesById}
            onJumpToCitation={handleJumpToPassage}
            {...(onRevealWriting ? { onRevealWriting } : {})}
          />
        </TabPanel>

        <TabPanel id="chat" className={styles.tabPanel}>
          {chatContent}
        </TabPanel>
      </Tabs>
    </div>
  );
}
