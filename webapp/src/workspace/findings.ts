import type {
  AbChoice,
  BackgroundAgent,
  BlockKind,
  Finding,
  FindingPassage,
  FindingsUpdatedEvent,
  PairWriterStatus,
  PauseChangedEvent,
  PendingReviewAbComparison,
  PersistedFindingCategory,
  PowerChangedEvent,
  PowerPolicyStatus,
  ReviewAbReadyEvent,
  ReviewFindingEvent,
  WhatItRead,
} from "../api/client";
import { isDocumentId, isNotFound } from "../api/queries";
import type { Assistant } from "./conversation";
import type {
  EditorBridge,
  EditorHandle,
  EditorTransactionReport,
  FindingDecorationRange,
  FindingUnderlineStyle,
  PassageDescriptor,
} from "./editorBridge";
import { sha256FallbackHex } from "./reading";

const utf8Encoder = new TextEncoder();

// Hashes a block's text to the same 64-char SHA-256 hex digest computed by
// `split_document_blocks` in `writer-agent`.
export function hashBlockContent(blockKind: BlockKind, text: string): string {
  const canonical = blockKind === "codeBlock" ? text : text.trim();
  return sha256FallbackHex(utf8Encoder.encode(canonical));
}

// ADR 0011 quiet window on AC power (2.5 to 3 s).
export const PAUSE_WINDOW_MS = 2_600;

// ADR 0011 density caps so short drafts stay calm.
export const MAX_FINDINGS_PER_SCENE = 3;
export const MAX_FINDINGS_PER_DOCUMENT = 6;

export type FindingFilter =
  "all" | "prose" | "continuity" | "questions" | "chapter" | "rules";

export const FINDING_FILTERS: readonly {
  id: FindingFilter;
  label: string;
}[] = [
  { id: "all", label: "All" },
  { id: "prose", label: "Prose" },
  { id: "continuity", label: "Continuity" },
  { id: "questions", label: "Questions" },
  { id: "chapter", label: "Chapter" },
  { id: "rules", label: "Rules" },
];

export type ReviewStatus =
  "idle" | "waiting" | "reviewing" | "paused" | "autoPausedLowBattery";

export const DEFAULT_POWER_STATUS: PowerPolicyStatus = {
  source: "ac",
  batteryPercent: null,
  lowPowerMode: false,
  policy: "ac",
  pauseWindowMs: PAUSE_WINDOW_MS,
  backgroundAllowed: true,
  chapterSettledDeferred: false,
  dutyCycleLimited: false,
};

export interface TrackedFinding {
  findingId: string;
  documentId: string;
  passageId: string;
  blockKind: BlockKind;
  contentHash: string;
  sceneIndex: number;
  agent: BackgroundAgent;
  agentLabel: string;
  category: PersistedFindingCategory;
  confidence: number;
  note: string;
  quote: string;
  passages: readonly FindingPassage[];
  style: FindingUnderlineStyle;
  status: "active" | "changed";
  from: number;
  to: number;
  whatItRead: WhatItRead;
}

export interface FindingsSnapshot {
  documentId: string | null;
  findings: readonly TrackedFinding[];
  activeCount: number;
  selectedFindingId: string | null;
  filter: FindingFilter;
  paused: boolean;
  resumeAnyway: boolean;
  autoPausedLowBattery: boolean;
  power: PowerPolicyStatus;
  reviewStatus: ReviewStatus;
  reviewing: boolean;
  pendingComparison: PendingReviewAbComparison | null;
  submittingComparisonChoice: AbChoice | null;
  comparisonError: string | null;
  announcement: { id: number; text: string } | null;
}

export type FindingsAssistant = Pick<
  Assistant,
  | "streamDocumentReview"
  | "listDocumentFindings"
  | "getDocumentPendingReviewComparison"
  | "submitDocumentReviewAbChoice"
  | "replaceFindingOutcome"
  | "deleteFinding"
  | "createDocumentDismissal"
  | "replacePairWriterPause"
>;

interface HashedPassage extends PassageDescriptor {
  contentHash: string;
}

interface PendingReviewBatch {
  documentId: string;
  passageIds: ReadonlySet<string>;
  passagesById: ReadonlyMap<string, HashedPassage>;
  events: readonly ReviewFindingEvent[];
  partial: boolean;
}

interface InFlightReview {
  documentId: string;
  passageIds: ReadonlySet<string>;
  passagesById: ReadonlyMap<string, HashedPassage>;
  changedPassages: readonly HashedPassage[];
  streamedFindings: ReviewFindingEvent[];
  streamedPassageIds: Set<string>;
  receivedAbComparison: boolean;
  controller: AbortController;
}

function underlineStyleFor(agent: BackgroundAgent): FindingUnderlineStyle {
  if (agent === "openQuestions") return "question";
  if (agent === "continuity") return "continuity";
  return "prose";
}

function dismissalKey(agent: BackgroundAgent, quote: string): string {
  return `${agent}\0${quote}`;
}

function stripEmphasisMarkers(text: string): string {
  return text.replace(/\*([^*]+)\*/g, "$1");
}

function countLabel(count: number): string {
  if (count === 0) return "No findings in this document.";
  if (count === 1) return "1 finding in this document.";
  return `${count} findings in this document.`;
}

function computeBackgroundAllowed(
  paused: boolean,
  resumeAnyway: boolean,
  power: PowerPolicyStatus,
): boolean {
  const autoPaused = power.policy === "lowBatteryAutoPaused" && !resumeAnyway;
  return !paused && !autoPaused;
}

// Applies ADR 0011's density caps (max 3 per scene, max 6 per chapter, no
// overlapping underlines, highest-confidence first) to active findings while
// preserving changed cards awaiting the next pause review.
export function applyDensityCaps(
  candidates: readonly TrackedFinding[],
): TrackedFinding[] {
  const changed = candidates.filter((f) => f.status === "changed");
  const active = candidates
    .filter((f) => f.status === "active")
    .sort((a, b) => b.confidence - a.confidence || a.from - b.from);

  const keptActive: TrackedFinding[] = [];
  const perScene = new Map<number, number>();

  for (const finding of active) {
    if (keptActive.length >= MAX_FINDINGS_PER_DOCUMENT) break;
    const sceneCount = perScene.get(finding.sceneIndex) ?? 0;
    if (sceneCount >= MAX_FINDINGS_PER_SCENE) continue;
    const overlaps = keptActive.some(
      (existing) => existing.from < finding.to && finding.from < existing.to,
    );
    if (overlaps) continue;
    keptActive.push(finding);
    perScene.set(finding.sceneIndex, sceneCount + 1);
  }

  return [...keptActive, ...changed].sort((a, b) => a.from - b.from);
}

