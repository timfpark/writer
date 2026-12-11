import { createContext } from "react";
import {
  client,
  type AbChoice,
  type AbTrialChangedEvent,
  type AbTrialMode,
  type AbTurnDeltaEvent,
  type ApiPinnedFinding,
  type ArtifactEntry,
  type ArtifactKind,
  type ArtifactList,
  type ArtifactsUpdatedEvent,
  type BackgroundAgent,
  type BlindReviewFinding,
  type BlindReviewPassage,
  type BlockKind,
  type ChatReplyDelta,
  type CreateDocumentDismissalRequest,
  type CreateDocumentReviewRequest,
  type CreateThreadRequest,
  type CreateThreadTurnRequest,
  type Dismissal,
  type DocumentFindings,
  type DocumentReviewAbChoiceResponse,
  type DocumentSettlement,
  type Finding,
  type FindingImplicitOutcome,
  type FindingPassage,
  type FindingsUpdatedEvent,
  type LiveFindingAnchor,
  type ModelsChangedEvent,
  type PairWriterPauseStatus,
  type PairWriterStatus,
  type PauseChangedEvent,
  type PendingAbComparison,
  type PendingAbComparisonResponse,
  type PendingReviewAbComparison,
  type PendingReviewAbComparisonResponse,
  type PersistedFindingCategory,
  type PinnedPassageInput,
  type PowerChangedEvent,
  type PowerPolicy,
  type PowerPolicyStatus,
  type PowerSource,
  type Problem,
  type PromptsChangedEvent,
  type ReadingScope,
  type ReadSource,
  type ReplaceArtifactOverrideRequest,
  type ReplacePairWriterPauseRequest,
  type ReviewAbReadyEvent,
  type ReviewDoneEvent,
  type ReviewDoneStatus,
  type ReviewFindingEvent,
  type SuggestionOutcome,
  type TextSnapshot,
  type Thread,
  type ThreadActivityEvent,
  type ThreadExport,
  type ThreadExportFormat,
  type ThreadList,
  type ThreadTurnChoiceResponse,
  type TriggerKind,
  type Turn,
  type TurnDoneEvent,
  type TurnList,
  type TurnStartedEvent,
  type TurnStatus,
  type WhatItRead,
} from "../api/client";
import { isNotFound, read, send } from "../api/queries";
import { readSseStream } from "../api/sse";
import type { DocumentSnapshot, EditorBridge } from "./editorBridge";
import {
  buildReadingPlan,
  formatWords,
  parseReplyInline,
  READING_LIMIT_WORDS,
  sha256Hex,
  type ContextDocEntry,
  type ReadingPlan,
} from "./reading";

export const STARTER_PROMPTS = [
  "Give me some ideas about how I can improve this text",
  "How can I further develop this text?",
  "What other ideas should I explore?",
] as const;

export interface AssistantStreamError {
  problem?: Problem;
  httpStatus?: number;
  message: string;
}

export interface ThreadTurnStreamHandlers {
  onStarted: (event: TurnStartedEvent) => void;
  onDelta: (delta: ChatReplyDelta) => void;
  onAbDelta?: (delta: AbTurnDeltaEvent) => void;
  onAbReady?: (comparison: PendingAbComparison) => void;
  onDone: (done: TurnDoneEvent) => void;
  onError: (error: AssistantStreamError) => void;
  onInterrupted: () => void;
}

export interface DocumentReviewStreamHandlers {
  onFinding: (event: ReviewFindingEvent) => void;
  onAbReady?: (comparison: PendingReviewAbComparison) => void;
  onDone: (done: ReviewDoneEvent) => void;
  onError: (error: AssistantStreamError) => void;
}

export interface PairWriterEventHandlers {
  onFindingsUpdated?: (event: FindingsUpdatedEvent) => void;
  onReviewAbReady?: (event: ReviewAbReadyEvent) => void;
  onArtifactsUpdated?: (event: ArtifactsUpdatedEvent) => void;
  onPauseChanged?: (event: PauseChangedEvent) => void;
  onPowerChanged?: (event: PowerChangedEvent) => void;
  onThreadActivity?: (event: ThreadActivityEvent) => void;
  onModelsChanged?: (event: ModelsChangedEvent) => void;
  onPromptsChanged?: (event: PromptsChangedEvent) => void;
  onAbTrialChanged?: (event: AbTrialChangedEvent) => void;
}

// What answers the writer in the assistant pane. Keeping every service call
// behind this interface confines endpoint details to this module.
export interface Assistant {
  checkReadiness(signal?: AbortSignal): Promise<PairWriterStatus>;
  listThreads(
    params?: { documentId?: string; cursor?: string; limit?: number },
    signal?: AbortSignal,
  ): Promise<ThreadList>;
  createThread(
    request: CreateThreadRequest,
    signal?: AbortSignal,
  ): Promise<Thread>;
  getThread(threadId: string, signal?: AbortSignal): Promise<Thread>;
  listThreadTurns(
    threadId: string,
    params?: { cursor?: string; limit?: number },
    signal?: AbortSignal,
  ): Promise<TurnList>;
  streamThreadTurn(
    threadId: string,
    request: CreateThreadTurnRequest,
    handlers: ThreadTurnStreamHandlers,
    signal: AbortSignal,
  ): Promise<void>;
  stopThreadStream(threadId: string, signal?: AbortSignal): Promise<void>;
  getPendingComparison?(
    threadId: string,
    signal?: AbortSignal,
  ): Promise<PendingAbComparisonResponse>;
  submitTurnChoice?(
    threadId: string,
    turnId: string,
    choice: AbChoice,
    signal?: AbortSignal,
  ): Promise<ThreadTurnChoiceResponse>;
  replaceThreadTurnSuggestionOutcome?(
    threadId: string,
    turnId: string,
    outcome: SuggestionOutcome,
    signal?: AbortSignal,
  ): Promise<void>;
  replaceThreadRead(
    threadId: string,
    readValue: boolean,
    signal?: AbortSignal,
  ): Promise<Thread>;
  exportThread(
    threadId: string,
    params?: { format?: ThreadExportFormat; includeSnapshots?: boolean },
    signal?: AbortSignal,
  ): Promise<ThreadExport>;
  deleteThread(threadId: string, signal?: AbortSignal): Promise<void>;
  getSnapshot(snapshotId: string, signal?: AbortSignal): Promise<TextSnapshot>;
  streamDocumentReview(
    documentId: string,
    request: CreateDocumentReviewRequest,
    handlers: DocumentReviewStreamHandlers,
    signal: AbortSignal,
  ): Promise<void>;
  listDocumentFindings(
    documentId: string,
    signal?: AbortSignal,
  ): Promise<DocumentFindings>;
  getDocumentPendingReviewComparison?(
    documentId: string,
    signal?: AbortSignal,
  ): Promise<PendingReviewAbComparisonResponse>;
  submitDocumentReviewAbChoice?(
    documentId: string,
    comparisonId: string,
    choice: AbChoice,
    signal?: AbortSignal,
  ): Promise<DocumentReviewAbChoiceResponse>;
  replaceFindingOutcome?(
    findingId: string,
    outcome: FindingImplicitOutcome,
    signal?: AbortSignal,
  ): Promise<void>;
  deleteFinding(findingId: string, signal?: AbortSignal): Promise<void>;
  createDocumentDismissal(
    documentId: string,
    request: CreateDocumentDismissalRequest,
    signal?: AbortSignal,
  ): Promise<Dismissal>;
  replacePairWriterPause(
    request: ReplacePairWriterPauseRequest,
    signal?: AbortSignal,
  ): Promise<PairWriterPauseStatus>;
  listArtifacts?(
    params?: { bookRootId?: string; kind?: ArtifactKind },
    signal?: AbortSignal,
  ): Promise<ArtifactList>;
  replaceArtifactOverride?(
    entryId: string,
    request: ReplaceArtifactOverrideRequest,
    signal?: AbortSignal,
  ): Promise<ArtifactEntry>;
  deleteArtifactOverride?(entryId: string, signal?: AbortSignal): Promise<void>;
  deleteArtifactEntry?(entryId: string, signal?: AbortSignal): Promise<void>;
  createDocumentSettlement?(
    documentId: string,
    signal?: AbortSignal,
  ): Promise<DocumentSettlement>;
  subscribePairWriterEvents(
    handlers: PairWriterEventHandlers,
    signal: AbortSignal,
  ): Promise<void>;
}

const AGENT_LABELS: Record<string, string> = {
  weakProse: "Weak prose",
  clarity: "Clarity",
  openQuestions: "Open questions",
  povTense: "Point of view and tense",
  povAndTense: "Point of view and tense",
  repetition: "Repetition",
  continuity: "Continuity check",
  scenePurposeAndPacing: "Scene purpose and pacing",
  characterVoice: "Character voice",
  writerRules: "The writer's own rules",
};

export function agentLabelFor(agent: string): string {
  return AGENT_LABELS[agent] ?? agent;
}

function errorMessageForCode(code: Problem["code"] | null): string {
  switch (code) {
    case "unavailable":
      return "The pair writer is not ready. Check setup and retry.";
    case "upstreamTimeout":
      return "The pair writer timed out before finishing the reply.";
    case "upstreamFailed":
      return "The pair writer stopped responding before the reply finished.";
    default:
      return "The pair writer could not finish the reply.";
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

const problemCodes: readonly Problem["code"][] = [
  "malformedRequest",
  "notFound",
  "methodNotAllowed",
  "conflict",
  "payloadTooLarge",
  "unsupportedMediaType",
  "validationFailed",
  "internalError",
  "upstreamFailed",
  "unavailable",
  "upstreamTimeout",
];

function isProblemCode(value: unknown): value is Problem["code"] {
  return (
    typeof value === "string" && problemCodes.some((code) => code === value)
  );
}

function parseProblem(value: unknown): Problem | undefined {
  if (!isRecord(value)) return undefined;
  const { type, title, status, detail, code, errors } = value;
  if (
    typeof type !== "string" ||
    typeof title !== "string" ||
    typeof status !== "number" ||
    typeof detail !== "string" ||
    !isProblemCode(code) ||
    !Array.isArray(errors)
  ) {
    return undefined;
  }
  const fieldErrors: Problem["errors"] = [];
  for (const item of errors) {
    if (
      isRecord(item) &&
      typeof item["pointer"] === "string" &&
      typeof item["detail"] === "string"
    ) {
      fieldErrors.push({
        pointer: item["pointer"],
        detail: item["detail"],
      });
    }
  }
  return { type, title, status, detail, code, errors: fieldErrors };
}

function isReadSourceKind(value: unknown): value is ReadSource["kind"] {
  return (
    value === "document" ||
    value === "selection" ||
    value === "finding" ||
    value === "contextDocument" ||
    value === "livingArtifact" ||
    value === "history" ||
    value === "diff"
  );
}

function isReadingScope(value: unknown): value is ReadingScope {
  return (
    value === "whole" || value === "aroundSelection" || value === "aroundCursor"
  );
}

function isTriggerKind(value: unknown): value is TriggerKind {
  return (
    value === "writerMessage" ||
    value === "findingHandoff" ||
    value === "typingPause" ||
    value === "chapterSettled" ||
    value === "artifactEdited" ||
    value === "sessionIdle"
  );
}

function isTurnStatus(value: unknown): value is TurnStatus {
  return (
    value === "streaming" ||
    value === "completed" ||
    value === "stopped" ||
    value === "failed"
  );
}

function parseReadSources(value: unknown): ReadSource[] {
  if (!Array.isArray(value)) return [];
  const parsed: ReadSource[] = [];
  for (const item of value) {
    if (!isRecord(item)) continue;
    const {
      kind,
      documentId,
      title,
      scope,
      snapshotId,
      artifactKind,
      wordCount,
      label,
    } = item;
    if (
      !isReadSourceKind(kind) ||
      (documentId !== null && typeof documentId !== "string") ||
      (title !== null && typeof title !== "string") ||
      (scope !== null && !isReadingScope(scope)) ||
      (snapshotId !== null && typeof snapshotId !== "string") ||
      (artifactKind !== null && typeof artifactKind !== "string") ||
      typeof wordCount !== "number" ||
      typeof label !== "string"
    ) {
      continue;
    }
    parsed.push({
      kind,
      documentId,
      title,
      scope,
      snapshotId,
      artifactKind,
      wordCount,
      label,
    });
  }
  return parsed;
}

function parseWhatItRead(value: unknown): WhatItRead | undefined {
  if (!isRecord(value)) return undefined;
  const {
    sources,
    reason,
    trigger,
    model,
    promptVersion,
    totalWords,
    droppedHistoryTurns,
    locality,
    provider,
    sku,
  } = value;
  if (
    typeof reason !== "string" ||
    !isTriggerKind(trigger) ||
    typeof model !== "string" ||
    (promptVersion !== null && typeof promptVersion !== "string") ||
    typeof totalWords !== "number" ||
    typeof droppedHistoryTurns !== "number"
  ) {
    return undefined;
  }
  return {
    sources: parseReadSources(sources),
    reason,
    trigger,
    model,
    promptVersion,
    totalWords,
    droppedHistoryTurns,
    locality: locality === "cloud" ? "cloud" : "local",
    provider: typeof provider === "string" ? provider : "ollama",
    sku: typeof sku === "string" ? sku : null,
  };
}

function parseTurnStarted(value: unknown): TurnStartedEvent | undefined {
  if (!isRecord(value)) return undefined;
  const { turnId, sequence, continuedAgainstCurrentDraft, sources } = value;
  if (
    typeof turnId !== "string" ||
    typeof sequence !== "number" ||
    typeof continuedAgainstCurrentDraft !== "boolean"
  ) {
    return undefined;
  }
  return {
    turnId,
    sequence,
    continuedAgainstCurrentDraft,
    sources: parseReadSources(sources),
  };
}

function parseTurn(value: unknown): Turn | undefined {
  if (!isRecord(value)) return undefined;
  const {
    id,
    threadId,
    sequence,
    initiator,
    userMessage,
    assistantReply,
    status,
    errorCode,
    draftSnapshotId,
    continuedAgainstCurrentDraft,
    selection,
    addedDocuments,
    whatItRead,
    createdAt,
    completedAt,
  } = value;
  const parsedWhatItRead = parseWhatItRead(whatItRead);
  if (
    typeof id !== "string" ||
    typeof threadId !== "string" ||
    typeof sequence !== "number" ||
    (initiator !== "writer" && initiator !== "findingHandoff") ||
    typeof userMessage !== "string" ||
    typeof assistantReply !== "string" ||
    !isTurnStatus(status) ||
    (errorCode !== null && !isProblemCode(errorCode)) ||
    typeof draftSnapshotId !== "string" ||
    typeof continuedAgainstCurrentDraft !== "boolean" ||
    !parsedWhatItRead ||
    typeof createdAt !== "string" ||
    (completedAt !== null && typeof completedAt !== "string")
  ) {
    return undefined;
  }
  const parsedSelection =
    isRecord(selection) && typeof selection["text"] === "string"
      ? { text: selection["text"] }
      : null;
  const parsedAddedDocs: Turn["addedDocuments"] = [];
  if (Array.isArray(addedDocuments)) {
    for (const doc of addedDocuments) {
      if (
        isRecord(doc) &&
        typeof doc["documentId"] === "string" &&
        typeof doc["title"] === "string" &&
        typeof doc["snapshotId"] === "string" &&
        typeof doc["wordCount"] === "number"
      ) {
        parsedAddedDocs.push({
          documentId: doc["documentId"],
          title: doc["title"],
          snapshotId: doc["snapshotId"],
          wordCount: doc["wordCount"],
        });
      }
    }
  }
  return {
    id,
    threadId,
    sequence,
    initiator,
    userMessage,
    assistantReply,
    status,
    errorCode,
    draftSnapshotId,
    continuedAgainstCurrentDraft,
    selection: parsedSelection,
    addedDocuments: parsedAddedDocs,
    whatItRead: parsedWhatItRead,
    createdAt,
    completedAt,
  };
}

function parseTurnDone(value: unknown): TurnDoneEvent | undefined {
  if (!isRecord(value)) return undefined;
  const turn = parseTurn(value["turn"]);
  if (!turn || typeof value["unread"] !== "boolean") return undefined;
  return { turn, unread: value["unread"] };
}

function isBlockKind(value: unknown): value is BlockKind {
  return (
    value === "paragraph" ||
    value === "heading" ||
    value === "codeBlock" ||
    value === "other"
  );
}

function isBackgroundAgent(value: unknown): value is BackgroundAgent {
  return (
    value === "weakProse" ||
    value === "clarity" ||
    value === "openQuestions" ||
    value === "povAndTense" ||
    value === "repetition" ||
    value === "continuity" ||
    value === "scenePurposeAndPacing" ||
    value === "characterVoice" ||
    value === "writerRules"
  );
}

function isFindingCategory(value: unknown): value is PersistedFindingCategory {
  return (
    value === "prose" ||
    value === "continuity" ||
    value === "questions" ||
    value === "chapter" ||
    value === "rules"
  );
}

function isReviewDoneStatus(value: unknown): value is ReviewDoneStatus {
  return value === "completed" || value === "preempted" || value === "paused";
}

function isPowerSource(value: unknown): value is PowerSource {
  return value === "ac" || value === "battery";
}

function isPowerPolicy(value: unknown): value is PowerPolicy {
  return (
    value === "ac" || value === "battery" || value === "lowBatteryAutoPaused"
  );
}

function parseFindingPassages(value: unknown): FindingPassage[] {
  if (!Array.isArray(value)) return [];
  const out: FindingPassage[] = [];
  for (const item of value) {
    if (!isRecord(item)) continue;
    const { documentId, contentHash, blockKind, quote, snapshotId } = item;
    if (
      typeof documentId === "string" &&
      typeof contentHash === "string" &&
      isBlockKind(blockKind) &&
      typeof quote === "string" &&
      typeof snapshotId === "string"
    ) {
      out.push({ documentId, contentHash, blockKind, quote, snapshotId });
    }
  }
  return out;
}

function parseFinding(value: unknown): Finding | undefined {
  if (!isRecord(value)) return undefined;
  const {
    id,
    documentId,
    agent,
    agentLabel,
    category,
    confidence,
    note,
    passages,
    whatItRead,
    createdAt,
  } = value;
  const parsedWhatItRead = parseWhatItRead(whatItRead);
  if (
    typeof id !== "string" ||
    typeof documentId !== "string" ||
    !isBackgroundAgent(agent) ||
    typeof agentLabel !== "string" ||
    !isFindingCategory(category) ||
    typeof confidence !== "number" ||
    typeof note !== "string" ||
    !parsedWhatItRead ||
    typeof createdAt !== "string"
  ) {
    return undefined;
  }
  return {
    id,
    documentId,
    agent,
    agentLabel,
    category,
    confidence,
    note,
    passages: parseFindingPassages(passages),
    whatItRead: parsedWhatItRead,
    createdAt,
  };
}

function parseLiveFindingAnchor(value: unknown): LiveFindingAnchor | undefined {
  if (!isRecord(value)) return undefined;
  const {
    documentId,
    passageId,
    blockKind,
    contentHash,
    startOffset,
    endOffset,
    quote,
    snapshotId,
  } = value;
  if (
    typeof documentId !== "string" ||
    (passageId !== null && typeof passageId !== "string") ||
    !isBlockKind(blockKind) ||
    typeof contentHash !== "string" ||
    typeof startOffset !== "number" ||
    typeof endOffset !== "number" ||
    typeof quote !== "string" ||
    typeof snapshotId !== "string"
  ) {
    return undefined;
  }
  return {
    documentId,
    passageId,
    blockKind,
    contentHash,
    startOffset,
    endOffset,
    quote,
    snapshotId,
  };
}

function parseReviewFindingEvent(
  value: unknown,
): ReviewFindingEvent | undefined {
  if (!isRecord(value)) return undefined;
  const finding = parseFinding(value["finding"]);
  const anchor = parseLiveFindingAnchor(value["anchor"]);
  if (!finding || !anchor) return undefined;
  return { finding, anchor };
}

function parseReviewDoneEvent(value: unknown): ReviewDoneEvent | undefined {
  if (!isRecord(value)) return undefined;
  const { status, findingsCount } = value;
  if (!isReviewDoneStatus(status) || typeof findingsCount !== "number") {
    return undefined;
  }
  return { status, findingsCount };
}

function parsePowerPolicyStatus(value: unknown): PowerPolicyStatus | undefined {
  if (!isRecord(value)) return undefined;
  const {
    source,
    batteryPercent,
    lowPowerMode,
    policy,
    pauseWindowMs,
    backgroundAllowed,
    chapterSettledDeferred,
    dutyCycleLimited,
  } = value;
  if (
    !isPowerSource(source) ||
    (batteryPercent !== null && typeof batteryPercent !== "number") ||
    typeof lowPowerMode !== "boolean" ||
    !isPowerPolicy(policy) ||
    typeof pauseWindowMs !== "number" ||
    typeof backgroundAllowed !== "boolean" ||
    typeof chapterSettledDeferred !== "boolean" ||
    typeof dutyCycleLimited !== "boolean"
  ) {
    return undefined;
  }
  return {
    source,
    batteryPercent,
    lowPowerMode,
    policy,
    pauseWindowMs,
    backgroundAllowed,
    chapterSettledDeferred,
    dutyCycleLimited,
  };
}

function isAbTrialMode(value: unknown): value is AbTrialMode {
  return (
    value === "conversation" || value === "pauseReview" || value === "review"
  );
}

function parseBlindReviewFinding(
  value: unknown,
): BlindReviewFinding | undefined {
  if (!isRecord(value)) return undefined;
  const { agent, agentLabel, category, quote, note, passages } = value;
  if (
    !isBackgroundAgent(agent) ||
    typeof agentLabel !== "string" ||
    !isFindingCategory(category) ||
    typeof quote !== "string" ||
    typeof note !== "string" ||
    !Array.isArray(passages)
  ) {
    return undefined;
  }
  const parsedPassages: BlindReviewPassage[] = [];
  for (const item of passages) {
    if (
      isRecord(item) &&
      typeof item["documentId"] === "string" &&
      typeof item["quote"] === "string"
    ) {
      parsedPassages.push({
        documentId: item["documentId"],
        quote: item["quote"],
      });
    }
  }
  return {
    agent,
    agentLabel,
    category,
    quote,
    note,
    passages: parsedPassages,
  };
}

function parsePendingReviewAbComparison(
  value: unknown,
): PendingReviewAbComparison | undefined {
  if (!isRecord(value)) return undefined;
  const { comparisonId, documentId, mode, findingsA, findingsB } = value;
  if (
    typeof comparisonId !== "string" ||
    typeof documentId !== "string" ||
    !isAbTrialMode(mode) ||
    !Array.isArray(findingsA) ||
    !Array.isArray(findingsB)
  ) {
    return undefined;
  }
  const parsedA: BlindReviewFinding[] = [];
  for (const item of findingsA) {
    const f = parseBlindReviewFinding(item);
    if (f) parsedA.push(f);
  }
  const parsedB: BlindReviewFinding[] = [];
  for (const item of findingsB) {
    const f = parseBlindReviewFinding(item);
    if (f) parsedB.push(f);
  }
  return {
    comparisonId,
    documentId,
    mode,
    findingsA: parsedA,
    findingsB: parsedB,
  };
}

function parseReviewAbReadyEvent(
  value: unknown,
): ReviewAbReadyEvent | undefined {
  if (!isRecord(value)) return undefined;
  const { documentId, comparisonId, mode } = value;
  if (
    typeof documentId !== "string" ||
    typeof comparisonId !== "string" ||
    !isAbTrialMode(mode)
  ) {
    return undefined;
  }
  return { documentId, comparisonId, mode };
}

function parseFindingsUpdatedEvent(
  value: unknown,
): FindingsUpdatedEvent | undefined {
  if (!isRecord(value)) return undefined;
  const { documentId, count } = value;
  if (typeof documentId !== "string" || typeof count !== "number") {
    return undefined;
  }
  return { documentId, count };
}

function parsePauseChangedEvent(value: unknown): PauseChangedEvent | undefined {
  if (!isRecord(value)) return undefined;
  const { paused, resumeAnyway } = value;
  if (typeof paused !== "boolean" || typeof resumeAnyway !== "boolean") {
    return undefined;
  }
  return { paused, resumeAnyway };
}

function parsePowerChangedEvent(value: unknown): PowerChangedEvent | undefined {
  if (!isRecord(value)) return undefined;
  const power = parsePowerPolicyStatus(value["power"]);
  if (!power) return undefined;
  return { power };
}

function parseThreadActivityEvent(
  value: unknown,
): ThreadActivityEvent | undefined {
  if (!isRecord(value)) return undefined;
  const { threadId, documentId, unread, status } = value;
  if (
    typeof threadId !== "string" ||
    typeof documentId !== "string" ||
    typeof unread !== "boolean" ||
    !isTurnStatus(status)
  ) {
    return undefined;
  }
  return { threadId, documentId, unread, status };
}

function parseModelsChangedEvent(
  value: unknown,
): ModelsChangedEvent | undefined {
  if (!isRecord(value)) return undefined;
  const { conversation, pauseReview, review } = value;
  if (
    (conversation !== null && typeof conversation !== "string") ||
    (pauseReview !== null && typeof pauseReview !== "string") ||
    (review !== null && typeof review !== "string")
  ) {
    return undefined;
  }
  return { conversation, pauseReview, review };
}

function unavailableStatus(detail: string): PairWriterStatus {
  const mode = {
    ready: false,
    model: null,
    locality: "local" as const,
    provider: null,
    sku: null,
    issue: "runtimeUnreachable" as const,
    detail,
  };
  return {
    ready: false,
    provider: null,
    model: null,
    issue: "runtimeUnreachable",
    detail,
    modes: {
      conversation: mode,
      pauseReview: mode,
      review: mode,
    },
    runtimes: {
      ollama: {
        status: "runtimeUnreachable",
        ready: false,
        issue: "runtimeUnreachable",
        detail,
      },
      proxy: {
        status: "notConfigured",
        ready: false,
        issue: "notConfigured",
        detail: null,
      },
    },
    cloudConsent: {
      granted: false,
      active: false,
      disclosureVersion: 0,
      requiredDisclosureVersion: 1,
      grantedAt: null,
      revokedAt: null,
      disclosure: {
        disclosureVersion: 1,
        destinationProvider: "Azure AI Foundry via local proxy",
        destinationRegion: "eastus2",
        retentionPolicy: "",
        spendingCapNote: "",
      },
    },
    paused: false,
    resumeAnyway: false,
    power: {
      source: "ac",
      batteryPercent: null,
      lowPowerMode: false,
      policy: "ac",
      pauseWindowMs: 2600,
      backgroundAllowed: true,
      chapterSettledDeferred: false,
      dutyCycleLimited: false,
    },
  };
}

// Calls the service's persisted thread/snapshot and readiness endpoints through
// openapi-fetch (`parseAs: "stream"` for SSE), using same-origin `/api/` paths.
export const serviceAssistant: Assistant = {
  async checkReadiness(signal?: AbortSignal): Promise<PairWriterStatus> {
    try {
      const result = await client.GET("/api/v1/pair-writer", {
        ...(signal ? { signal } : {}),
      });
      if (result.data) return result.data;
      return unavailableStatus(
        "Could not check whether the pair writer is ready.",
      );
    } catch {
      return unavailableStatus(
        "Could not reach the Writer service to check pair-writer readiness.",
      );
    }
  },

  listThreads(
    params?: { documentId?: string; cursor?: string; limit?: number },
    signal?: AbortSignal,
  ): Promise<ThreadList> {
    const query: {
      documentId?: string;
      cursor?: string;
      limit?: number;
    } = {};
    if (params?.documentId !== undefined) query.documentId = params.documentId;
    if (params?.cursor !== undefined) query.cursor = params.cursor;
    if (params?.limit !== undefined) query.limit = params.limit;
    return read(
      client.GET("/api/v1/threads", {
        params: { query },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  createThread(
    request: CreateThreadRequest,
    signal?: AbortSignal,
  ): Promise<Thread> {
    return read(
      client.POST("/api/v1/threads", {
        body: request,
        ...(signal ? { signal } : {}),
      }),
    );
  },

  getThread(threadId: string, signal?: AbortSignal): Promise<Thread> {
    return read(
      client.GET("/api/v1/threads/{threadId}", {
        params: { path: { threadId } },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  listThreadTurns(
    threadId: string,
    params?: { cursor?: string; limit?: number },
    signal?: AbortSignal,
  ): Promise<TurnList> {
    const query: { cursor?: string; limit?: number } = {};
    if (params?.cursor !== undefined) query.cursor = params.cursor;
    if (params?.limit !== undefined) query.limit = params.limit;
    return read(
      client.GET("/api/v1/threads/{threadId}/turns", {
        params: { path: { threadId }, query },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  async streamThreadTurn(
    threadId: string,
    request: CreateThreadTurnRequest,
    handlers: ThreadTurnStreamHandlers,
    signal: AbortSignal,
  ): Promise<void> {
    let response: Response;
    let initialError: unknown;
    try {
      const result = await client.POST("/api/v1/threads/{threadId}/turns", {
        params: { path: { threadId } },
        body: request,
        signal,
        parseAs: "stream",
      });
      response = result.response;
      initialError = result.error;
    } catch {
      if (signal.aborted) return;
      handlers.onError({
        message:
          "Could not reach the pair writer. Check the service and retry.",
      });
      return;
    }

    if (!response.ok) {
      let problem = parseProblem(initialError);
      const contentType = response.headers.get("Content-Type") ?? "";
      if (!problem && contentType.startsWith("application/problem+json")) {
        try {
          problem = parseProblem(await response.json());
        } catch {
          // Ignore malformed error payloads.
        }
      }
      handlers.onError({
        ...(problem ? { problem } : {}),
        httpStatus: response.status,
        message:
          problem?.detail ??
          `The pair writer could not answer (HTTP ${response.status}).`,
      });
      return;
    }

    if (!response.body) {
      handlers.onError({
        message: "The pair writer returned an empty stream.",
      });
      return;
    }

    let finished = false;
    try {
      for await (const event of readSseStream(response.body, signal)) {
        if (signal.aborted) return;
        let parsed: unknown;
        try {
          parsed = JSON.parse(event.data);
        } catch {
          continue;
        }
        if (event.event === "started") {
          const started = parseTurnStarted(parsed);
          if (started) handlers.onStarted(started);
        } else if (
          event.event === "delta" &&
          isRecord(parsed) &&
          typeof parsed["text"] === "string"
        ) {
          handlers.onDelta({ text: parsed["text"] });
        } else if (
          event.event === "abDelta" &&
          isRecord(parsed) &&
          (parsed["slot"] === "a" || parsed["slot"] === "b") &&
          typeof parsed["text"] === "string"
        ) {
          handlers.onAbDelta?.({
            slot: parsed["slot"],
            text: parsed["text"],
          });
        } else if (
          event.event === "abReady" &&
          isRecord(parsed) &&
          typeof parsed["comparisonId"] === "string" &&
          typeof parsed["threadId"] === "string" &&
          typeof parsed["turnId"] === "string" &&
          typeof parsed["replyA"] === "string" &&
          typeof parsed["replyB"] === "string"
        ) {
          finished = true;
          handlers.onAbReady?.({
            comparisonId: parsed["comparisonId"],
            threadId: parsed["threadId"],
            turnId: parsed["turnId"],
            replyA: parsed["replyA"],
            replyB: parsed["replyB"],
          });
          return;
        } else if (event.event === "done") {
          const done = parseTurnDone(parsed);
          if (done) {
            finished = true;
            handlers.onDone(done);
            return;
          }
        } else if (event.event === "error") {
          finished = true;
          const problem = parseProblem(parsed);
          handlers.onError({
            ...(problem ? { problem } : {}),
            ...(problem ? { httpStatus: problem.status } : {}),
            message:
              problem?.detail ??
              "The pair writer stopped before finishing the reply.",
          });
          return;
        }
      }
    } catch {
      if (signal.aborted) return;
      handlers.onInterrupted();
      return;
    }

    if (!finished && !signal.aborted) {
      handlers.onInterrupted();
    }
  },

  stopThreadStream(threadId: string, signal?: AbortSignal): Promise<void> {
    return send(
      client.DELETE("/api/v1/threads/{threadId}/stream", {
        params: { path: { threadId } },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  getPendingComparison(
    threadId: string,
    signal?: AbortSignal,
  ): Promise<PendingAbComparisonResponse> {
    return read(
      client.GET("/api/v1/threads/{threadId}/pending-comparison", {
        params: { path: { threadId } },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  submitTurnChoice(
    threadId: string,
    turnId: string,
    choice: AbChoice,
    signal?: AbortSignal,
  ): Promise<ThreadTurnChoiceResponse> {
    return read(
      client.PUT("/api/v1/threads/{threadId}/turns/{turnId}/choice", {
        params: { path: { threadId, turnId } },
        body: { choice },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  replaceThreadTurnSuggestionOutcome(
    threadId: string,
    turnId: string,
    outcome: SuggestionOutcome,
    signal?: AbortSignal,
  ): Promise<void> {
    return send(
      client.PUT(
        "/api/v1/threads/{threadId}/turns/{turnId}/suggestion-outcome",
        {
          params: { path: { threadId, turnId } },
          body: { outcome },
          ...(signal ? { signal } : {}),
        },
      ),
    );
  },

  replaceThreadRead(
    threadId: string,
    readValue: boolean,
    signal?: AbortSignal,
  ): Promise<Thread> {
    return read(
      client.PUT("/api/v1/threads/{threadId}/read", {
        params: { path: { threadId } },
        body: { read: readValue },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  exportThread(
    threadId: string,
    params?: { format?: ThreadExportFormat; includeSnapshots?: boolean },
    signal?: AbortSignal,
  ): Promise<ThreadExport> {
    const query: {
      format?: ThreadExportFormat;
      includeSnapshots?: boolean;
    } = {};
    if (params?.format !== undefined) query.format = params.format;
    if (params?.includeSnapshots !== undefined) {
      query.includeSnapshots = params.includeSnapshots;
    }
    return read(
      client.GET("/api/v1/threads/{threadId}/export", {
        params: { path: { threadId }, query },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  deleteThread(threadId: string, signal?: AbortSignal): Promise<void> {
    return send(
      client.DELETE("/api/v1/threads/{threadId}", {
        params: { path: { threadId } },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  getSnapshot(snapshotId: string, signal?: AbortSignal): Promise<TextSnapshot> {
    return read(
      client.GET("/api/v1/snapshots/{snapshotId}", {
        params: { path: { snapshotId } },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  async streamDocumentReview(
    documentId: string,
    request: CreateDocumentReviewRequest,
    handlers: DocumentReviewStreamHandlers,
    signal: AbortSignal,
  ): Promise<void> {
    let response: Response;
    let initialError: unknown;
    try {
      const result = await client.POST(
        "/api/v1/documents/{documentId}/reviews",
        {
          params: { path: { documentId } },
          body: request,
          signal,
          parseAs: "stream",
        },
      );
      response = result.response;
      initialError = result.error;
    } catch {
      if (signal.aborted) return;
      handlers.onError({
        message: "Could not reach the Writer service for background review.",
      });
      return;
    }

    if (!response.ok) {
      let problem = parseProblem(initialError);
      const contentType = response.headers.get("Content-Type") ?? "";
      if (!problem && contentType.startsWith("application/problem+json")) {
        try {
          problem = parseProblem(await response.json());
        } catch {
          // Ignore malformed error payloads.
        }
      }
      handlers.onError({
        ...(problem ? { problem } : {}),
        httpStatus: response.status,
        message:
          problem?.detail ??
          `Background review could not start (HTTP ${response.status}).`,
      });
      return;
    }

    if (!response.body) {
      handlers.onError({
        message: "Background review returned an empty stream.",
      });
      return;
    }

    let finished = false;
    try {
      for await (const event of readSseStream(response.body, signal)) {
        if (signal.aborted) return;
        let parsed: unknown;
        try {
          parsed = JSON.parse(event.data);
        } catch {
          continue;
        }
        if (event.event === "finding") {
          const findingEvent = parseReviewFindingEvent(parsed);
          if (findingEvent) handlers.onFinding(findingEvent);
        } else if (event.event === "abReady") {
          const comparison = parsePendingReviewAbComparison(parsed);
          if (comparison) handlers.onAbReady?.(comparison);
        } else if (event.event === "done") {
          const done = parseReviewDoneEvent(parsed);
          if (done) {
            finished = true;
            handlers.onDone(done);
            return;
          }
        } else if (event.event === "error") {
          finished = true;
          const problem = parseProblem(parsed);
          handlers.onError({
            ...(problem ? { problem } : {}),
            ...(problem ? { httpStatus: problem.status } : {}),
            message:
              problem?.detail ?? "Background review stopped before completing.",
          });
          return;
        }
      }
    } catch {
      if (signal.aborted) return;
      handlers.onError({
        message: "Background review stream was interrupted.",
      });
      return;
    }

    if (!finished && !signal.aborted) {
      handlers.onError({
        message: "Background review ended without a done event.",
      });
    }
  },

  listDocumentFindings(
    documentId: string,
    signal?: AbortSignal,
  ): Promise<DocumentFindings> {
    return read(
      client.GET("/api/v1/documents/{documentId}/findings", {
        params: { path: { documentId } },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  getDocumentPendingReviewComparison(
    documentId: string,
    signal?: AbortSignal,
  ): Promise<PendingReviewAbComparisonResponse> {
    return read(
      client.GET("/api/v1/documents/{documentId}/review-ab", {
        params: { path: { documentId } },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  submitDocumentReviewAbChoice(
    documentId: string,
    comparisonId: string,
    choice: AbChoice,
    signal?: AbortSignal,
  ): Promise<DocumentReviewAbChoiceResponse> {
    return read(
      client.PUT(
        "/api/v1/documents/{documentId}/review-ab/{comparisonId}/choice",
        {
          params: { path: { documentId, comparisonId } },
          body: { choice },
          ...(signal ? { signal } : {}),
        },
      ),
    );
  },

  replaceFindingOutcome(
    findingId: string,
    outcome: FindingImplicitOutcome,
    signal?: AbortSignal,
  ): Promise<void> {
    return send(
      client.PUT("/api/v1/findings/{findingId}/outcome", {
        params: { path: { findingId } },
        body: { outcome },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  deleteFinding(findingId: string, signal?: AbortSignal): Promise<void> {
    return send(
      client.DELETE("/api/v1/findings/{findingId}", {
        params: { path: { findingId } },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  createDocumentDismissal(
    documentId: string,
    request: CreateDocumentDismissalRequest,
    signal?: AbortSignal,
  ): Promise<Dismissal> {
    return read(
      client.POST("/api/v1/documents/{documentId}/dismissals", {
        params: { path: { documentId } },
        body: request,
        ...(signal ? { signal } : {}),
      }),
    );
  },

  replacePairWriterPause(
    request: ReplacePairWriterPauseRequest,
    signal?: AbortSignal,
  ): Promise<PairWriterPauseStatus> {
    return read(
      client.PUT("/api/v1/pair-writer/pause", {
        body: request,
        ...(signal ? { signal } : {}),
      }),
    );
  },

  listArtifacts(
    params?: { bookRootId?: string; kind?: ArtifactKind },
    signal?: AbortSignal,
  ): Promise<ArtifactList> {
    const query: { bookRootId?: string; kind?: ArtifactKind } = {};
    if (params?.bookRootId !== undefined) query.bookRootId = params.bookRootId;
    if (params?.kind !== undefined) query.kind = params.kind;
    return read(
      client.GET("/api/v1/artifacts", {
        params: { query },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  replaceArtifactOverride(
    entryId: string,
    request: ReplaceArtifactOverrideRequest,
    signal?: AbortSignal,
  ): Promise<ArtifactEntry> {
    return read(
      client.PUT("/api/v1/artifacts/{entryId}/override", {
        params: { path: { entryId } },
        body: request,
        ...(signal ? { signal } : {}),
      }),
    );
  },

  deleteArtifactOverride(entryId: string, signal?: AbortSignal): Promise<void> {
    return send(
      client.DELETE("/api/v1/artifacts/{entryId}/override", {
        params: { path: { entryId } },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  deleteArtifactEntry(entryId: string, signal?: AbortSignal): Promise<void> {
    return send(
      client.DELETE("/api/v1/artifacts/{entryId}", {
        params: { path: { entryId } },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  createDocumentSettlement(
    documentId: string,
    signal?: AbortSignal,
  ): Promise<DocumentSettlement> {
    return read(
      client.POST("/api/v1/documents/{documentId}/settlements", {
        params: { path: { documentId } },
        ...(signal ? { signal } : {}),
      }),
    );
  },

  async subscribePairWriterEvents(
    handlers: PairWriterEventHandlers,
    signal: AbortSignal,
  ): Promise<void> {
    const result = await client.GET("/api/v1/pair-writer/events", {
      signal,
      parseAs: "stream",
    });
    if (!result.response.ok || !result.response.body) {
      throw new Error(
        `Pair-writer event stream failed (HTTP ${result.response.status})`,
      );
    }
    for await (const event of readSseStream(result.response.body, signal)) {
      if (signal.aborted) return;
      let parsed: unknown;
      try {
        parsed = JSON.parse(event.data);
      } catch {
        continue;
      }
      if (event.event === "findingsUpdated") {
        const ev = parseFindingsUpdatedEvent(parsed);
        if (ev) handlers.onFindingsUpdated?.(ev);
      } else if (event.event === "reviewAbReady") {
        const ev = parseReviewAbReadyEvent(parsed);
        if (ev) handlers.onReviewAbReady?.(ev);
      } else if (event.event === "artifactsUpdated") {
        if (isRecord(parsed) && typeof parsed["bookRootId"] === "string") {
          handlers.onArtifactsUpdated?.({ bookRootId: parsed["bookRootId"] });
        }
      } else if (event.event === "pauseChanged") {
        const ev = parsePauseChangedEvent(parsed);
        if (ev) handlers.onPauseChanged?.(ev);
      } else if (event.event === "powerChanged") {
        const ev = parsePowerChangedEvent(parsed);
        if (ev) handlers.onPowerChanged?.(ev);
      } else if (event.event === "threadActivity") {
        const ev = parseThreadActivityEvent(parsed);
        if (ev) handlers.onThreadActivity?.(ev);
      } else if (event.event === "modelsChanged") {
        const ev = parseModelsChangedEvent(parsed);
        if (ev) handlers.onModelsChanged?.(ev);
      } else if (
        event.event === "promptsChanged" &&
        isRecord(parsed) &&
        typeof parsed["conversation"] === "string" &&
        typeof parsed["pauseReview"] === "string" &&
        typeof parsed["review"] === "string"
      ) {
        handlers.onPromptsChanged?.({
          conversation: parsed["conversation"],
          pauseReview: parsed["pauseReview"],
          review: parsed["review"],
        });
      } else if (
        event.event === "abTrialChanged" &&
        isRecord(parsed) &&
        typeof parsed["active"] === "boolean"
      ) {
        handlers.onAbTrialChanged?.({ active: parsed["active"] });
      }
    }
  },
};

export const AssistantContext = createContext<Assistant>(serviceAssistant);

export interface ReadOnlySourceView {
  title: string;
  subtitle: string;
  markdown: string;
  documentId: string;
}

export interface WriterMessage {
  id: string;
  turnId: string;
  role: "writer";
  text: string;
  selectionQuote: string | null;
  contextTitles: readonly string[];
}

export interface AbMessageState {
  comparisonId: string | null;
  replyA: string;
  replyB: string;
  activeSlot: "a" | "b" | null;
  ready: boolean;
  submittingChoice: AbChoice | null;
  choiceError: string | null;
}

export interface AssistantMessage {
  id: string;
  turnId: string;
  role: "assistant";
  text: string;
  readingWords: number;
  streaming: boolean;
  stopped: boolean;
  error: string | null;
  persisted: boolean;
  // Writer message text paired with this reply so Retry can resend against
  // the current draft.
  promptText: string;
  whatItRead: WhatItRead | null;
  abComparison?: AbMessageState | null;
}

export interface DividerMessage {
  id: string;
  role: "divider";
  text: string;
}

export type ThreadMessage = WriterMessage | AssistantMessage | DividerMessage;

export interface PinnedFinding {
  findingId: string;
  documentId: string;
  agent: string;
  agentLabel: string;
  quote: string;
  note: string;
  passages?: readonly PinnedPassageInput[];
}

export interface ChatThread {
  id: string;
  title: string;
  documentId: string;
  documentTitle: string;
  documentDeleted: boolean;
  findingId: string | null;
  pinnedFinding: PinnedFinding | null;
  unread: boolean;
  streaming: boolean;
  lastTurnDocumentSnapshotId: string | null;
  lastTurnDraftSnapshotId: string | null;
  turnCount: number;
  createdAt: string;
  lastActivityAt: string;
  persisted: boolean;
  turnsLoaded: boolean;
  messages: readonly ThreadMessage[];
}

export type AssistantSignal = "idle" | "streaming" | "unread";

export interface ReadinessState {
  checked: boolean;
  checking: boolean;
  status: PairWriterStatus | null;
}

export type ChatView = "thread" | "list";

export interface PendingSendInfo {
  threadId: string | null;
  documentId: string;
}

export interface ConversationSnapshot {
  threads: readonly ChatThread[];
  docThreads: readonly ChatThread[];
  allNextCursor: string | null;
  docNextCursor: string | null;
  loadingMoreAll: boolean;
  loadingMoreDoc: boolean;
  loadingThreadId: string | null;
  activeThreadId: string | null;
  activeThread: ChatThread | null;
  streamingThread: ChatThread | null;
  view: ChatView;
  draft: string;
  readiness: ReadinessState;
  pendingSend: PendingSendInfo | null;
  streamingThreadId: string | null;
  streamingMessageId: string | null;
  extraContext: readonly ContextDocEntry[];
  ignoredSelectionKey: string | null;
  viewingSource: ReadOnlySourceView | null;
  signal: AssistantSignal;
  abTrialActive: boolean;
  announcement: { id: number; text: string } | null;
}

// Control characters (U+0000-U+001F, U+007F-U+009F) plus Unicode line and
// paragraph separators (U+2028, U+2029), matching Title::parse in writer-domain.
const FORBIDDEN_TITLE_CHARS = /[\p{Cc}\u2028\u2029]/gu;
const MAX_SERVER_TITLE_CHARS = 200;

function stripLoneSurrogates(raw: string): string {
  let out = "";
  for (const ch of raw) {
    const cp = ch.codePointAt(0) ?? 0;
    if (cp < 0xd800 || cp > 0xdfff) {
      out += ch;
    }
  }
  return out;
}

function sanitizeTitleText(raw: string): string {
  return stripLoneSurrogates(raw)
    .replace(FORBIDDEN_TITLE_CHARS, " ")
    .replace(/\p{White_Space}+/gu, " ")
    .trim();
}

function truncateCodePoints(
  text: string,
  maxChars: number,
  keepChars: number,
): string {
  const chars = Array.from(text);
  if (chars.length <= maxChars) return text;
  const cut = chars.slice(0, Math.max(1, keepChars)).join("").trimEnd();
  return cut ? `${cut}…` : `${chars[0]}…`;
}

function makeThreadTitle(prompt: string): string {
  const clean = sanitizeTitleText(prompt);
  if (!clean) return "New chat";
  return truncateCodePoints(clean, 46, 44);
}

function makeFindingThreadTitle(agentLabel: string, quote: string): string {
  const cleanLabel = sanitizeTitleText(agentLabel) || "Finding";
  const cleanQuote = sanitizeTitleText(quote);
  if (!cleanQuote) {
    return truncateCodePoints(
      cleanLabel,
      MAX_SERVER_TITLE_CHARS,
      MAX_SERVER_TITLE_CHARS - 1,
    );
  }
  const snippet = truncateCodePoints(cleanQuote, 32, 30);
  return truncateCodePoints(
    `${cleanLabel}: “${snippet}”`,
    MAX_SERVER_TITLE_CHARS,
    MAX_SERVER_TITLE_CHARS - 1,
  );
}

export function selectionKey(
  selection: { text: string; from: number; to: number } | null,
): string | null {
  if (!selection || !selection.text.trim()) return null;
  return `${selection.from}:${selection.to}:${selection.text}`;
}

function pinnedFromApi(
  documentId: string,
  pinned: ApiPinnedFinding | null,
): PinnedFinding | null {
  if (!pinned) return null;
  return {
    findingId: pinned.findingId,
    documentId: pinned.passages[0]?.documentId ?? documentId,
    agent: pinned.agent,
    agentLabel: agentLabelFor(pinned.agent),
    quote: pinned.quote,
    note: pinned.note,
    passages: pinned.passages.map((p) => ({
      documentId: p.documentId,
      contentHash: p.contentHash,
      blockKind: p.blockKind,
      quote: p.quote,
      ...(p.snapshotId !== null ? { snapshotId: p.snapshotId } : {}),
    })),
  };
}

function threadFromApi(
  api: Thread,
  existing?: ChatThread,
  locallyStreaming = false,
): ChatThread {
  if (locallyStreaming && existing) {
    return {
      id: api.id,
      title: api.title,
      documentId: api.documentId,
      documentTitle: api.documentTitle,
      documentDeleted: api.documentDeleted,
      findingId: api.findingId,
      pinnedFinding: pinnedFromApi(api.documentId, api.pinnedFinding),
      unread: existing.unread,
      streaming: true,
      lastTurnDocumentSnapshotId:
        api.lastTurnDocumentSnapshotId ?? existing.lastTurnDocumentSnapshotId,
      lastTurnDraftSnapshotId:
        api.lastTurnDraftSnapshotId ?? existing.lastTurnDraftSnapshotId,
      turnCount: Math.max(existing.turnCount, api.turnCount),
      createdAt: api.createdAt,
      lastActivityAt: existing.lastActivityAt,
      persisted: true,
      turnsLoaded: existing.turnsLoaded,
      messages: existing.messages,
    };
  }
  const sameTurnCount = existing && existing.turnCount === api.turnCount;
  const turnsUpToDate =
    existing !== undefined &&
    existing.turnsLoaded &&
    sameTurnCount &&
    !api.streaming &&
    !existing.streaming;
  return {
    id: api.id,
    title: api.title,
    documentId: api.documentId,
    documentTitle: api.documentTitle,
    documentDeleted: api.documentDeleted,
    findingId: api.findingId,
    pinnedFinding: pinnedFromApi(api.documentId, api.pinnedFinding),
    unread: api.unread,
    streaming: api.streaming,
    lastTurnDocumentSnapshotId: api.lastTurnDocumentSnapshotId,
    lastTurnDraftSnapshotId: api.lastTurnDraftSnapshotId,
    turnCount: api.turnCount,
    createdAt: api.createdAt,
    lastActivityAt: api.lastActivityAt,
    persisted: true,
    turnsLoaded: turnsUpToDate ? true : api.turnCount === 0 && !api.streaming,
    messages: existing ? existing.messages : [],
  };
}

function messagesFromTurns(turns: readonly Turn[]): ThreadMessage[] {
  const messages: ThreadMessage[] = [];
  for (const turn of turns) {
    if (turn.continuedAgainstCurrentDraft) {
      messages.push({
        id: `divider:${turn.id}`,
        role: "divider",
        text: "Continuing against the current draft",
      });
    }
    messages.push({
      id: `writer:${turn.id}`,
      turnId: turn.id,
      role: "writer",
      text: turn.userMessage,
      selectionQuote: turn.selection?.text ?? null,
      contextTitles: turn.addedDocuments.map((d) => d.title),
    });
    messages.push({
      id: `assistant:${turn.id}`,
      turnId: turn.id,
      role: "assistant",
      text: turn.assistantReply,
      readingWords: turn.whatItRead.totalWords,
      streaming: turn.status === "streaming",
      stopped: turn.status === "stopped",
      error:
        turn.status === "failed" ? errorMessageForCode(turn.errorCode) : null,
      persisted: true,
      promptText: turn.userMessage,
      whatItRead: turn.whatItRead,
    });
  }
  return messages;
}

function primaryDocumentSnapshotId(turn: Turn): string {
  const docSource = turn.whatItRead.sources.find(
    (source) => source.kind === "document" && source.snapshotId !== null,
  );
  return docSource?.snapshotId ?? turn.draftSnapshotId;
}

function isUuid(value: string): boolean {
  return /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(
    value,
  );
}

// Holds persisted chat threads synchronized with the service, the single
// active reply stream, `+ Context` documents, readiness state, snapshot cache,
// and read-only source inspection. Owned by WorkspaceShell so it survives
// overlaid pane unmount/remount and streaming updates never re-render the
// document editor.
export interface TrackedSuggestionTurn {
  threadId: string;
  turnId: string;
  documentId: string;
  baselineNormalized: string;
  suggestions: readonly string[];
  citedQuotes: readonly string[];
  reportedOutcome: SuggestionOutcome | null;
}

function normalizeSuggestionText(text: string): string {
  return text
    .toLowerCase()
    .replace(/[*_`~“”"‘’]/g, " ")
    .replace(/[^a-z0-9\p{L}\p{N}\s'-]/gu, " ")
    .replace(/\s+/g, " ")
    .trim();
}

function contentTokens(normalized: string): string[] {
  return normalized.split(" ").filter((word) => word.length >= 4);
}

// Extracts italicized alternatives and cited document quotes from a completed
// conversation reply so passive document edits can classify whether the writer
// kept, edited, or discarded the reply's suggestion without extra clicks.
export function extractSuggestionTracker(
  threadId: string,
  turnId: string,
  documentId: string,
  replyText: string,
  documentMarkdown: string,
  selectionText?: string | null,
): TrackedSuggestionTurn | null {
  const baselineNormalized = normalizeSuggestionText(documentMarkdown);
  const suggestions: string[] = [];
  const citedQuotes: string[] = [];

  for (const line of replyText.split("\n")) {
    for (const seg of parseReplyInline(line)) {
      if (seg.kind === "italic") {
        const norm = normalizeSuggestionText(seg.text);
        if (
          norm.length >= 8 &&
          norm.split(" ").length >= 2 &&
          !baselineNormalized.includes(norm) &&
          !suggestions.includes(norm)
        ) {
          suggestions.push(norm);
        }
      } else if (seg.kind === "quote") {
        const norm = normalizeSuggestionText(seg.text);
        if (
          norm.length >= 6 &&
          baselineNormalized.includes(norm) &&
          !citedQuotes.includes(norm)
        ) {
          citedQuotes.push(norm);
        }
      }
    }
  }

  if (selectionText) {
    const normSel = normalizeSuggestionText(selectionText);
    if (
      normSel.length >= 6 &&
      baselineNormalized.includes(normSel) &&
      !citedQuotes.includes(normSel)
    ) {
      citedQuotes.push(normSel);
    }
  }

  if (suggestions.length === 0 && citedQuotes.length === 0) {
    return null;
  }

  return {
    threadId,
    turnId,
    documentId,
    baselineNormalized,
    suggestions,
    citedQuotes,
    reportedOutcome: null,
  };
}

// Classifies the current document text against a tracked conversation reply's
// suggestions: verbatim adoption -> "kept", revised adoption or edited cited
// passage -> "edited", reverted back to pre-reply text after adopting ->
// "discarded", or `null` while the writer has not yet touched it.
export function classifySuggestionAdoption(
  tracker: TrackedSuggestionTurn,
  currentDocumentMarkdown: string,
): SuggestionOutcome | null {
  const currentNorm = normalizeSuggestionText(currentDocumentMarkdown);
  if (currentNorm === tracker.baselineNormalized) {
    return tracker.reportedOutcome !== null ? "discarded" : null;
  }

  // 1. Verbatim suggestion present in the edited document -> kept.
  for (const suggestion of tracker.suggestions) {
    if (currentNorm.includes(suggestion)) {
      return "kept";
    }
  }

  // 2. Substantial content-word overlap with a suggestion (words not already in
  //    baseline) or direct edit to a cited/selected quote -> edited.
  for (const suggestion of tracker.suggestions) {
    const tokens = contentTokens(suggestion);
    const novel = tokens.filter((w) => !tracker.baselineNormalized.includes(w));
    if (novel.length >= 2) {
      const matched = novel.filter((w) => currentNorm.includes(w)).length;
      if (matched >= 2 && matched / novel.length >= 0.5) {
        return "edited";
      }
    }
  }

  for (const quote of tracker.citedQuotes) {
    if (!currentNorm.includes(quote)) {
      return "edited";
    }
  }

  return tracker.reportedOutcome;
}

export class ConversationStore {
  private assistant: Assistant;
  private readonly bridge: EditorBridge;
  private readonly listeners = new Set<() => void>();

  private threadsById = new Map<string, ChatThread>();
  private allThreadIds: string[] = [];
  private docThreadIds: string[] = [];
  private allNextCursor: string | null = null;
  private docNextCursor: string | null = null;
  private loadingMoreAll = false;
  private loadingMoreDoc = false;
  private loadingThreadId: string | null = null;
  private allLoadSeq = 0;
  private docLoadSeq = 0;

  private activeThreadId: string | null = null;
  private userSelectedNewChat = false;
  private view: ChatView = "thread";
  private draft = "";
  private readiness: ReadinessState = {
    checked: false,
    checking: false,
    status: null,
  };
  private streaming: {
    threadId: string;
    turnId: string;
    messageId: string;
    started: boolean;
    stopRequested: boolean;
    controller: AbortController;
  } | null = null;
  private pendingSend: {
    threadId: string | null;
    documentId: string;
    controller: AbortController;
    restoreDraft: string | null;
  } | null = null;
  private extraContext: ContextDocEntry[] = [];
  private ignoredSelectionKey: string | null = null;
  private viewingSource: ReadOnlySourceView | null = null;
  private abTrialActive = false;
  private announcement: { id: number; text: string } | null = null;
  private nextAnnouncementId = 1;

  private openDocumentId: string | null = null;
  private openDocumentTitle = "";
  private workspaceTitles: ReadonlyMap<string, string> | null = null;
  private assistantOpen = false;
  private hasSyncedOpenOnce = false;
  private chatTabVisible = true;
  private lastBusy = false;
  private disposed = false;
  private readonly busyListeners = new Set<(busy: boolean) => void>();
  private readonly statusListeners = new Set<
    (status: PairWriterStatus) => void
  >();
  private pendingTargetThread: { documentId: string; threadId: string } | null =
    null;

  private readonly snapshotCache = new Map<string, TextSnapshot>();
  private readonly draftHashCache = new Map<string, string>();
  private readonly creatingThreads = new Map<string, Promise<Thread | null>>();
  private readonly loadingTurns = new Set<string>();
  private readonly resyncTimers = new Map<
    string,
    ReturnType<typeof setTimeout>
  >();

  private cachedSnapshot: ConversationSnapshot | null = null;
  private trackedSuggestion: TrackedSuggestionTurn | null = null;
  private suggestionCheckTimer: ReturnType<typeof setTimeout> | null = null;
  private readonly unsubTransaction: () => void;

  constructor(assistant: Assistant, bridge: EditorBridge) {
    this.assistant = assistant;
    this.bridge = bridge;
    this.unsubTransaction = this.bridge.onTransaction((report) => {
      this.scheduleSuggestionCheck(report.documentId);
    });
    void this.loadAllThreads();
  }

  private scheduleSuggestionCheck(documentId: string): void {
    const tracker = this.trackedSuggestion;
    if (!tracker || tracker.documentId !== documentId || this.disposed) return;
    if (this.suggestionCheckTimer !== null) {
      clearTimeout(this.suggestionCheckTimer);
    }
    this.suggestionCheckTimer = setTimeout(() => {
      this.suggestionCheckTimer = null;
      this.evaluateTrackedSuggestion(documentId);
    }, 1_200);
  }

  private evaluateTrackedSuggestion(documentId: string): void {
    const tracker = this.trackedSuggestion;
    if (!tracker || tracker.documentId !== documentId || this.disposed) return;
    const snap = this.bridge.readSnapshot(documentId);
    if (!snap) return;
    const outcome = classifySuggestionAdoption(tracker, snap.markdown);
    if (outcome !== null && outcome !== tracker.reportedOutcome) {
      tracker.reportedOutcome = outcome;
      void this.assistant
        .replaceThreadTurnSuggestionOutcome?.(
          tracker.threadId,
          tracker.turnId,
          outcome,
        )
        .catch(() => {});
    }
  }

  private flushDiscardedSuggestion(
    predicate?: (tracker: TrackedSuggestionTurn) => boolean,
  ): Promise<void> {
    const tracker = this.trackedSuggestion;
    if (!tracker || (predicate && !predicate(tracker))) {
      return Promise.resolve();
    }
    if (this.suggestionCheckTimer !== null) {
      clearTimeout(this.suggestionCheckTimer);
      this.suggestionCheckTimer = null;
      this.evaluateTrackedSuggestion(tracker.documentId);
    }
    this.trackedSuggestion = null;
    if (tracker.reportedOutcome !== null) {
      return Promise.resolve();
    }
    tracker.reportedOutcome = "discarded";
    return (
      this.assistant
        .replaceThreadTurnSuggestionOutcome?.(
          tracker.threadId,
          tracker.turnId,
          "discarded",
        )
        .catch(() => {}) ?? Promise.resolve()
    );
  }

  onBusyChange(listener: (busy: boolean) => void): () => void {
    this.busyListeners.add(listener);
    return () => this.busyListeners.delete(listener);
  }

  onStatusChange(listener: (status: PairWriterStatus) => void): () => void {
    this.statusListeners.add(listener);
    return () => this.statusListeners.delete(listener);
  }

  applyPauseChanged(event: PauseChangedEvent): void {
    if (!this.readiness.status) return;
    const prev = this.readiness.status;
    const backgroundAllowed =
      !event.paused &&
      (prev.power.policy !== "lowBatteryAutoPaused" || event.resumeAnyway);
    this.readiness = {
      ...this.readiness,
      status: {
        ...prev,
        paused: event.paused,
        resumeAnyway: event.resumeAnyway,
        power: { ...prev.power, backgroundAllowed },
      },
    };
    this.emit();
  }

  applyPowerChanged(event: PowerChangedEvent): void {
    if (!this.readiness.status) return;
    this.readiness = {
      ...this.readiness,
      status: {
        ...this.readiness.status,
        power: event.power,
      },
    };
    this.emit();
  }

  applyAbTrialChanged(active: boolean): void {
    if (this.abTrialActive === active) return;
    this.abTrialActive = active;
    this.emit();
  }

  handleThreadActivity(event: ThreadActivityEvent): void {
    if (this.disposed) return;
    if (this.streaming?.threadId === event.threadId) return;
    void this.resyncThread(event.threadId);
    void this.loadAllThreads();
    if (this.openDocumentId && this.openDocumentId === event.documentId) {
      void this.loadDocumentThreads(this.openDocumentId);
    }
  }

  resyncAfterReconnect(): void {
    if (this.disposed) return;
    void this.loadAllThreads();
    if (this.openDocumentId) {
      void this.loadDocumentThreads(this.openDocumentId);
    }
  }

  setAssistant(assistant: Assistant): void {
    this.assistant = assistant;
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  getSnapshot = (): ConversationSnapshot => {
    if (!this.cachedSnapshot) {
      const threads = this.orderedThreads(this.allThreadIds);
      const docThreads = this.openDocumentId
        ? this.orderedThreads(this.docThreadIds).filter(
            (t) => t.documentId === this.openDocumentId,
          )
        : [];
      const anyStreaming =
        this.streaming !== null ||
        this.pendingSend !== null ||
        threads.some((thread) => thread.streaming) ||
        docThreads.some((thread) => thread.streaming);
      const anyUnread =
        threads.some((thread) => thread.unread) ||
        docThreads.some((thread) => thread.unread);
      const signal: AssistantSignal = anyStreaming
        ? "streaming"
        : anyUnread
          ? "unread"
          : "idle";
      this.cachedSnapshot = {
        threads,
        docThreads,
        allNextCursor: this.allNextCursor,
        docNextCursor: this.docNextCursor,
        loadingMoreAll: this.loadingMoreAll,
        loadingMoreDoc: this.loadingMoreDoc,
        loadingThreadId: this.loadingThreadId,
        activeThreadId: this.activeThreadId,
        activeThread: this.activeThreadId
          ? (this.threadsById.get(this.activeThreadId) ?? null)
          : null,
        streamingThread: this.streaming?.threadId
          ? (this.threadsById.get(this.streaming.threadId) ?? null)
          : null,
        view: this.view,
        draft: this.draft,
        readiness: this.readiness,
        pendingSend: this.pendingSend
          ? {
              threadId: this.pendingSend.threadId,
              documentId: this.pendingSend.documentId,
            }
          : null,
        streamingThreadId: this.streaming?.threadId ?? null,
        streamingMessageId: this.streaming?.messageId ?? null,
        extraContext: this.extraContext,
        ignoredSelectionKey: this.ignoredSelectionKey,
        viewingSource: this.viewingSource,
        signal,
        abTrialActive: this.abTrialActive,
        announcement: this.announcement,
      };
    }
    return this.cachedSnapshot;
  };

  private orderedThreads(ids: readonly string[]): ChatThread[] {
    const out: ChatThread[] = [];
    for (const id of ids) {
      const thread = this.threadsById.get(id);
      if (thread) out.push(thread);
    }
    return out;
  }

  private emit(): void {
    if (this.disposed) return;
    const busy = this.streaming !== null || this.pendingSend !== null;
    if (busy !== this.lastBusy) {
      this.lastBusy = busy;
      for (const listener of this.busyListeners) listener(busy);
    }
    this.cachedSnapshot = null;
    for (const listener of this.listeners) listener();
  }

  dispose(): void {
    this.disposed = true;
    this.unsubTransaction();
    if (this.suggestionCheckTimer !== null) {
      clearTimeout(this.suggestionCheckTimer);
      this.suggestionCheckTimer = null;
    }
    this.trackedSuggestion = null;
    if (this.pendingSend) {
      this.pendingSend.controller.abort();
      this.pendingSend = null;
    }
    if (this.streaming) {
      // Disconnecting SSE does NOT stop a persisted turn on the service.
      this.streaming.controller.abort();
      this.streaming = null;
    }
    for (const timer of this.resyncTimers.values()) {
      clearTimeout(timer);
    }
    this.resyncTimers.clear();
  }

  private mergeThreadFromApi(api: Thread): ChatThread {
    const existing = this.threadsById.get(api.id);
    const locallyStreaming = this.streaming?.threadId === api.id;
    const merged = threadFromApi(api, existing, locallyStreaming);
    // Keep the live workspace title when the document exists and was renamed
    // since the last turn.
    if (this.workspaceTitles && !merged.documentDeleted) {
      const liveTitle = this.workspaceTitles.get(merged.documentId);
      if (liveTitle) merged.documentTitle = liveTitle;
    }
    this.threadsById.set(merged.id, merged);
    return merged;
  }

  private promoteThreadId(list: string[], threadId: string): string[] {
    return [threadId, ...list.filter((id) => id !== threadId)];
  }

  private async loadAllThreads(): Promise<void> {
    const seq = ++this.allLoadSeq;
    try {
      const page = await this.assistant.listThreads();
      if (this.disposed || seq !== this.allLoadSeq) return;
      const ids: string[] = [];
      for (const item of page.items) {
        this.mergeThreadFromApi(item);
        ids.push(item.id);
      }
      // Preserve any optimistic unpersisted thread at the top.
      for (const existingId of this.allThreadIds) {
        const existing = this.threadsById.get(existingId);
        if (existing && !existing.persisted && !ids.includes(existingId)) {
          ids.unshift(existingId);
        }
      }
      this.allThreadIds = ids;
      this.allNextCursor = page.nextCursor;
      if (this.activeThreadId && this.view === "thread") {
        const active = this.threadsById.get(this.activeThreadId);
        if (
          active &&
          active.persisted &&
          !active.turnsLoaded &&
          this.streaming?.threadId !== active.id
        ) {
          void this.loadThreadTurns(active.id);
        }
      }
      this.emit();
    } catch {
      // Leave existing state intact when the service is temporarily unreachable.
    }
  }

  async loadMoreAllThreads(): Promise<void> {
    if (this.loadingMoreAll || !this.allNextCursor) return;
    const cursor = this.allNextCursor;
    const seq = this.allLoadSeq;
    this.loadingMoreAll = true;
    this.emit();
    try {
      const page = await this.assistant.listThreads({ cursor });
      if (this.disposed || seq !== this.allLoadSeq) return;
      const seen = new Set(this.allThreadIds);
      for (const item of page.items) {
        this.mergeThreadFromApi(item);
        if (!seen.has(item.id)) {
          seen.add(item.id);
          this.allThreadIds.push(item.id);
        }
      }
      this.allNextCursor = page.nextCursor;
    } catch {
      // Ignore transient errors; writer can retry.
    } finally {
      if (!this.disposed) {
        this.loadingMoreAll = false;
        this.emit();
      }
    }
  }

  private async loadDocumentThreads(documentId: string): Promise<void> {
    const seq = ++this.docLoadSeq;
    try {
      const page = await this.assistant.listThreads({ documentId });
      if (
        this.disposed ||
        seq !== this.docLoadSeq ||
        this.openDocumentId !== documentId
      ) {
        return;
      }
      const ids: string[] = [];
      for (const item of page.items) {
        this.mergeThreadFromApi(item);
        ids.push(item.id);
      }
      for (const existingId of this.docThreadIds) {
        const existing = this.threadsById.get(existingId);
        if (
          existing &&
          existing.documentId === documentId &&
          !existing.persisted &&
          !ids.includes(existingId)
        ) {
          ids.unshift(existingId);
        }
      }
      this.docThreadIds = ids;
      this.docNextCursor = page.nextCursor;

      // Auto-select this document's last thread on open/reload unless the
      // writer already chose New chat, another thread, or the Chats list.
      if (
        !this.userSelectedNewChat &&
        this.view === "thread" &&
        this.activeThreadId === null &&
        ids.length > 0
      ) {
        const latestId = ids[0] ?? null;
        if (latestId) {
          this.activeThreadId = latestId;
          const latest = this.threadsById.get(latestId);
          if (latest && latest.persisted && !latest.turnsLoaded) {
            void this.loadThreadTurns(latestId);
          }
          if (this.assistantOpen && this.chatTabVisible && latest?.unread) {
            void this.markThreadRead(latestId);
          }
        }
      } else if (this.activeThreadId) {
        const active = this.threadsById.get(this.activeThreadId);
        if (active && active.persisted && !active.turnsLoaded) {
          void this.loadThreadTurns(active.id);
        }
        if (this.assistantOpen && this.chatTabVisible && active?.unread) {
          void this.markThreadRead(active.id);
        }
      }
      this.emit();
    } catch {
      // Leave existing state intact when the service is temporarily unreachable.
    }
  }

  async loadMoreDocumentThreads(): Promise<void> {
    if (this.loadingMoreDoc || !this.docNextCursor || !this.openDocumentId) {
      return;
    }
    const documentId = this.openDocumentId;
    const cursor = this.docNextCursor;
    const seq = this.docLoadSeq;
    this.loadingMoreDoc = true;
    this.emit();
    try {
      const page = await this.assistant.listThreads({ documentId, cursor });
      if (
        this.disposed ||
        seq !== this.docLoadSeq ||
        this.openDocumentId !== documentId
      ) {
        return;
      }
      const seen = new Set(this.docThreadIds);
      for (const item of page.items) {
        this.mergeThreadFromApi(item);
        if (!seen.has(item.id)) {
          seen.add(item.id);
          this.docThreadIds.push(item.id);
        }
      }
      this.docNextCursor = page.nextCursor;
    } catch {
      // Ignore transient errors; writer can retry.
    } finally {
      if (!this.disposed) {
        this.loadingMoreDoc = false;
        this.emit();
      }
    }
  }

  async loadThreadTurns(threadId: string, force = false): Promise<void> {
    const existing = this.threadsById.get(threadId);
    if (!existing || !existing.persisted) return;
    if (!force && existing.turnsLoaded) return;
    if (this.loadingTurns.has(threadId)) return;

    this.loadingTurns.add(threadId);
    if (this.activeThreadId === threadId) {
      this.loadingThreadId = threadId;
      this.emit();
    }
    try {
      const allTurns: Turn[] = [];
      let cursor: string | undefined;
      const seenCursors = new Set<string>();
      for (;;) {
        const page = await this.assistant.listThreadTurns(threadId, {
          ...(cursor ? { cursor } : {}),
          limit: 100,
        });
        if (this.disposed) return;
        allTurns.push(...page.items);
        if (!page.nextCursor || seenCursors.has(page.nextCursor)) break;
        seenCursors.add(page.nextCursor);
        cursor = page.nextCursor;
      }
      const current = this.threadsById.get(threadId);
      if (!current) return;
      // Do not overwrite live locally-streamed deltas if this thread is
      // actively streaming in this tab.
      if (this.streaming?.threadId === threadId) return;
      let messages = messagesFromTurns(allTurns);
      if (current.streaming && this.assistant.getPendingComparison) {
        try {
          const pendingResp =
            await this.assistant.getPendingComparison(threadId);
          if (!this.disposed && pendingResp.comparison) {
            const cmp = pendingResp.comparison;
            messages = messages.map((m) =>
              m.role === "assistant" && m.turnId === cmp.turnId
                ? {
                    ...m,
                    streaming: true,
                    abComparison: {
                      comparisonId: cmp.comparisonId,
                      replyA: cmp.replyA,
                      replyB: cmp.replyB,
                      activeSlot: null,
                      ready: true,
                      submittingChoice: null,
                      choiceError: null,
                    },
                  }
                : m,
            );
          }
        } catch {
          // Non-fatal: continue showing loaded turns.
        }
      }
      const updated: ChatThread = {
        ...current,
        turnsLoaded: true,
        turnCount: Math.max(current.turnCount, allTurns.length),
        messages,
      };
      this.threadsById.set(threadId, updated);
      const hasReadyComparison = messages.some(
        (m) => m.role === "assistant" && m.abComparison?.ready === true,
      );
      if (
        updated.streaming &&
        !hasReadyComparison &&
        this.streaming?.threadId !== threadId &&
        !this.resyncTimers.has(threadId)
      ) {
        this.scheduleResync(threadId);
      }
    } catch {
      // Leave state unchanged on transient load error.
    } finally {
      this.loadingTurns.delete(threadId);
      if (this.loadingThreadId === threadId) {
        this.loadingThreadId = null;
      }
      this.emit();
    }
  }

  private scheduleResync(threadId: string): void {
    if (this.disposed) return;
    const prev = this.resyncTimers.get(threadId);
    if (prev !== undefined) clearTimeout(prev);
    const timer = setTimeout(() => {
      this.resyncTimers.delete(threadId);
      void this.resyncThread(threadId);
    }, 600);
    this.resyncTimers.set(threadId, timer);
  }

  private async resyncThread(threadId: string): Promise<void> {
    if (this.disposed || this.streaming?.threadId === threadId) return;
    try {
      const prev = this.threadsById.get(threadId);
      const prevTurnCount = prev?.turnCount ?? -1;
      const prevTurnsLoaded = prev?.turnsLoaded ?? false;
      const apiThread = await this.assistant.getThread(threadId);
      if (this.disposed || this.streaming?.threadId === threadId) return;
      const merged = this.mergeThreadFromApi(apiThread);
      // Only reload turns once streaming finishes or when the persisted turn
      // count changed; intermediate deltas are not persisted between begin_turn
      // and finish_turn.
      const needsTurnReload =
        !merged.streaming ||
        !prevTurnsLoaded ||
        apiThread.turnCount !== prevTurnCount;
      if (needsTurnReload) {
        await this.loadThreadTurns(threadId, true);
      } else {
        let nextMessages = merged.messages;
        let reloadForMissingTurn = false;
        const hasReadyComparison = nextMessages.some(
          (m) => m.role === "assistant" && m.abComparison?.ready === true,
        );
        if (
          merged.streaming &&
          !hasReadyComparison &&
          this.assistant.getPendingComparison
        ) {
          try {
            const pendingResp =
              await this.assistant.getPendingComparison(threadId);
            if (this.disposed || this.streaming?.threadId === threadId) return;
            if (pendingResp.comparison) {
              const cmp = pendingResp.comparison;
              const matched = nextMessages.some(
                (m) => m.role === "assistant" && m.turnId === cmp.turnId,
              );
              if (matched) {
                nextMessages = nextMessages.map((m) =>
                  m.role === "assistant" && m.turnId === cmp.turnId
                    ? {
                        ...m,
                        streaming: true,
                        abComparison: {
                          comparisonId: cmp.comparisonId,
                          replyA: cmp.replyA,
                          replyB: cmp.replyB,
                          activeSlot: null,
                          ready: true,
                          submittingChoice: null,
                          choiceError: null,
                        },
                      }
                    : m,
                );
              } else {
                reloadForMissingTurn = true;
              }
            }
          } catch {
            // Non-fatal: retry on next resync tick.
          }
        }
        if (reloadForMissingTurn) {
          await this.loadThreadTurns(threadId, true);
        } else {
          this.threadsById.set(threadId, {
            ...merged,
            turnsLoaded: true,
            messages: nextMessages,
          });
          this.emit();
        }
      }
      const after = this.threadsById.get(threadId);
      const afterHasReadyComparison =
        after?.messages.some(
          (m) => m.role === "assistant" && m.abComparison?.ready === true,
        ) ?? false;
      if (
        after &&
        !after.streaming &&
        after.unread &&
        this.assistantOpen &&
        this.chatTabVisible &&
        this.view === "thread" &&
        this.activeThreadId === threadId
      ) {
        void this.markThreadRead(threadId);
      } else if (merged.streaming && !afterHasReadyComparison) {
        this.scheduleResync(threadId);
      }
    } catch {
      // Ignore transient error; next view change or reload will resync.
    }
  }

  setAssistantOpen(open: boolean): void {
    const becameOpen = open && !this.assistantOpen;
    const isInitialSync = !this.hasSyncedOpenOnce;
    this.hasSyncedOpenOnce = true;
    this.assistantOpen = open;
    if (
      open &&
      this.chatTabVisible &&
      this.view === "thread" &&
      this.activeThreadId
    ) {
      void this.markThreadRead(this.activeThreadId);
    }
    if (becameOpen) {
      if (
        !isInitialSync ||
        (!this.readiness.checking && !this.readiness.checked)
      ) {
        void this.checkReadiness();
      }
      if (!isInitialSync) {
        void this.loadAllThreads();
      }
    }
  }

  setChatTabVisible(visible: boolean): void {
    this.chatTabVisible = visible;
    if (
      visible &&
      this.assistantOpen &&
      this.view === "thread" &&
      this.activeThreadId
    ) {
      void this.markThreadRead(this.activeThreadId);
    }
  }

  openFindingThread(finding: PinnedFinding): string {
    const existing = [...this.threadsById.values()].find(
      (t) =>
        t.findingId === finding.findingId ||
        (t.documentId === finding.documentId &&
          t.pinnedFinding?.findingId === finding.findingId),
    );
    if (existing) {
      this.activeThreadId = existing.id;
      this.userSelectedNewChat = false;
      this.view = "thread";
      if (existing.persisted && !existing.turnsLoaded) {
        void this.loadThreadTurns(existing.id);
      }
      if (this.assistantOpen && this.chatTabVisible && existing.unread) {
        void this.markThreadRead(existing.id);
      }
      this.emit();
      return existing.id;
    }

    const threadId = crypto.randomUUID();
    const nowIso = new Date().toISOString();
    const title = makeFindingThreadTitle(finding.agentLabel, finding.quote);
    const documentTitle = this.openDocumentTitle || "Untitled";
    const newThread: ChatThread = {
      id: threadId,
      title,
      documentId: finding.documentId,
      documentTitle,
      documentDeleted: false,
      findingId: finding.findingId,
      pinnedFinding: finding,
      unread: false,
      streaming: false,
      lastTurnDocumentSnapshotId: null,
      lastTurnDraftSnapshotId: null,
      turnCount: 0,
      createdAt: nowIso,
      lastActivityAt: nowIso,
      persisted: false,
      turnsLoaded: true,
      messages: [],
    };
    this.threadsById.set(threadId, newThread);
    this.allThreadIds = this.promoteThreadId(this.allThreadIds, threadId);
    if (this.openDocumentId === finding.documentId) {
      this.docThreadIds = this.promoteThreadId(this.docThreadIds, threadId);
    }
    this.activeThreadId = threadId;
    this.userSelectedNewChat = false;
    this.view = "thread";
    this.emit();

    const createReq: CreateThreadRequest = {
      threadId,
      documentId: finding.documentId,
      documentTitle,
      title,
      ...(isUuid(finding.findingId)
        ? {
            findingId: finding.findingId,
            pinnedFinding: {
              findingId: finding.findingId,
              agent: finding.agent,
              quote: finding.quote,
              note: finding.note,
              passages: finding.passages ? [...finding.passages] : [],
            },
          }
        : {}),
    };

    const createPromise = this.assistant
      .createThread(createReq)
      .then((serverThread) => {
        if (this.disposed) return null;
        this.creatingThreads.delete(threadId);
        if (serverThread.id !== threadId) {
          // Idempotent findingId hit an already-persisted thread on the service.
          this.threadsById.delete(threadId);
          this.allThreadIds = this.allThreadIds.filter((id) => id !== threadId);
          this.docThreadIds = this.docThreadIds.filter((id) => id !== threadId);
          const merged = this.mergeThreadFromApi(serverThread);
          this.allThreadIds = this.promoteThreadId(
            this.allThreadIds,
            merged.id,
          );
          if (this.openDocumentId === merged.documentId) {
            this.docThreadIds = this.promoteThreadId(
              this.docThreadIds,
              merged.id,
            );
          }
          if (this.activeThreadId === threadId) {
            this.activeThreadId = merged.id;
            if (!merged.turnsLoaded) void this.loadThreadTurns(merged.id);
            if (this.assistantOpen && this.chatTabVisible && merged.unread) {
              void this.markThreadRead(merged.id);
            }
          }
          this.emit();
          return serverThread;
        }
        const merged = this.mergeThreadFromApi(serverThread);
        merged.turnsLoaded = true;
        this.threadsById.set(merged.id, merged);
        this.emit();
        return serverThread;
      })
      .catch(() => {
        this.creatingThreads.delete(threadId);
        return null;
      });
    this.creatingThreads.set(threadId, createPromise);

    return threadId;
  }

  setOpenDocument(documentId: string | null, title: string): void {
    const changedDoc = documentId !== this.openDocumentId;
    if (changedDoc) {
      void this.flushDiscardedSuggestion((t) => t.documentId !== documentId);
    }
    this.openDocumentId = documentId;
    this.openDocumentTitle = title;

    if (!changedDoc) {
      if (documentId && title) {
        let updated = false;
        for (const [id, thread] of this.threadsById) {
          if (
            thread.documentId === documentId &&
            !thread.documentDeleted &&
            thread.documentTitle !== title
          ) {
            this.threadsById.set(id, { ...thread, documentTitle: title });
            updated = true;
          }
        }
        if (updated) this.emit();
      }
      return;
    }

    this.extraContext = [];
    this.ignoredSelectionKey = null;
    this.viewingSource = null;
    this.view = "thread";
    this.userSelectedNewChat = false;
    this.docThreadIds = [];
    this.docNextCursor = null;
    this.loadingMoreDoc = false;

    if (documentId) {
      if (
        this.pendingTargetThread &&
        this.pendingTargetThread.documentId === documentId &&
        this.threadsById.has(this.pendingTargetThread.threadId)
      ) {
        this.activeThreadId = this.pendingTargetThread.threadId;
        this.pendingTargetThread = null;
      } else {
        const cachedLatest = this.orderedThreads(this.allThreadIds).find(
          (t) => t.documentId === documentId,
        );
        this.activeThreadId = cachedLatest?.id ?? null;
      }
      if (this.activeThreadId) {
        const active = this.threadsById.get(this.activeThreadId);
        if (active && active.persisted && !active.turnsLoaded) {
          void this.loadThreadTurns(active.id);
        }
        if (this.assistantOpen && this.chatTabVisible && active?.unread) {
          void this.markThreadRead(active.id);
        }
      }
      this.emit();
      void this.loadDocumentThreads(documentId);
    } else {
      this.activeThreadId = null;
      this.pendingTargetThread = null;
      this.emit();
    }
  }

  prepareOpenDocumentForThread(threadId: string): string | null {
    const thread = this.threadsById.get(threadId);
    if (!thread || thread.documentDeleted) return null;
    this.pendingTargetThread = {
      documentId: thread.documentId,
      threadId: thread.id,
    };
    return thread.documentId;
  }

  syncWorkspaceDocuments(titlesById: ReadonlyMap<string, string>): void {
    this.workspaceTitles = titlesById;
    let changed = false;
    for (const [id, thread] of this.threadsById) {
      const nextTitle = titlesById.get(thread.documentId);
      if (nextTitle !== undefined) {
        if (thread.documentTitle !== nextTitle || thread.documentDeleted) {
          this.threadsById.set(id, {
            ...thread,
            documentTitle: nextTitle,
            documentDeleted: false,
          });
          changed = true;
        }
      } else if (!thread.documentDeleted) {
        this.threadsById.set(id, { ...thread, documentDeleted: true });
        changed = true;
      }
    }
    if (changed) this.emit();
  }

  async checkReadiness(signal?: AbortSignal): Promise<PairWriterStatus | null> {
    this.readiness = { ...this.readiness, checking: true };
    this.emit();
    const status = await this.assistant.checkReadiness(signal);
    if (signal?.aborted) {
      this.readiness = { ...this.readiness, checking: false };
      this.emit();
      return null;
    }
    this.readiness = { checked: true, checking: false, status };
    for (const listener of this.statusListeners) listener(status);
    this.emit();
    return status;
  }

  setDraft(draft: string): void {
    if (this.draft === draft) return;
    this.draft = draft;
    this.emit();
  }

  showThreadList(): void {
    const changed = this.view !== "list";
    this.view = "list";
    if (changed) this.emit();
    void this.loadAllThreads();
    if (this.openDocumentId) {
      void this.loadDocumentThreads(this.openDocumentId);
    }
  }

  startNewThread(): void {
    this.activeThreadId = null;
    this.userSelectedNewChat = true;
    this.view = "thread";
    this.emit();
  }

  selectThread(threadId: string): void {
    const thread = this.threadsById.get(threadId);
    if (!thread) return;
    this.activeThreadId = threadId;
    this.userSelectedNewChat = false;
    this.view = "thread";
    if (thread.persisted && !thread.turnsLoaded) {
      void this.loadThreadTurns(threadId);
    }
    if (this.assistantOpen && this.chatTabVisible && thread.unread) {
      void this.markThreadRead(threadId);
    }
    this.emit();
  }

  deleteThread(threadId: string): void {
    if (this.pendingSend?.threadId === threadId) {
      this.pendingSend.controller.abort();
      this.pendingSend = null;
    }
    if (this.streaming?.threadId === threadId) {
      this.streaming.controller.abort();
      this.streaming = null;
    }
    const existing = this.threadsById.get(threadId);
    if (!existing) return;
    this.threadsById.delete(threadId);
    this.allThreadIds = this.allThreadIds.filter((id) => id !== threadId);
    this.docThreadIds = this.docThreadIds.filter((id) => id !== threadId);
    if (this.activeThreadId === threadId) {
      this.activeThreadId = null;
      this.userSelectedNewChat = true;
    }
    const timer = this.resyncTimers.get(threadId);
    if (timer !== undefined) {
      clearTimeout(timer);
      this.resyncTimers.delete(threadId);
    }
    this.emit();

    const pendingCreate = this.creatingThreads.get(threadId);
    if (this.trackedSuggestion?.threadId === threadId) {
      this.trackedSuggestion = null;
    }
    const runDelete = async () => {
      if (pendingCreate) {
        const created = await pendingCreate;
        if (!created) return;
        await this.assistant.deleteThread(created.id).catch((err: unknown) => {
          if (!isNotFound(err)) throw err;
        });
        return;
      }
      if (!existing.persisted) return;
      await this.assistant.deleteThread(threadId).catch((err: unknown) => {
        if (!isNotFound(err)) throw err;
      });
    };
    void runDelete().catch(() => {
      // Restore server truth if delete failed unexpectedly.
      void this.loadAllThreads();
      if (this.openDocumentId) {
        void this.loadDocumentThreads(this.openDocumentId);
      }
    });
  }

  ignoreSelection(key: string): void {
    this.ignoredSelectionKey = key;
    if (this.openDocumentId) {
      this.bridge.setSelectionIgnored(this.openDocumentId, true);
    }
    this.emit();
  }

  clearIgnoredSelection(): void {
    if (this.ignoredSelectionKey === null) return;
    this.ignoredSelectionKey = null;
    if (this.openDocumentId) {
      this.bridge.setSelectionIgnored(this.openDocumentId, false);
    }
    this.emit();
  }

  addContextDocument(entry: ContextDocEntry): void {
    if (entry.documentId === this.openDocumentId) return;
    if (this.extraContext.some((c) => c.documentId === entry.documentId))
      return;
    this.extraContext = [...this.extraContext, entry];
    this.emit();
  }

  removeContextDocument(documentId: string): void {
    const next = this.extraContext.filter((c) => c.documentId !== documentId);
    if (next.length === this.extraContext.length) return;
    this.extraContext = next;
    this.emit();
  }

  openSource(source: ReadOnlySourceView): void {
    this.viewingSource = source;
    this.emit();
  }

  async openSnapshotSource(params: {
    snapshotId: string;
    documentId: string;
    title: string;
    subtitle?: string;
  }): Promise<boolean> {
    try {
      let snap = this.snapshotCache.get(params.snapshotId);
      if (!snap) {
        snap = await this.assistant.getSnapshot(params.snapshotId);
        if (this.disposed) return false;
        this.snapshotCache.set(params.snapshotId, snap);
      }
      const subtitle =
        params.subtitle ?? `${formatWords(snap.wordCount)} · as read`;
      this.openSource({
        documentId: params.documentId,
        title: params.title,
        subtitle,
        markdown: snap.content,
      });
      return true;
    } catch {
      this.announcement = {
        id: this.nextAnnouncementId++,
        text: `Could not open snapshot for ${params.title}.`,
      };
      this.emit();
      return false;
    }
  }

  async exportThread(
    threadId: string,
    format: ThreadExportFormat = "markdown",
  ): Promise<ThreadExport | null> {
    try {
      const exported = await this.assistant.exportThread(threadId, {
        format,
        ...(format === "json" ? { includeSnapshots: true } : {}),
      });
      if (this.disposed) return null;
      if (
        typeof document !== "undefined" &&
        typeof URL.createObjectURL === "function"
      ) {
        const blob = new Blob([exported.content], {
          type: exported.mediaType,
        });
        const url = URL.createObjectURL(blob);
        const link = document.createElement("a");
        link.href = url;
        link.download = exported.suggestedFilename;
        document.body.appendChild(link);
        link.click();
        link.remove();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
      }
      this.announcement = {
        id: this.nextAnnouncementId++,
        text: `Exported ${exported.suggestedFilename}.`,
      };
      this.emit();
      return exported;
    } catch {
      this.announcement = {
        id: this.nextAnnouncementId++,
        text: "Could not export this conversation.",
      };
      this.emit();
      return null;
    }
  }

  async getDraftSha256(
    documentId: string,
    version: string,
  ): Promise<string | null> {
    const key = `${documentId}:${version}`;
    const cached = this.draftHashCache.get(key);
    if (cached !== undefined) return cached;
    const snap = this.bridge.readSnapshot(documentId);
    if (!snap) return null;
    const digest = await sha256Hex(snap.markdown);
    if (this.draftHashCache.size > 32) {
      const firstKey = this.draftHashCache.keys().next().value;
      if (firstKey !== undefined) this.draftHashCache.delete(firstKey);
    }
    this.draftHashCache.set(key, digest);
    return digest;
  }

  closeSource(): void {
    if (!this.viewingSource) return;
    this.viewingSource = null;
    this.emit();
  }

  stopStreaming(): void {
    if (this.pendingSend) {
      const { controller, restoreDraft } = this.pendingSend;
      this.pendingSend = null;
      controller.abort();
      if (restoreDraft !== null && this.draft === "") {
        this.draft = restoreDraft;
      }
      this.emit();
      return;
    }
    if (!this.streaming) return;
    const active = this.streaming;
    active.stopRequested = true;
    this.updateAssistantMessage(active.threadId, active.messageId, (msg) => ({
      ...msg,
      streaming: false,
      stopped: true,
      abComparison: null,
    }));
    if (active.started) {
      void this.requestServerStop(active.threadId, active.messageId);
    }
  }

  private async requestServerStop(
    threadId: string,
    messageId: string,
  ): Promise<void> {
    try {
      await this.assistant.stopThreadStream(threadId);
    } catch {
      // Ignore 404 or network errors; we resync below if SSE didn't finish.
    }
    if (this.disposed) return;
    if (
      this.streaming?.threadId === threadId &&
      this.streaming.messageId === messageId
    ) {
      this.streaming.controller.abort();
      this.streaming = null;
      this.emit();
      await this.resyncThread(threadId);
    }
  }

  async send(explicitPrompt?: string): Promise<void> {
    if (this.streaming || this.pendingSend) return;
    const documentId = this.openDocumentId;
    if (!documentId) return;

    const active = this.activeThreadId
      ? (this.threadsById.get(this.activeThreadId) ?? null)
      : null;
    if (active && (active.documentId !== documentId || active.documentDeleted))
      return;

    const text = (explicitPrompt ?? this.draft).trim();
    if (!text) return;

    if (active) {
      void this.flushDiscardedSuggestion((t) => t.threadId === active.id);
    }

    // Capture the live document snapshot and context synchronously so switching
    // documents while readiness answers never sends an empty or mismatched draft.
    const capturedSnapshot = this.bridge.readSnapshot(documentId);
    if (!capturedSnapshot) return;
    const documentTitle = this.openDocumentTitle || "Untitled";
    const capturedContext = [...this.extraContext];
    const capturedIgnoredSelectionKey = this.ignoredSelectionKey;
    const restoreDraft = explicitPrompt === undefined ? this.draft : null;

    const controller = new AbortController();
    this.pendingSend = {
      threadId: active?.id ?? null,
      documentId,
      controller,
      restoreDraft,
    };
    if (explicitPrompt === undefined) {
      this.draft = "";
    }
    this.emit();

    const status = await this.checkReadiness(controller.signal);
    if (
      controller.signal.aborted ||
      this.pendingSend?.controller !== controller
    ) {
      return;
    }
    this.pendingSend = null;
    if (!status?.ready) {
      // Keep the writer's typed message intact when the pair writer is not ready.
      if (restoreDraft !== null && this.draft === "") {
        this.draft = restoreDraft;
      }
      this.emit();
      return;
    }

    const latestActive = active
      ? (this.threadsById.get(active.id) ?? null)
      : null;
    if (active && !latestActive) {
      this.emit();
      return;
    }

    await this.startTurn({
      text,
      documentId,
      documentTitle,
      existingThread: latestActive,
      capturedSnapshot,
      capturedContext,
      capturedIgnoredSelectionKey,
      replaceFailedMessageId: null,
    });
  }

  async retry(threadId: string, failedMessageId: string): Promise<void> {
    if (this.streaming || this.pendingSend) return;
    const documentId = this.openDocumentId;
    if (!documentId) return;
    const thread = this.threadsById.get(threadId);
    if (!thread || thread.documentId !== documentId || thread.documentDeleted) {
      return;
    }
    const failed = thread.messages.find(
      (m): m is AssistantMessage =>
        m.role === "assistant" && m.id === failedMessageId,
    );
    if (!failed) return;

    const capturedSnapshot = this.bridge.readSnapshot(documentId);
    if (!capturedSnapshot) return;
    const documentTitle = this.openDocumentTitle || thread.documentTitle;
    const capturedContext = [...this.extraContext];
    const capturedIgnoredSelectionKey = this.ignoredSelectionKey;

    const controller = new AbortController();
    this.pendingSend = {
      threadId,
      documentId,
      controller,
      restoreDraft: null,
    };
    this.emit();

    const status = await this.checkReadiness(controller.signal);
    if (
      controller.signal.aborted ||
      this.pendingSend?.controller !== controller
    ) {
      return;
    }
    this.pendingSend = null;
    if (!status?.ready) {
      this.emit();
      return;
    }

    const latestThread = this.threadsById.get(threadId);
    if (!latestThread) {
      this.emit();
      return;
    }

    await this.startTurn({
      text: failed.promptText,
      documentId,
      documentTitle,
      existingThread: latestThread,
      capturedSnapshot,
      capturedContext,
      capturedIgnoredSelectionKey,
      replaceFailedMessageId: failed.persisted ? null : failedMessageId,
    });
  }

  private async startTurn(params: {
    text: string;
    documentId: string;
    documentTitle: string;
    existingThread: ChatThread | null;
    capturedSnapshot: DocumentSnapshot;
    capturedContext: readonly ContextDocEntry[];
    capturedIgnoredSelectionKey: string | null;
    replaceFailedMessageId: string | null;
  }): Promise<void> {
    const { capturedSnapshot } = params;
    const liveMarkdown = capturedSnapshot.markdown;
    const cursorOffset = capturedSnapshot.cursorOffset;
    const rawSelection = capturedSnapshot.selection;
    const currentSelKey = selectionKey(rawSelection);
    const useSelection =
      rawSelection !== null &&
      currentSelKey !== params.capturedIgnoredSelectionKey;
    const activeSelection = useSelection ? rawSelection.text.trim() : null;
    const selectionOffset = useSelection
      ? capturedSnapshot.selectionOffset
      : null;

    let existingThread = params.existingThread;
    if (existingThread && !existingThread.persisted) {
      const pendingCreate = this.creatingThreads.get(existingThread.id);
      if (pendingCreate) {
        const created = await pendingCreate;
        if (created) {
          existingThread = this.threadsById.get(created.id) ?? existingThread;
        }
      }
    }

    const baseMessages = existingThread
      ? params.replaceFailedMessageId
        ? dropFailedTurn(existingThread.messages, params.replaceFailedMessageId)
        : [...existingThread.messages]
      : [];

    const history = baseMessages
      .filter(
        (m): m is WriterMessage | AssistantMessage =>
          m.role === "writer" ||
          (m.role === "assistant" && !m.error && m.text.trim().length > 0),
      )
      .map((m) => ({ role: m.role, text: m.text }));

    const plan: ReadingPlan = buildReadingPlan({
      documentId: params.documentId,
      documentTitle: params.documentTitle,
      markdown: liveMarkdown,
      selection: activeSelection,
      cursorOffset,
      selectionOffset,
      contextDocuments: params.capturedContext,
      history,
    });

    const cachedDraftHash = this.draftHashCache.get(
      `${params.documentId}:${capturedSnapshot.version}`,
    );
    const optimisticRevival =
      existingThread?.lastTurnDraftSnapshotId !== null &&
      existingThread?.lastTurnDraftSnapshotId !== undefined &&
      cachedDraftHash !== undefined &&
      cachedDraftHash !== existingThread.lastTurnDraftSnapshotId;

    const turnId = crypto.randomUUID();
    const nowIso = new Date().toISOString();
    const writerMsg: WriterMessage = {
      id: `writer:${turnId}`,
      turnId,
      role: "writer",
      text: params.text,
      selectionQuote: plan.selection,
      contextTitles: plan.contextDocuments.map((d) => d.title),
    };

    const assistantMsg: AssistantMessage = {
      id: `assistant:${turnId}`,
      turnId,
      role: "assistant",
      text: "",
      readingWords: plan.totalWords,
      streaming: true,
      stopped: false,
      error: null,
      persisted: false,
      promptText: params.text,
      whatItRead: null,
    };

    const appended: ThreadMessage[] = [
      ...baseMessages,
      ...(optimisticRevival
        ? [
            {
              id: `divider:${turnId}`,
              role: "divider" as const,
              text: "Continuing against the current draft",
            },
          ]
        : []),
      writerMsg,
      assistantMsg,
    ];

    let threadId: string;
    let needsCreate = false;
    if (existingThread) {
      threadId = existingThread.id;
      needsCreate = !existingThread.persisted;
      const updatedThread: ChatThread = {
        ...existingThread,
        documentTitle: params.documentTitle,
        lastActivityAt: nowIso,
        unread: false,
        streaming: true,
        turnsLoaded: true,
        messages: appended,
      };
      this.threadsById.set(threadId, updatedThread);
      this.allThreadIds = this.promoteThreadId(this.allThreadIds, threadId);
      if (this.openDocumentId === params.documentId) {
        this.docThreadIds = this.promoteThreadId(this.docThreadIds, threadId);
      }
    } else {
      threadId = crypto.randomUUID();
      needsCreate = true;
      const newThread: ChatThread = {
        id: threadId,
        title: makeThreadTitle(params.text),
        documentId: params.documentId,
        documentTitle: params.documentTitle,
        documentDeleted: false,
        findingId: null,
        pinnedFinding: null,
        unread: false,
        streaming: true,
        lastTurnDocumentSnapshotId: null,
        lastTurnDraftSnapshotId: null,
        turnCount: 0,
        createdAt: nowIso,
        lastActivityAt: nowIso,
        persisted: false,
        turnsLoaded: true,
        messages: appended,
      };
      this.threadsById.set(threadId, newThread);
      this.allThreadIds = this.promoteThreadId(this.allThreadIds, threadId);
      if (this.openDocumentId === params.documentId) {
        this.docThreadIds = this.promoteThreadId(this.docThreadIds, threadId);
      }
      // Only switch activeThreadId if the writer is still on this document's
      // new-chat view; if they switched documents or threads while readiness
      // was checked, let the reply stream into its own thread in the background.
      if (
        this.openDocumentId === params.documentId &&
        this.activeThreadId === null
      ) {
        this.activeThreadId = threadId;
        this.userSelectedNewChat = false;
      }
    }

    if (
      this.openDocumentId === params.documentId &&
      this.ignoredSelectionKey !== null
    ) {
      this.ignoredSelectionKey = null;
      this.bridge.setSelectionIgnored(params.documentId, false);
    }

    const controller = new AbortController();
    this.streaming = {
      threadId,
      turnId,
      messageId: assistantMsg.id,
      started: false,
      stopRequested: false,
      controller,
    };
    this.emit();

    if (needsCreate) {
      const current = this.threadsById.get(threadId);
      if (!current) return;
      try {
        const created = await this.assistant.createThread(
          {
            threadId,
            documentId: params.documentId,
            documentTitle: params.documentTitle,
            title: current.title,
            ...(current.pinnedFinding && isUuid(current.pinnedFinding.findingId)
              ? {
                  findingId: current.pinnedFinding.findingId,
                  pinnedFinding: {
                    findingId: current.pinnedFinding.findingId,
                    agent: current.pinnedFinding.agent,
                    quote: current.pinnedFinding.quote,
                    note: current.pinnedFinding.note,
                    passages: current.pinnedFinding.passages
                      ? [...current.pinnedFinding.passages]
                      : [],
                  },
                }
              : {}),
          },
          controller.signal,
        );
        if (this.disposed) return;
        const afterCreate = this.threadsById.get(threadId);
        if (!afterCreate) return;
        this.threadsById.set(threadId, {
          ...afterCreate,
          title: created.title,
          createdAt: created.createdAt,
          persisted: true,
        });
      } catch {
        if (this.streaming?.messageId !== assistantMsg.id) return;
        this.streaming = null;
        this.setThreadStreaming(threadId, false);
        this.updateAssistantMessage(threadId, assistantMsg.id, (msg) => ({
          ...msg,
          streaming: false,
          error:
            "Could not save this conversation. Check the service and retry.",
        }));
        return;
      }
      if (
        this.streaming?.messageId !== assistantMsg.id ||
        this.streaming.stopRequested
      ) {
        if (this.streaming?.messageId === assistantMsg.id) {
          this.streaming = null;
          this.setThreadStreaming(threadId, false);
          this.emit();
        }
        return;
      }
    }

    const currentThread = this.threadsById.get(threadId);
    const initiator =
      currentThread?.pinnedFinding && currentThread.turnCount === 0
        ? "findingHandoff"
        : "writer";

    const turnRequest: CreateThreadTurnRequest = {
      turnId,
      message: params.text,
      initiator,
      document: {
        title: params.documentTitle,
        content: liveMarkdown,
        cursorOffset: selectionOffset ?? cursorOffset,
      },
      ...(plan.selection ? { selection: { text: plan.selection } } : {}),
      contextDocuments: plan.contextDocuments.map((doc) => ({
        documentId: doc.documentId,
        title: doc.title,
        content: doc.markdown,
      })),
    };

    void this.assistant.streamThreadTurn(
      threadId,
      turnRequest,
      {
        onStarted: (started) => {
          if (this.streaming?.messageId !== assistantMsg.id) return;
          this.streaming.started = true;
          this.reconcileRevivalDivider(
            threadId,
            turnId,
            started.continuedAgainstCurrentDraft,
          );
          if (this.streaming.stopRequested) {
            void this.requestServerStop(threadId, assistantMsg.id);
          }
        },
        onDelta: (delta) => {
          if (this.streaming?.messageId !== assistantMsg.id) return;
          if (this.streaming.stopRequested) return;
          this.updateAssistantMessage(threadId, assistantMsg.id, (msg) => ({
            ...msg,
            text: msg.text + delta.text,
          }));
        },
        onAbDelta: (delta) => {
          if (this.streaming?.messageId !== assistantMsg.id) return;
          if (this.streaming.stopRequested) return;
          this.updateAssistantMessage(threadId, assistantMsg.id, (msg) => {
            const prev: AbMessageState = msg.abComparison ?? {
              comparisonId: null,
              replyA: "",
              replyB: "",
              activeSlot: delta.slot,
              ready: false,
              submittingChoice: null,
              choiceError: null,
            };
            return {
              ...msg,
              abComparison: {
                ...prev,
                activeSlot: delta.slot,
                replyA:
                  delta.slot === "a" ? prev.replyA + delta.text : prev.replyA,
                replyB:
                  delta.slot === "b" ? prev.replyB + delta.text : prev.replyB,
              },
            };
          });
        },
        onAbReady: (comparison) => {
          if (this.streaming?.messageId !== assistantMsg.id) return;
          this.streaming = null;
          this.updateAssistantMessage(threadId, assistantMsg.id, (msg) => ({
            ...msg,
            streaming: true,
            persisted: true,
            abComparison: {
              comparisonId: comparison.comparisonId,
              replyA: comparison.replyA,
              replyB: comparison.replyB,
              activeSlot: null,
              ready: true,
              submittingChoice: null,
              choiceError: null,
            },
          }));
          this.announcement = {
            id: this.nextAnnouncementId++,
            text: "Two blind replies are ready. Choose Option A, Option B, or Tie.",
          };
          this.emit();
        },
        onDone: (done) => {
          if (this.streaming?.messageId !== assistantMsg.id) return;
          this.streaming = null;
          this.applyCompletedTurn(threadId, assistantMsg.id, done);
        },
        onError: (err) => {
          if (this.streaming?.messageId !== assistantMsg.id) return;
          const wasStarted = this.streaming.started;
          this.streaming = null;
          if (err.problem?.code === "unavailable") {
            void this.checkReadiness();
          }
          this.setThreadStreaming(threadId, false);
          this.updateAssistantMessage(threadId, assistantMsg.id, (msg) => ({
            ...msg,
            streaming: false,
            persisted: wasStarted,
            error: err.message,
            abComparison: null,
          }));
        },
        onInterrupted: () => {
          if (this.streaming?.messageId !== assistantMsg.id) return;
          this.streaming = null;
          this.emit();
          void this.resyncThread(threadId);
        },
      },
      controller.signal,
    );
  }

  private reconcileRevivalDivider(
    threadId: string,
    turnId: string,
    shouldShow: boolean,
  ): void {
    const thread = this.threadsById.get(threadId);
    if (!thread) return;
    const dividerId = `divider:${turnId}`;
    const hasDivider = thread.messages.some((m) => m.id === dividerId);
    if (shouldShow === hasDivider) return;
    let nextMessages: ThreadMessage[];
    if (shouldShow) {
      const writerIdx = thread.messages.findIndex(
        (m) => m.id === `writer:${turnId}`,
      );
      if (writerIdx === -1) return;
      nextMessages = [
        ...thread.messages.slice(0, writerIdx),
        {
          id: dividerId,
          role: "divider",
          text: "Continuing against the current draft",
        },
        ...thread.messages.slice(writerIdx),
      ];
    } else {
      nextMessages = thread.messages.filter((m) => m.id !== dividerId);
    }
    this.threadsById.set(threadId, { ...thread, messages: nextMessages });
    this.emit();
  }

  async submitAbChoice(
    threadId: string,
    turnId: string,
    choice: AbChoice,
  ): Promise<void> {
    if (!this.assistant.submitTurnChoice) return;
    const messageId = `assistant:${turnId}`;
    this.updateAssistantMessage(threadId, messageId, (msg) =>
      msg.abComparison
        ? {
            ...msg,
            abComparison: {
              ...msg.abComparison,
              submittingChoice: choice,
              choiceError: null,
            },
          }
        : msg,
    );
    try {
      const result = await this.assistant.submitTurnChoice(
        threadId,
        turnId,
        choice,
      );
      if (this.disposed) return;
      this.abTrialActive = result.trialActive;
      this.applyCompletedTurn(threadId, messageId, {
        turn: result.turn,
        unread: false,
      });
      const choiceLabel =
        choice === "a" ? "Option A" : choice === "b" ? "Option B" : "Tie";
      this.announcement = {
        id: this.nextAnnouncementId++,
        text: result.trialCompleted
          ? `Recorded ${choiceLabel}. Chat A/B trial complete.`
          : `Recorded ${choiceLabel}.`,
      };
      this.emit();
    } catch {
      if (this.disposed) return;
      this.updateAssistantMessage(threadId, messageId, (msg) =>
        msg.abComparison
          ? {
              ...msg,
              abComparison: {
                ...msg.abComparison,
                submittingChoice: null,
                choiceError:
                  "Could not save your choice. Check the service and try again.",
              },
            }
          : msg,
      );
    }
  }

  private applyCompletedTurn(
    threadId: string,
    messageId: string,
    done: TurnDoneEvent,
  ): void {
    const thread = this.threadsById.get(threadId);
    if (!thread) return;
    const turn = done.turn;
    const unseen =
      !this.assistantOpen ||
      !this.chatTabVisible ||
      this.view !== "thread" ||
      this.activeThreadId !== threadId;
    const nextUnread =
      turn.status === "completed" ? (unseen ? done.unread : false) : false;

    const docSnapshotId = primaryDocumentSnapshotId(turn);
    const messages = thread.messages.map((m) =>
      m.role === "assistant" && m.id === messageId
        ? {
            ...m,
            text: turn.assistantReply,
            readingWords: turn.whatItRead.totalWords,
            streaming: false,
            stopped: turn.status === "stopped",
            error:
              turn.status === "failed"
                ? errorMessageForCode(turn.errorCode)
                : null,
            persisted: true,
            whatItRead: turn.whatItRead,
            abComparison: null,
          }
        : m,
    );

    const updated: ChatThread = {
      ...thread,
      unread: nextUnread,
      streaming: false,
      lastTurnDocumentSnapshotId: docSnapshotId,
      lastTurnDraftSnapshotId: turn.draftSnapshotId,
      turnCount: Math.max(thread.turnCount, turn.sequence),
      lastActivityAt: turn.completedAt ?? turn.createdAt,
      persisted: true,
      turnsLoaded: true,
      messages,
    };
    this.threadsById.set(threadId, updated);
    this.allThreadIds = this.promoteThreadId(this.allThreadIds, threadId);
    if (this.openDocumentId === updated.documentId) {
      this.docThreadIds = this.promoteThreadId(this.docThreadIds, threadId);
    }

    if (turn.status === "completed") {
      if (this.openDocumentId === updated.documentId) {
        const snap = this.bridge.readSnapshot(updated.documentId);
        if (snap) {
          const nextTracker = extractSuggestionTracker(
            threadId,
            turn.id,
            updated.documentId,
            turn.assistantReply,
            snap.markdown,
            turn.selection?.text ?? null,
          );
          if (
            nextTracker !== null ||
            this.trackedSuggestion?.threadId === threadId
          ) {
            void this.flushDiscardedSuggestion();
            this.trackedSuggestion = nextTracker;
          }
        }
      }
      this.announcement = {
        id: this.nextAnnouncementId++,
        text: `Pair writer finished replying in ${updated.title}.`,
      };
      if (!unseen && done.unread) {
        void this.assistant.replaceThreadRead(threadId, true).catch(() => {});
      }
    }
    this.emit();
  }

  private setThreadStreaming(threadId: string, streaming: boolean): void {
    const thread = this.threadsById.get(threadId);
    if (!thread || thread.streaming === streaming) return;
    this.threadsById.set(threadId, { ...thread, streaming });
  }

  private async markThreadRead(threadId: string): Promise<void> {
    const thread = this.threadsById.get(threadId);
    if (!thread || !thread.unread) return;
    this.threadsById.set(threadId, { ...thread, unread: false });
    this.emit();
    if (!thread.persisted) return;
    try {
      const updated = await this.assistant.replaceThreadRead(threadId, true);
      if (this.disposed) return;
      const current = this.threadsById.get(threadId);
      if (current) {
        this.threadsById.set(threadId, { ...current, unread: updated.unread });
        this.emit();
      }
    } catch {
      // Leave unread cleared locally for this session; next reload reconciles.
    }
  }

  private updateAssistantMessage(
    threadId: string,
    messageId: string,
    updater: (msg: AssistantMessage) => AssistantMessage,
  ): void {
    const thread = this.threadsById.get(threadId);
    if (!thread) return;
    const messages = thread.messages.map((m) =>
      m.role === "assistant" && m.id === messageId ? updater(m) : m,
    );
    this.threadsById.set(threadId, { ...thread, messages });
    this.emit();
  }
}

function dropFailedTurn(
  messages: readonly ThreadMessage[],
  failedMessageId: string,
): ThreadMessage[] {
  const index = messages.findIndex((m) => m.id === failedMessageId);
  if (index === -1) return [...messages];
  const prev = messages[index - 1];
  let start = prev?.role === "writer" ? index - 1 : index;
  if (start > 0 && messages[start - 1]?.role === "divider") {
    start -= 1;
  }
  return [...messages.slice(0, start), ...messages.slice(index + 1)];
}

export { READING_LIMIT_WORDS };