export interface FindingsStoreOptions {
  pauseWindowMs?: number;
  onUnavailable?: () => void;
  ensureStatusLoaded?: () => Promise<PairWriterStatus | null>;
  onPauseSynced?: (status: {
    paused: boolean;
    resumeAnyway: boolean;
    power: PowerPolicyStatus;
  }) => void;
}

// Manages ADR 0011/0012/0013/0014 pause-triggered SSE background review,
// persisted findings restore & exact-quote reattachment, passage underline
// decorations, edit-versus-delete lifecycle, density caps, persisted
// dismissals, persisted global Pause, battery cadence / low-battery auto-pause,
// and F8 navigation. Owned by WorkspaceShell so it survives overlaid pane
// unmount/remount and never re-renders the editor while typing.
export class FindingsStore {
  private assistant: FindingsAssistant;
  private readonly bridge: EditorBridge;
  private readonly pauseWindowMsOverride: number | undefined;
  private readonly onUnavailable: (() => void) | undefined;
  private readonly ensureStatusLoaded:
    (() => Promise<PairWriterStatus | null>) | undefined;
  private readonly onPauseSynced:
    | ((status: {
        paused: boolean;
        resumeAnyway: boolean;
        power: PowerPolicyStatus;
      }) => void)
    | undefined;
  private readonly listeners = new Set<() => void>();
  private readonly unsubTransaction: () => void;
  private readonly unsubHandle: () => void;

  private openDocumentId: string | null = null;
  private openDocumentTitle = "";
  private findings: TrackedFinding[] = [];
  private selectedFindingId: string | null = null;
  private filter: FindingFilter = "all";
  private paused = false;
  private resumeAnyway = false;
  private power: PowerPolicyStatus = DEFAULT_POWER_STATUS;
  private pauseReviewReady = true;
  private statusLoaded: boolean;
  private chatBusy = false;
  private typingActive = false;
  private disposed = false;

  private readonly dirtyPassageIds = new Set<string>();
  private readonly reviewedHashes = new Map<string, string>();
  private readonly blockHashCache = new Map<string, string>();
  private readonly dismissalsByDoc = new Map<string, Set<string>>();
  private heldReviews: PendingReviewBatch[] = [];
  private inFlight: InFlightReview | null = null;
  private pauseTimer: ReturnType<typeof setTimeout> | null = null;

  private loadSeq = 0;
  private pendingRestore: {
    documentId: string;
    findings: readonly Finding[];
  } | null = null;
  private lastHandle: EditorHandle | null = null;
  private pendingServerSync = false;
  private pendingComparison: PendingReviewAbComparison | null = null;
  private submittingComparisonChoice: AbChoice | null = null;
  private comparisonError: string | null = null;
  private readonly actedReportedIds = new Set<string>();
  private announcement: { id: number; text: string } | null = null;
  private nextAnnouncementId = 1;
  private cachedSnapshot: FindingsSnapshot | null = null;

  constructor(
    assistant: FindingsAssistant,
    bridge: EditorBridge,
    options: FindingsStoreOptions = {},
  ) {
    this.assistant = assistant;
    this.bridge = bridge;
    this.pauseWindowMsOverride = options.pauseWindowMs;
    this.onUnavailable = options.onUnavailable;
    this.ensureStatusLoaded = options.ensureStatusLoaded;
    this.onPauseSynced = options.onPauseSynced;
    this.statusLoaded = options.ensureStatusLoaded === undefined;
    this.unsubTransaction = this.bridge.onTransaction((report) => {
      this.handleTransaction(report);
    });
    this.unsubHandle = this.bridge.onHandleChange((documentId) => {
      this.handleEditorHandleChange(documentId);
    });
  }

  setAssistant(assistant: FindingsAssistant): void {
    this.assistant = assistant;
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  private effectivePauseWindowMs(): number {
    return this.pauseWindowMsOverride ?? this.power.pauseWindowMs;
  }

  private readonly hashBlock = (blockKind: BlockKind, text: string): string => {
    const key = `${blockKind}\0${text}`;
    const cached = this.blockHashCache.get(key);
    if (cached !== undefined) return cached;
    const digest = hashBlockContent(blockKind, text);
    if (this.blockHashCache.size > 1_024) {
      this.blockHashCache.clear();
    }
    this.blockHashCache.set(key, digest);
    return digest;
  };

  private isAutoPausedOnLowBattery(): boolean {
    return (
      !this.paused &&
      this.power.policy === "lowBatteryAutoPaused" &&
      !this.resumeAnyway
    );
  }

  private isBackgroundPaused(): boolean {
    return (
      this.paused ||
      this.isAutoPausedOnLowBattery() ||
      !this.power.backgroundAllowed
    );
  }

  getSnapshot = (): FindingsSnapshot => {
    if (!this.cachedSnapshot) {
      let activeCount = 0;
      for (const f of this.findings) {
        if (f.status === "active") activeCount += 1;
      }
      const autoPausedLowBattery = this.isAutoPausedOnLowBattery();
      const reviewStatus: ReviewStatus = this.paused
        ? "paused"
        : autoPausedLowBattery
          ? "autoPausedLowBattery"
          : this.inFlight
            ? "reviewing"
            : this.typingActive ||
                this.dirtyPassageIds.size > 0 ||
                this.heldReviews.length > 0
              ? "waiting"
              : "idle";
      this.cachedSnapshot = {
        documentId: this.openDocumentId,
        findings: this.findings,
        activeCount,
        selectedFindingId: this.selectedFindingId,
        filter: this.filter,
        paused: this.paused,
        resumeAnyway: this.resumeAnyway,
        autoPausedLowBattery,
        power: this.power,
        reviewStatus,
        reviewing: this.inFlight !== null,
        pendingComparison: this.pendingComparison,
        submittingComparisonChoice: this.submittingComparisonChoice,
        comparisonError: this.comparisonError,
        announcement: this.announcement,
      };
    }
    return this.cachedSnapshot;
  };

  dispose(): void {
    this.disposed = true;
    this.unsubTransaction();
    this.unsubHandle();
    this.clearPauseTimer();
    this.abortInFlight(false);
  }

  applyPairWriterStatus(status: PairWriterStatus): void {
    if (this.disposed) return;
    const prevWindow = this.effectivePauseWindowMs();
    const wasPaused = this.isBackgroundPaused();
    const nextPower = status.power ?? DEFAULT_POWER_STATUS;
    const nextPaused = status.paused ?? false;
    const nextResumeAnyway = status.resumeAnyway ?? false;
    this.statusLoaded = true;
    this.paused = nextPaused;
    this.resumeAnyway = nextResumeAnyway;
    this.power = nextPower;
    this.pauseReviewReady = status.modes?.pauseReview?.ready ?? status.ready;

    const nowPaused = this.isBackgroundPaused();
    if (nowPaused) {
      this.clearPauseTimer();
      this.abortInFlight(true);
    } else if (
      (wasPaused || this.pauseTimer !== null) &&
      !this.chatBusy &&
      this.openDocumentId &&
      (this.dirtyPassageIds.size > 0 || this.heldReviews.length > 0)
    ) {
      if (wasPaused || prevWindow !== this.effectivePauseWindowMs()) {
        this.schedulePauseTimer();
      }
    }
    this.emit();
  }

  applyPauseChanged(event: PauseChangedEvent): void {
    if (this.disposed) return;
    const wasPaused = this.isBackgroundPaused();
    this.statusLoaded = true;
    this.paused = event.paused;
    this.resumeAnyway = event.resumeAnyway;
    this.power = {
      ...this.power,
      backgroundAllowed: computeBackgroundAllowed(
        this.paused,
        this.resumeAnyway,
        this.power,
      ),
    };
    if (this.isBackgroundPaused()) {
      this.clearPauseTimer();
      this.abortInFlight(true);
    } else if (
      wasPaused &&
      !this.chatBusy &&
      this.openDocumentId &&
      (this.dirtyPassageIds.size > 0 || this.heldReviews.length > 0)
    ) {
      this.schedulePauseTimer();
    }
    this.emit();
  }

  applyPowerChanged(event: PowerChangedEvent): void {
    if (this.disposed) return;
    const prevWindow = this.effectivePauseWindowMs();
    const wasPaused = this.isBackgroundPaused();
    this.statusLoaded = true;
    this.power = event.power;
    if (this.isBackgroundPaused()) {
      this.clearPauseTimer();
      this.abortInFlight(true);
    } else if (
      (wasPaused || prevWindow !== this.effectivePauseWindowMs()) &&
      !this.chatBusy &&
      this.openDocumentId &&
      (this.dirtyPassageIds.size > 0 || this.heldReviews.length > 0)
    ) {
      this.schedulePauseTimer();
    }
    this.emit();
  }

  handleFindingsUpdated(event: FindingsUpdatedEvent): void {
    if (this.disposed || event.documentId !== this.openDocumentId) return;
    if (this.inFlight?.documentId === event.documentId) return;
    if (this.pendingComparison !== null) {
      void this.loadPendingReviewComparison(event.documentId, false);
    }
    if (this.typingActive || this.heldReviews.length > 0) {
      this.pendingServerSync = true;
      return;
    }
    void this.loadDocumentFindings(event.documentId, true);
  }

  handleReviewAbReady(event: ReviewAbReadyEvent): void {
    if (this.disposed || event.documentId !== this.openDocumentId) return;
    if (this.pendingComparison?.comparisonId === event.comparisonId) return;
    void this.loadPendingReviewComparison(event.documentId, true);
  }

  private async loadPendingReviewComparison(
    documentId: string,
    announceIfNew: boolean,
  ): Promise<void> {
    if (
      !isDocumentId(documentId) ||
      !this.assistant.getDocumentPendingReviewComparison
    ) {
      return;
    }
    try {
      const response =
        await this.assistant.getDocumentPendingReviewComparison(documentId);
      if (this.disposed || this.openDocumentId !== documentId) return;
      const prevId = this.pendingComparison?.comparisonId ?? null;
      this.pendingComparison = response.comparison;
      this.comparisonError = null;
      if (
        announceIfNew &&
        response.comparison &&
        response.comparison.comparisonId !== prevId
      ) {
        this.announce("Blind review comparison ready in Findings.");
      }
      this.emit();
    } catch {
      // Ignore transient fetch error; reconnect will resync.
    }
  }

  async submitReviewAbChoice(choice: AbChoice): Promise<void> {
    const cmp = this.pendingComparison;
    if (
      !cmp ||
      this.submittingComparisonChoice !== null ||
      !this.assistant.submitDocumentReviewAbChoice
    ) {
      return;
    }
    this.submittingComparisonChoice = choice;
    this.comparisonError = null;
    this.emit();
    try {
      const result = await this.assistant.submitDocumentReviewAbChoice(
        cmp.documentId,
        cmp.comparisonId,
        choice,
      );
      if (this.disposed || this.openDocumentId !== cmp.documentId) return;
      this.pendingComparison = null;
      this.submittingComparisonChoice = null;
      this.comparisonError = null;
      this.pendingRestore = {
        documentId: cmp.documentId,
        findings: result.findings,
      };
      this.tryApplyPendingRestore(cmp.documentId, true);
      const choiceLabel =
        choice === "a" ? "Option A" : choice === "b" ? "Option B" : "Tie";
      this.announce(
        result.trialCompleted
          ? `Recorded ${choiceLabel}. Review A/B trial complete.`
          : `Recorded ${choiceLabel}. Activated chosen findings.`,
      );
      this.emit();
    } catch (err) {
      if (this.disposed) return;
      this.submittingComparisonChoice = null;
      if (isNotFound(err)) {
        this.pendingComparison = null;
        this.comparisonError = null;
        if (this.openDocumentId === cmp.documentId) {
          void this.loadDocumentFindings(cmp.documentId, false);
        }
      } else {
        this.comparisonError =
          "Could not save your choice. Check the service and try again.";
      }
      this.emit();
    }
  }

  resyncAfterReconnect(): void {
    if (this.disposed || !this.openDocumentId) return;
    void this.loadPendingReviewComparison(this.openDocumentId, false);
    if (this.inFlight || this.typingActive || this.heldReviews.length > 0) {
      this.pendingServerSync = true;
      return;
    }
    void this.loadDocumentFindings(this.openDocumentId, true);
  }

  setOpenDocument(documentId: string | null, title: string): void {
    if (documentId === this.openDocumentId) {
      this.openDocumentTitle = title;
      return;
    }
    this.clearPauseTimer();
    this.abortInFlight(false);
    this.openDocumentId = documentId;
    this.openDocumentTitle = title;
    this.findings = [];
    this.selectedFindingId = null;
    this.filter = "all";
    this.typingActive = false;
    this.dirtyPassageIds.clear();
    this.reviewedHashes.clear();
    this.heldReviews = [];
    this.pendingRestore = null;
    this.lastHandle = null;
    this.pendingServerSync = false;
    this.pendingComparison = null;
    this.submittingComparisonChoice = null;
    this.comparisonError = null;
    this.actedReportedIds.clear();
    this.emit();

    if (documentId) {
      void this.loadDocumentFindings(documentId, false);
      void this.loadPendingReviewComparison(documentId, false);
    }
  }

  setFilter(filter: FindingFilter): void {
    if (this.filter === filter) return;
    this.filter = filter;
    this.emit();
  }

  setPaused(paused: boolean): void {
    const nextResumeAnyway = paused ? false : this.resumeAnyway;
    this.updatePauseOnService(paused, nextResumeAnyway);
  }

  resumeOnLowBattery(): void {
    this.updatePauseOnService(false, true);
  }

  togglePaused(): void {
    if (this.paused) {
      this.setPaused(false);
    } else if (this.isAutoPausedOnLowBattery()) {
      this.resumeOnLowBattery();
    } else {
      this.setPaused(true);
    }
  }

  private updatePauseOnService(paused: boolean, resumeAnyway: boolean): void {
    if (
      this.paused === paused &&
      this.resumeAnyway === resumeAnyway &&
      this.statusLoaded
    ) {
      return;
    }
    const wasPaused = this.isBackgroundPaused();
    this.statusLoaded = true;
    this.paused = paused;
    this.resumeAnyway = resumeAnyway;
    this.power = {
      ...this.power,
      backgroundAllowed: computeBackgroundAllowed(
        paused,
        resumeAnyway,
        this.power,
      ),
    };

    if (this.isBackgroundPaused()) {
      this.clearPauseTimer();
      this.abortInFlight(true);
      this.announce("Background review paused.");
    } else if (wasPaused) {
      this.announce("Background review resumed.");
      if (
        !this.chatBusy &&
        this.openDocumentId &&
        (this.dirtyPassageIds.size > 0 || this.heldReviews.length > 0)
      ) {
        this.schedulePauseTimer();
      }
    }
    this.emit();

    void this.assistant
      .replacePairWriterPause({ paused, resumeAnyway })
      .then((server) => {
        if (this.disposed) return;
        this.paused = server.paused;
        this.resumeAnyway = server.resumeAnyway;
        this.power = server.power;
        this.onPauseSynced?.(server);
        if (this.isBackgroundPaused()) {
          this.clearPauseTimer();
          this.abortInFlight(true);
        }
        this.emit();
      })
      .catch(() => {
        // Keep local pause state for this session; next reconnect reconciles.
      });
  }

  setChatBusy(busy: boolean): void {
    if (this.chatBusy === busy) return;
    this.chatBusy = busy;
    if (busy) {
      // ADR 0012: a chat message stops background review until its reply ends.
      this.clearPauseTimer();
      this.abortInFlight(true);
      this.emit();
      return;
    }
    if (
      !this.isBackgroundPaused() &&
      this.openDocumentId &&
      (this.dirtyPassageIds.size > 0 || this.heldReviews.length > 0)
    ) {
      this.schedulePauseTimer();
    }
    this.emit();
  }

  dismissFinding(findingId: string): void {
    const target = this.findings.find((f) => f.findingId === findingId);
    if (!target) return;

    this.findings = this.findings.filter((f) => f.findingId !== findingId);
    if (this.selectedFindingId === findingId) {
      this.selectedFindingId = null;
    }
    this.syncDecorations();
    this.emit();

    if (target.status === "active") {
      const set =
        this.dismissalsByDoc.get(target.documentId) ?? new Set<string>();
      set.add(dismissalKey(target.agent, target.quote));
      this.dismissalsByDoc.set(target.documentId, set);
      void this.assistant
        .createDocumentDismissal(target.documentId, {
          dismissalId: crypto.randomUUID(),
          agent: target.agent,
          quote: target.quote,
        })
        .catch(() => {
          // Dismissal already applied locally; ignore transient network errors.
        });
    } else {
      this.deletePersistedFinding(target.findingId);
    }
  }

  selectFinding(
    findingId: string,
    options: { moveCaret?: boolean; announce?: boolean } = {},
  ): TrackedFinding | null {
    const target = this.findings.find((f) => f.findingId === findingId);
    if (!target) return null;

    this.selectedFindingId = findingId;
    if (this.filter !== "all" && target.category !== this.filter) {
      this.filter = "all";
    }
    this.syncDecorations();

    if (
      target.status === "active" &&
      this.openDocumentId === target.documentId
    ) {
      this.bridge.focusFindingRange(
        target.documentId,
        target.from,
        target.to,
        options.moveCaret ?? false,
      );
    }

    if (options.announce) {
      this.announce(
        `${target.agentLabel}: ${stripEmphasisMarkers(target.note)}`,
      );
    }
    this.emit();
    return target;
  }

  stepFinding(direction: 1 | -1): TrackedFinding | null {
    const active = this.findings.filter((f) => f.status === "active");
    if (active.length === 0) {
      this.announce("No findings in this document.");
      this.emit();
      return null;
    }
    const currentIndex = this.selectedFindingId
      ? active.findIndex((f) => f.findingId === this.selectedFindingId)
      : -1;
    const nextIndex =
      currentIndex === -1
        ? direction === 1
          ? 0
          : active.length - 1
        : (currentIndex + direction + active.length) % active.length;
    const target = active[nextIndex];
    if (!target) return null;
    return this.selectFinding(target.findingId, {
      moveCaret: true,
      announce: true,
    });
  }

  private handleEditorHandleChange(documentId: string | null): void {
    if (this.disposed || !documentId || documentId !== this.openDocumentId) {
      return;
    }
    const handle = this.bridge.activeHandle;
    if (!handle || handle.documentId !== documentId) return;

    if (this.pendingRestore?.documentId === documentId) {
      this.lastHandle = handle;
      this.tryApplyPendingRestore(documentId, false);
      return;
    }
    if (this.lastHandle !== null && this.lastHandle !== handle) {
      // The editor re-registered for the open document (e.g. after external
      // edit reload): restore and reattach against the new document text.
      this.lastHandle = handle;
      void this.loadDocumentFindings(documentId, false);
      return;
    }
    this.lastHandle = handle;
    if (this.findings.length > 0) {
      this.syncDecorations();
    }
  }

  private async loadDocumentFindings(
    documentId: string,
    preserveChanged: boolean,
  ): Promise<void> {
    if (!isDocumentId(documentId)) return;
    const seq = ++this.loadSeq;
    try {
      const response = await this.assistant.listDocumentFindings(documentId);
      if (
        this.disposed ||
        seq !== this.loadSeq ||
        this.openDocumentId !== documentId
      ) {
        return;
      }
      this.pendingRestore = { documentId, findings: response.items };
      this.tryApplyPendingRestore(documentId, preserveChanged);
    } catch {
      // Leave current state intact on transient fetch error.
    }
  }

  private tryApplyPendingRestore(
    documentId: string,
    preserveChanged: boolean,
  ): void {
    if (
      this.disposed ||
      this.openDocumentId !== documentId ||
      !this.pendingRestore ||
      this.pendingRestore.documentId !== documentId
    ) {
      return;
    }
    const handle = this.bridge.activeHandle;
    if (!handle || handle.documentId !== documentId) {
      return;
    }
    const pending = this.pendingRestore;
    this.pendingRestore = null;
    this.lastHandle = handle;

    const blocks =
      pending.findings.length > 0 ? this.bridge.readPassages(documentId) : [];
    const restored: TrackedFinding[] = [];
    const orphanedIds: string[] = [];

    for (const item of pending.findings) {
      const passage =
        item.passages.find((p) => p.documentId === documentId) ??
        item.passages[0];
      if (!passage) {
        orphanedIds.push(item.id);
        continue;
      }
      const resolved = this.reattachInBlocks(documentId, blocks, passage);
      if (!resolved) {
        orphanedIds.push(item.id);
        continue;
      }
      if (resolved.contentHash === passage.contentHash) {
        this.reviewedHashes.set(resolved.passageId, resolved.contentHash);
      }
      restored.push({
        findingId: item.id,
        documentId,
        passageId: resolved.passageId,
        blockKind: resolved.blockKind,
        contentHash: passage.contentHash,
        sceneIndex: resolved.sceneIndex,
        agent: item.agent,
        agentLabel: item.agentLabel,
        category: item.category,
        confidence: item.confidence,
        note: item.note,
        quote: passage.quote,
        passages: item.passages,
        style: underlineStyleFor(item.agent),
        status: "active",
        from: resolved.from,
        to: resolved.to,
        whatItRead: item.whatItRead,
      });
    }

    for (const id of orphanedIds) {
      this.deletePersistedFinding(id);
    }

    const existingChanged = preserveChanged
      ? this.findings.filter((f) => f.status === "changed")
      : [];
    const restoredIds = new Set(restored.map((f) => f.findingId));
    const keptChanged = existingChanged.filter(
      (f) => !restoredIds.has(f.findingId),
    );

    const nextFindings = applyDensityCaps([...restored, ...keptChanged]);
    if (this.findings.length === 0 && nextFindings.length === 0) {
      return;
    }
    this.findings = nextFindings;
    if (
      this.selectedFindingId &&
      !this.findings.some((f) => f.findingId === this.selectedFindingId)
    ) {
      this.selectedFindingId = null;
    }
    this.syncDecorations();
    this.emit();
  }

  private deletePersistedFinding(findingId: string): void {
    void this.assistant.deleteFinding(findingId).catch(() => {
      // Ignore 404 or transient network errors; reload reconciles.
    });
  }

  private reportFindingActed(findingId: string): void {
    if (this.actedReportedIds.has(findingId)) return;
    this.actedReportedIds.add(findingId);
    void this.assistant
      .replaceFindingOutcome?.(findingId, "acted")
      .catch(() => {
        // Ignore transient network or 404 errors; autosave reconciles server-side.
      });
  }

  private handleTransaction(report: EditorTransactionReport): void {
    if (!this.openDocumentId || report.documentId !== this.openDocumentId) {
      return;
    }

    let stateChanged = false;
    const deletedIds: string[] = [];

    if (report.findingUpdates.length > 0 && this.findings.length > 0) {
      const byId = new Map(report.findingUpdates.map((u) => [u.findingId, u]));
      const next: TrackedFinding[] = [];
      for (const finding of this.findings) {
        const update = byId.get(finding.findingId);
        if (!update) {
          next.push(finding);
          continue;
        }
        if (update.status === "deleted") {
          if (finding.status === "active") {
            this.reportFindingActed(finding.findingId);
          }
          deletedIds.push(finding.findingId);
          stateChanged = true;
          if (this.selectedFindingId === finding.findingId) {
            this.selectedFindingId = null;
          }
          continue;
        }
        if (
          finding.from !== update.from ||
          finding.to !== update.to ||
          finding.status !== update.status
        ) {
          if (finding.status === "active" && update.status === "changed") {
            this.reportFindingActed(finding.findingId);
          }
          stateChanged = true;
          next.push({
            ...finding,
            from: update.from,
            to: update.to,
            status: update.status,
          });
        } else {
          next.push(finding);
        }
      }
      if (stateChanged) {
        this.findings = next.sort((a, b) => a.from - b.from);
      }
    }

    if (deletedIds.length > 0) {
      for (const id of deletedIds) {
        this.deletePersistedFinding(id);
      }
      this.announce(
        deletedIds.length === 1
          ? "Removed finding for deleted passage."
          : `Removed ${deletedIds.length} findings for deleted passages.`,
      );
    }

    if (report.editedPassageIds.length > 0) {
      for (const id of report.editedPassageIds) {
        this.dirtyPassageIds.add(id);
      }

      // Drop stale pending review comparison when the writer edits the draft.
      if (this.pendingComparison !== null) {
        this.pendingComparison = null;
        this.comparisonError = null;
        stateChanged = true;
      }

      // Drop stale held findings for passages edited before the next pause.
      if (this.heldReviews.length > 0) {
        const editedSet = new Set(report.editedPassageIds);
        const filteredHeld: PendingReviewBatch[] = [];
        for (const batch of this.heldReviews) {
          const remainingIds = new Set(
            [...batch.passageIds].filter((id) => !editedSet.has(id)),
          );
          if (remainingIds.size > 0) {
            filteredHeld.push({
              ...batch,
              passageIds: remainingIds,
              events: batch.events.filter(
                (ev) =>
                  ev.anchor.passageId === null ||
                  remainingIds.has(ev.anchor.passageId),
              ),
            });
          }
        }
        this.heldReviews = filteredHeld;
      }

      // ADR 0012: cancel an in-flight review only when an edit changes a
      // passage it is reviewing; otherwise let it finish and hold its underlines.
      if (this.inFlight) {
        const touchesReviewed = report.editedPassageIds.some((id) =>
          this.inFlight?.passageIds.has(id),
        );
        if (touchesReviewed) {
          this.abortInFlight(true);
          stateChanged = true;
        }
      }

      const wasTyping = this.typingActive;
      this.typingActive = true;
      if (!wasTyping) stateChanged = true;

      this.clearPauseTimer();
      if (!this.isBackgroundPaused() && !this.chatBusy) {
        this.schedulePauseTimer();
      }
    }

    if (stateChanged) {
      this.emit();
    }
  }

  private schedulePauseTimer(): void {
    this.clearPauseTimer();
    this.pauseTimer = setTimeout(() => {
      this.pauseTimer = null;
      this.onPauseElapsed();
    }, this.effectivePauseWindowMs());
  }

  private clearPauseTimer(): void {
    if (this.pauseTimer !== null) {
      clearTimeout(this.pauseTimer);
      this.pauseTimer = null;
    }
  }

  private onPauseElapsed(): void {
    this.typingActive = false;

    if (this.heldReviews.length > 0) {
      const batches = this.heldReviews;
      this.heldReviews = [];
      for (const batch of batches) {
        if (batch.documentId === this.openDocumentId) {
          this.applyReviewBatch(batch);
        }
      }
    }

    if (this.pendingServerSync && this.openDocumentId && !this.inFlight) {
      this.pendingServerSync = false;
      void this.loadDocumentFindings(this.openDocumentId, true);
    }

    if (
      !this.isBackgroundPaused() &&
      !this.chatBusy &&
      !this.inFlight &&
      this.openDocumentId &&
      this.dirtyPassageIds.size > 0
    ) {
      void this.startReview();
      return;
    }

    this.emit();
  }

  private async startReview(): Promise<void> {
    const documentId = this.openDocumentId;
    if (!documentId || this.chatBusy || this.inFlight) return;

    if (!this.statusLoaded && this.ensureStatusLoaded) {
      const status = await this.ensureStatusLoaded();
      if (this.disposed || this.openDocumentId !== documentId) return;
      if (status) {
        this.applyPairWriterStatus(status);
      } else {
        this.statusLoaded = true;
      }
      if (this.chatBusy || this.inFlight || this.typingActive) return;
    }

    if (this.isBackgroundPaused() || !this.pauseReviewReady) {
      this.emit();
      return;
    }

    const candidateIds = new Set(this.dirtyPassageIds);
    this.dirtyPassageIds.clear();

    const descriptors = this.bridge.readPassages(documentId, candidateIds);
    const presentIds = new Set(descriptors.map((d) => d.passageId));

    // Remove findings whose passages became empty.
    const vanishedIds = new Set(
      [...candidateIds].filter((id) => !presentIds.has(id)),
    );
    if (vanishedIds.size > 0) {
      const removed = this.findings.filter((f) => vanishedIds.has(f.passageId));
      if (removed.length > 0) {
        this.findings = this.findings.filter(
          (f) => !vanishedIds.has(f.passageId),
        );
        for (const f of removed) {
          this.deletePersistedFinding(f.findingId);
        }
        if (
          this.selectedFindingId &&
          !this.findings.some((f) => f.findingId === this.selectedFindingId)
        ) {
          this.selectedFindingId = null;
        }
        this.syncDecorations();
      }
    }

    // Only send passages whose content hash changed since the last review.
    const hashedDescriptors: HashedPassage[] = descriptors.map((p) => ({
      ...p,
      contentHash: this.hashBlock(p.blockKind, p.text),
    }));
    const unchangedById = new Map<string, HashedPassage>();
    const changedPassages: HashedPassage[] = [];
    for (const p of hashedDescriptors) {
      if (this.reviewedHashes.get(p.passageId) === p.contentHash) {
        unchangedById.set(p.passageId, p);
      } else {
        changedPassages.push(p);
      }
    }

    // If a writer edited inside a quote and reverted back to the already-reviewed
    // block text before pausing, re-activate its card without a review call.
    if (unchangedById.size > 0) {
      let reactivated = false;
      const next = this.findings.map((f) => {
        if (f.status !== "changed") return f;
        const p = unchangedById.get(f.passageId);
        if (!p || p.contentHash !== f.contentHash) return f;
        const idx = p.text.indexOf(f.quote);
        if (idx === -1) return f;
        const resolved = this.bridge.resolveAnchor(documentId, {
          passageId: p.passageId,
          startOffset: idx,
          endOffset: idx + f.quote.length,
          quote: f.quote,
        });
        if (!resolved) return f;
        reactivated = true;
        return {
          ...f,
          status: "active" as const,
          from: resolved.from,
          to: resolved.to,
          sceneIndex: resolved.sceneIndex,
        };
      });
      if (reactivated) {
        this.findings = applyDensityCaps(next);
        this.syncDecorations();
      }
    }

    if (changedPassages.length === 0) {
      this.emit();
      return;
    }

    const allPassages = this.bridge.readPassages(documentId);
    const snapshot = this.bridge.readSnapshot(documentId);
    const content =
      snapshot?.markdown ||
      allPassages.map((p) => p.text).join("\n\n") ||
      changedPassages.map((p) => p.text).join("\n\n");
    const activePassageHashes =
      allPassages.length > 0
        ? allPassages.map((p) => this.hashBlock(p.blockKind, p.text))
        : changedPassages.map((p) => p.contentHash);

    const passageIds = new Set(changedPassages.map((p) => p.passageId));
    const passagesById = new Map(
      changedPassages.map((p) => [p.passageId, p] as const),
    );
    const controller = new AbortController();
    const flight: InFlightReview = {
      documentId,
      passageIds,
      passagesById,
      changedPassages,
      streamedFindings: [],
      streamedPassageIds: new Set(),
      receivedAbComparison: false,
      controller,
    };
    this.inFlight = flight;
    this.emit();

    void this.assistant.streamDocumentReview(
      documentId,
      {
        title: this.openDocumentTitle || "Untitled",
        content,
        passages: changedPassages.map((p) => ({
          passageId: p.passageId,
          index: p.index,
          blockKind: p.blockKind,
          text: p.text,
          contentHash: p.contentHash,
        })),
        activePassageHashes,
      },
      {
        onFinding: (event) => {
          if (
            controller.signal.aborted ||
            this.inFlight?.controller !== controller ||
            this.openDocumentId !== documentId
          ) {
            return;
          }
          flight.streamedFindings.push(event);
          if (event.anchor.passageId) {
            flight.streamedPassageIds.add(event.anchor.passageId);
          }
          if (!this.typingActive) {
            this.applyStreamedFinding(documentId, event);
          }
        },
        onAbReady: (comparison) => {
          if (
            controller.signal.aborted ||
            this.inFlight?.controller !== controller ||
            this.openDocumentId !== documentId
          ) {
            return;
          }
          flight.receivedAbComparison = true;
          this.pendingComparison = comparison;
          this.comparisonError = null;
          this.announce("Blind review comparison ready in Findings.");
          this.emit();
        },
        onDone: (done) => {
          if (
            controller.signal.aborted ||
            this.inFlight?.controller !== controller
          ) {
            return;
          }
          this.inFlight = null;

          if (this.openDocumentId !== documentId) {
            this.emit();
            return;
          }

          if (flight.receivedAbComparison) {
            for (const p of changedPassages) {
              this.reviewedHashes.set(p.passageId, p.contentHash);
            }
            this.emit();
            return;
          }

          if (done.status === "preempted" || done.status === "paused") {
            // ADR 0013: handle preemption/pause cleanly with no error, keeping
            // already-streamed findings and keeping unreviewed passages dirty.
            if (this.typingActive && flight.streamedFindings.length > 0) {
              this.heldReviews.push({
                documentId,
                passageIds: new Set(flight.streamedPassageIds),
                passagesById,
                events: flight.streamedFindings,
                partial: true,
              });
            }
            for (const id of passageIds) {
              this.dirtyPassageIds.add(id);
            }
            this.emit();
            return;
          }

          for (const p of changedPassages) {
            this.reviewedHashes.set(p.passageId, p.contentHash);
          }

          const batch: PendingReviewBatch = {
            documentId,
            passageIds,
            passagesById,
            events: flight.streamedFindings,
            partial: false,
          };

          if (this.typingActive) {
            // ADR 0012: hold underlines while the writer types elsewhere until
            // the next pause.
            this.heldReviews.push(batch);
            this.emit();
            return;
          }

          this.applyReviewBatch(batch);

          if (
            !this.isBackgroundPaused() &&
            !this.chatBusy &&
            !this.typingActive &&
            this.dirtyPassageIds.size > 0
          ) {
            void this.startReview();
          }
        },
        onError: (err) => {
          if (
            controller.signal.aborted ||
            this.inFlight?.controller !== controller
          ) {
            return;
          }
          this.inFlight = null;
          // ADR 0012: a failed review is silent; leave passages dirty for next
          // pause, and refresh readiness when the provider is unavailable.
          if (this.openDocumentId === documentId) {
            for (const id of passageIds) this.dirtyPassageIds.add(id);
          }
          if (err.problem?.code === "unavailable" || err.httpStatus === 503) {
            this.onUnavailable?.();
          }
          this.emit();
        },
      },
      controller.signal,
    );
  }

  // Reattaches a persisted finding strictly where its exact verbatim `quote`
  // still appears in `blocks`, preferring the matching `contentHash` (and
  // `blockKind` as tiebreaker) when a quote repeats across blocks.
  private reattachInBlocks(
    documentId: string,
    blocks: readonly PassageDescriptor[],
    passage: {
      documentId: string;
      contentHash: string;
      blockKind: BlockKind;
      quote: string;
    },
  ): {
    from: number;
    to: number;
    sceneIndex: number;
    passageId: string;
    blockKind: BlockKind;
    contentHash: string;
  } | null {
    if (passage.documentId !== documentId || !passage.quote) return null;
    let best: {
      score: number;
      block: PassageDescriptor;
      contentHash: string;
      from: number;
      to: number;
      sceneIndex: number;
    } | null = null;

    for (const block of blocks) {
      const idx = block.text.indexOf(passage.quote);
      if (idx === -1) continue;
      const resolved = this.bridge.resolveAnchor(documentId, {
        passageId: block.passageId,
        startOffset: idx,
        endOffset: idx + passage.quote.length,
        quote: passage.quote,
      });
      if (!resolved) continue;
      const contentHash = this.hashBlock(block.blockKind, block.text);
      const score =
        (contentHash === passage.contentHash ? 2 : 0) +
        (block.blockKind === passage.blockKind ? 1 : 0);
      if (!best || score > best.score) {
        best = {
          score,
          block,
          contentHash,
          from: resolved.from,
          to: resolved.to,
          sceneIndex: resolved.sceneIndex,
        };
        if (score === 3) break;
      }
    }

    if (!best) return null;
    return {
      from: best.from,
      to: best.to,
      sceneIndex: best.sceneIndex,
      passageId: best.block.passageId,
      blockKind: best.block.blockKind,
      contentHash: best.contentHash,
    };
  }

  private toTrackedFinding(
    documentId: string,
    event: ReviewFindingEvent,
    liveHashes?: ReadonlyMap<string, string>,
  ): TrackedFinding | null {
    const dismissals = this.dismissalsByDoc.get(documentId);
    if (
      dismissals?.has(dismissalKey(event.finding.agent, event.anchor.quote))
    ) {
      return null;
    }
    if (
      liveHashes &&
      event.anchor.passageId !== null &&
      liveHashes.has(event.anchor.passageId) &&
      liveHashes.get(event.anchor.passageId) !== event.anchor.contentHash
    ) {
      return null;
    }

    let resolved: {
      from: number;
      to: number;
      sceneIndex: number;
      passageId: string;
      blockKind: BlockKind;
      contentHash: string;
    } | null = null;

    if (event.anchor.passageId !== null) {
      const direct = this.bridge.resolveAnchor(documentId, {
        passageId: event.anchor.passageId,
        startOffset: event.anchor.startOffset,
        endOffset: event.anchor.endOffset,
        quote: event.anchor.quote,
      });
      if (direct) {
        resolved = {
          ...direct,
          passageId: event.anchor.passageId,
          blockKind: event.anchor.blockKind,
          contentHash: event.anchor.contentHash,
        };
      }
    }

    if (!resolved) {
      resolved = this.reattachInBlocks(
        documentId,
        this.bridge.readPassages(documentId),
        event.anchor,
      );
    }
    if (!resolved) return null;

    return {
      findingId: event.finding.id,
      documentId,
      passageId: resolved.passageId,
      blockKind: resolved.blockKind,
      contentHash: resolved.contentHash,
      sceneIndex: resolved.sceneIndex,
      agent: event.finding.agent,
      agentLabel: event.finding.agentLabel,
      category: event.finding.category,
      confidence: event.finding.confidence,
      note: event.finding.note,
      quote: event.anchor.quote,
      passages: event.finding.passages,
      style: underlineStyleFor(event.finding.agent),
      status: "active",
      from: resolved.from,
      to: resolved.to,
      whatItRead: event.finding.whatItRead,
    };
  }

  private applyStreamedFinding(
    documentId: string,
    event: ReviewFindingEvent,
  ): void {
    const tracked = this.toTrackedFinding(documentId, event);
    if (!tracked) return;
    const preserved = this.findings.filter(
      (f) =>
        f.findingId !== tracked.findingId &&
        !(f.passageId === tracked.passageId && f.status === "changed"),
    );
    this.findings = applyDensityCaps([...preserved, tracked]);
    this.syncDecorations();
    this.emit();
  }

  private applyReviewBatch(batch: PendingReviewBatch): void {
    if (batch.documentId !== this.openDocumentId) return;

    const prevActiveCount = this.findings.filter(
      (f) => f.status === "active",
    ).length;

    const dismissals = this.dismissalsByDoc.get(batch.documentId);
    if (dismissals && dismissals.size > 0) {
      // Drop any local dismissal cache entry once its quoted text is gone.
      const reviewedTexts = [...batch.passagesById.values()].map((p) => p.text);
      const stillInOtherFindings = new Set(
        this.findings
          .filter((f) => !batch.passageIds.has(f.passageId))
          .map((f) => dismissalKey(f.agent, f.quote)),
      );
      for (const key of [...dismissals]) {
        const sep = key.indexOf("\0");
        const quote = sep === -1 ? key : key.slice(sep + 1);
        const matchesReviewed = reviewedTexts.some((t) => t.includes(quote));
        if (!matchesReviewed && !stillInOtherFindings.has(key)) {
          if (!this.bridge.hasExactQuote(batch.documentId, quote)) {
            dismissals.delete(key);
          }
        }
      }
    }

    const incomingIds = new Set(batch.events.map((e) => e.finding.id));
    const preserved = batch.partial
      ? this.findings.filter((f) => !incomingIds.has(f.findingId))
      : this.findings.filter((f) => {
          if (incomingIds.has(f.findingId)) return false;
          if (!batch.passageIds.has(f.passageId)) return true;
          const sent = batch.passagesById.get(f.passageId);
          // The service skips passages whose contentHash was already reviewed
          // without re-emitting their persisted findings on the SSE stream.
          return (
            f.status === "active" &&
            sent !== undefined &&
            f.contentHash === sent.contentHash
          );
        });

    // Re-check current passage hashes before applying anchors so stale results
    // from an edited passage are never applied.
    const livePassages = new Map(
      this.bridge
        .readPassages(batch.documentId, batch.passageIds)
        .map(
          (p) => [p.passageId, this.hashBlock(p.blockKind, p.text)] as const,
        ),
    );

    const incoming: TrackedFinding[] = [];
    for (const ev of batch.events) {
      const tracked = this.toTrackedFinding(batch.documentId, ev, livePassages);
      if (tracked) incoming.push(tracked);
    }

    this.findings = applyDensityCaps([...preserved, ...incoming]);
    if (
      this.selectedFindingId &&
      !this.findings.some((f) => f.findingId === this.selectedFindingId)
    ) {
      this.selectedFindingId = null;
    }

    this.syncDecorations();

    const nextActiveCount = this.findings.filter(
      (f) => f.status === "active",
    ).length;
    if (nextActiveCount !== prevActiveCount) {
      this.announce(countLabel(nextActiveCount));
    }
    this.emit();
  }

  private abortInFlight(requeuePassages: boolean): void {
    if (!this.inFlight) return;
    const { controller, passageIds, documentId } = this.inFlight;
    this.inFlight = null;
    controller.abort();
    if (requeuePassages && documentId === this.openDocumentId) {
      for (const id of passageIds) this.dirtyPassageIds.add(id);
    }
  }

  private syncDecorations(): void {
    if (!this.openDocumentId) return;
    const ranges: FindingDecorationRange[] = this.findings.map((f) => ({
      findingId: f.findingId,
      from: f.from,
      to: f.to,
      quote: f.quote,
      style: f.style,
      status: f.status,
    }));
    this.bridge.syncFindingDecorations(
      this.openDocumentId,
      ranges,
      this.selectedFindingId,
    );
  }

  private announce(text: string): void {
    this.announcement = { id: this.nextAnnouncementId++, text };
  }

  private emit(): void {
    this.cachedSnapshot = null;
    for (const listener of this.listeners) listener();
  }
}
