import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  BackgroundAgent,
  CreateDocumentReviewRequest,
  Finding,
  PairWriterStatus,
  PowerPolicyStatus,
  ReviewFindingEvent,
} from "../api/client";
import { createAssistantRuntime } from "./assistantRuntime";
import type {
  Assistant,
  DocumentReviewStreamHandlers,
  PairWriterEventHandlers,
} from "./conversation";
import {
  EditorBridge,
  type EditorHandle,
  type FindingDecorationRange,
  type PassageDescriptor,
} from "./editorBridge";
import {
  applyDensityCaps,
  DEFAULT_POWER_STATUS,
  FindingsStore,
  MAX_FINDINGS_PER_DOCUMENT,
  MAX_FINDINGS_PER_SCENE,
  type FindingsAssistant,
  type TrackedFinding,
} from "./findings";
import { sha256FallbackHex } from "./reading";

const utf8 = new TextEncoder();
const hashText = (text: string) => sha256FallbackHex(utf8.encode(text.trim()));

const DOC_ID = "11111111-1111-4111-8111-111111111111";
const SNAP_ID = "a".repeat(64);

function makePassage(
  passageId: string,
  index: number,
  text: string,
  sceneIndex = 0,
  blockKind: PassageDescriptor["blockKind"] = "paragraph",
): PassageDescriptor & { contentHash: string } {
  return {
    passageId,
    index,
    sceneIndex,
    blockKind,
    text,
    contentHash: hashText(text),
  };
}

function makeTracked(
  id: string,
  sceneIndex: number,
  from: number,
  to: number,
  confidence: number,
  status: "active" | "changed" = "active",
): TrackedFinding {
  return {
    findingId: id,
    documentId: DOC_ID,
    passageId: `p-${sceneIndex}`,
    blockKind: "paragraph",
    contentHash: hashText(`quote-${id}`),
    sceneIndex,
    agent: "weakProse",
    agentLabel: "Weak prose",
    category: "prose",
    confidence,
    note: "Note",
    quote: `quote-${id}`,
    passages: [
      {
        documentId: DOC_ID,
        contentHash: hashText(`quote-${id}`),
        blockKind: "paragraph",
        quote: `quote-${id}`,
        snapshotId: SNAP_ID,
      },
    ],
    style: "prose",
    status,
    from,
    to,
    whatItRead: {
      sources: [],
      reason: "Pause review by Weak prose on 1 changed paragraph",
      trigger: "typingPause",
      model: "scripted-pair-writer",
      promptVersion: "scripted-rules-v1",
      totalWords: 10,
      droppedHistoryTurns: 0,
      locality: "local",
      provider: "scripted",
      sku: null,
    },
  };
}

function makeReviewEvent(
  passage: PassageDescriptor & { contentHash: string },
  quote: string,
  id = "f0000000-0000-4000-8000-000000000001",
  agent: BackgroundAgent = "weakProse",
): ReviewFindingEvent {
  const start = passage.text.indexOf(quote);
  const finding: Finding = {
    id,
    documentId: DOC_ID,
    agent,
    agentLabel: agent === "openQuestions" ? "Open questions" : "Weak prose",
    category: agent === "openQuestions" ? "questions" : "prose",
    confidence: 0.85,
    note: `Check “${quote}”.`,
    passages: [
      {
        documentId: DOC_ID,
        contentHash: passage.contentHash,
        blockKind: passage.blockKind,
        quote,
        snapshotId: SNAP_ID,
      },
    ],
    whatItRead: {
      sources: [
        {
          kind: "document",
          documentId: DOC_ID,
          title: "Chapter 1",
          scope: "whole",
          snapshotId: SNAP_ID,
          artifactKind: null,
          wordCount: 160,
          label: "Chapter 1 · 1 changed paragraph · 160 words",
        },
      ],
      reason: "Pause review by Weak prose on 1 changed paragraph",
      trigger: "typingPause",
      model: "scripted-pair-writer",
      promptVersion: "scripted-rules-v1",
      totalWords: 160,
      droppedHistoryTurns: 0,
      locality: "local",
      provider: "scripted",
      sku: null,
    },
    createdAt: "2026-12-01T10:00:00Z",
  };
  return {
    finding,
    anchor: {
      documentId: DOC_ID,
      passageId: passage.passageId,
      blockKind: passage.blockKind,
      contentHash: passage.contentHash,
      startOffset: start,
      endOffset: start + quote.length,
      quote,
      snapshotId: SNAP_ID,
    },
  };
}

function createFakeEditor(
  bridge: EditorBridge,
  passages: Map<string, PassageDescriptor>,
) {
  const syncedDecorations: Array<{
    ranges: readonly FindingDecorationRange[];
    selected: string | null;
  }> = [];
  const handle: EditorHandle = {
    documentId: DOC_ID,
    readSnapshot: () => {
      const md = [...passages.values()].map((p) => p.text).join("\n\n");
      return {
        documentId: DOC_ID,
        markdown: md,
        plainText: md,
        wordCount: md.trim().split(/\s+/).filter(Boolean).length,
        cursorOffset: 0,
        selectionOffset: null,
        selection: null,
        version: "r1:1",
      };
    },
    hasExactQuote: (quote) =>
      [...passages.values()].some((p) => p.text.includes(quote)),
    highlightQuote: () => true,
    setSelectionIgnored: () => {},
    readPassages: (ids) =>
      ids === undefined
        ? [...passages.values()]
        : [...ids]
            .map((id) => passages.get(id))
            .filter((p): p is PassageDescriptor => p !== undefined),
    resolveAnchor: (anchor) => {
      const p = passages.get(anchor.passageId);
      if (!p) return null;
      if (p.text.slice(anchor.startOffset, anchor.endOffset) !== anchor.quote) {
        return null;
      }
      const base = p.index * 100 + 1;
      return {
        from: base + anchor.startOffset,
        to: base + anchor.endOffset,
        sceneIndex: p.sceneIndex,
      };
    },
    syncFindingDecorations: (ranges, selected) => {
      syncedDecorations.push({ ranges, selected });
    },
    focusFindingRange: () => true,
  };
  const unregister = bridge.register(handle);
  return { syncedDecorations, unregister };
}

function makeFindingsAssistant(
  overrides: Partial<FindingsAssistant> = {},
): FindingsAssistant {
  return {
    streamDocumentReview: vi.fn<FindingsAssistant["streamDocumentReview"]>(
      async (_docId, _req, handlers) => {
        handlers.onDone({ status: "completed", findingsCount: 0 });
      },
    ),
    listDocumentFindings: vi
      .fn<FindingsAssistant["listDocumentFindings"]>()
      .mockResolvedValue({ items: [], readerReaction: null }),
    deleteFinding: vi
      .fn<FindingsAssistant["deleteFinding"]>()
      .mockResolvedValue(undefined),
    createDocumentDismissal: vi
      .fn<FindingsAssistant["createDocumentDismissal"]>()
      .mockImplementation(async (documentId, req) => ({
        id: req.dismissalId,
        documentId,
        agent: req.agent,
        quote: req.quote,
        quoteSha256: hashText(req.quote),
        dismissedAt: "2026-12-01T10:00:00Z",
      })),
    replacePairWriterPause: vi
      .fn<FindingsAssistant["replacePairWriterPause"]>()
      .mockImplementation(async (req) => ({
        paused: req.paused,
        resumeAnyway: req.resumeAnyway ?? false,
        power: {
          ...DEFAULT_POWER_STATUS,
          backgroundAllowed: !req.paused,
        },
      })),
    ...overrides,
  };
}

function makeStatus(
  overrides: Partial<PairWriterStatus> = {},
): PairWriterStatus {
  const mode = {
    ready: true,
    model: "scripted-pair-writer",
    locality: "local" as const,
    provider: "scripted",
    sku: null,
    issue: null,
    detail: null,
  };
  return {
    ready: true,
    provider: "scripted",
    model: "scripted-pair-writer",
    issue: null,
    detail: null,
    modes: { conversation: mode, pauseReview: mode, review: mode },
    runtimes: {
      ollama: { status: "ready", ready: true, issue: null, detail: null },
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
    power: DEFAULT_POWER_STATUS,
    ...overrides,
  };
}

describe("applyDensityCaps", () => {
  it("enforces max 3 per scene, max 6 per document, and non-overlapping spans", () => {
    const candidates = [
      // Scene 0: 4 non-overlapping + 1 overlapping.
      makeTracked("a", 0, 1, 10, 0.9),
      makeTracked("overlap", 0, 5, 15, 0.89),
      makeTracked("b", 0, 20, 30, 0.88),
      makeTracked("c", 0, 40, 50, 0.87),
      makeTracked("d", 0, 60, 70, 0.86),
      // Scene 1: 3 items.
      makeTracked("e", 1, 100, 110, 0.85),
      makeTracked("f", 1, 120, 130, 0.84),
      makeTracked("g", 1, 140, 150, 0.83),
      // Scene 2: 2 items (exceeds chapter cap of 6).
      makeTracked("h", 2, 200, 210, 0.82),
      makeTracked("changed", 0, 75, 85, 0.5, "changed"),
    ];

    const kept = applyDensityCaps(candidates);
    const active = kept.filter((f) => f.status === "active");
    expect(active).toHaveLength(MAX_FINDINGS_PER_DOCUMENT);
    expect(active.filter((f) => f.sceneIndex === 0)).toHaveLength(
      MAX_FINDINGS_PER_SCENE,
    );
    expect(active.some((f) => f.findingId === "overlap")).toBe(false);
    expect(active.some((f) => f.findingId === "d")).toBe(false);
    expect(active.some((f) => f.findingId === "h")).toBe(false);
    expect(kept.some((f) => f.findingId === "changed")).toBe(true);
  });
});

describe("FindingsStore", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("never starts a review during continuous typing and streams findings with blockKind and documentId on pause", async () => {
    const bridge = new EditorBridge();
    const p1 = makePassage("p-1", 0, "The harbor felt very dark tonight.");
    const passages = new Map<string, PassageDescriptor>([["p-1", p1]]);
    createFakeEditor(bridge, passages);

    const streamMock = vi.fn<FindingsAssistant["streamDocumentReview"]>(
      async (_docId, _req, handlers) => {
        handlers.onFinding(makeReviewEvent(p1, "very dark"));
        handlers.onDone({ status: "completed", findingsCount: 1 });
      },
    );
    const assistant = makeFindingsAssistant({
      streamDocumentReview: streamMock,
    });

    const store = new FindingsStore(assistant, bridge, { pauseWindowMs: 2600 });
    store.setOpenDocument(DOC_ID, "Chapter 1");

    // Continuous typing every 1000 ms for 4 seconds starts no review.
    for (let i = 0; i < 4; i += 1) {
      bridge.reportTransaction({
        documentId: DOC_ID,
        editedPassageIds: ["p-1"],
        findingUpdates: [],
      });
      await vi.advanceTimersByTimeAsync(1_000);
      expect(streamMock).not.toHaveBeenCalled();
    }

    // Pausing past 2600 ms starts one SSE review with blockKind + activePassageHashes.
    await vi.advanceTimersByTimeAsync(1_700);
    expect(streamMock).toHaveBeenCalledTimes(1);
    const req = streamMock.mock.calls[0]?.[1];
    expect(req?.passages?.[0]?.blockKind).toBe("paragraph");
    expect(req?.activePassageHashes).toEqual([p1.contentHash]);
    expect(store.getSnapshot().activeCount).toBe(1);
    expect(store.getSnapshot().findings[0]?.documentId).toBe(DOC_ID);
    expect(store.getSnapshot().findings[0]?.blockKind).toBe("paragraph");
    store.dispose();
  });

  it("holds underlines while typing elsewhere and cancels only when editing the reviewed passage", async () => {
    const bridge = new EditorBridge();
    const p1 = makePassage("p-1", 0, "The harbor felt very dark tonight.");
    const p2 = makePassage("p-2", 1, "Cold rain ticked on the dock.");
    const passages = new Map<string, PassageDescriptor>([
      ["p-1", p1],
      ["p-2", p2],
    ]);
    const { syncedDecorations } = createFakeEditor(bridge, passages);

    const pending: Array<{
      req: CreateDocumentReviewRequest;
      handlers: DocumentReviewStreamHandlers;
      signal: AbortSignal;
    }> = [];

    const assistant = makeFindingsAssistant({
      streamDocumentReview: (_docId, req, handlers, signal) =>
        new Promise<void>((resolve) => {
          pending.push({ req, handlers, signal });
          signal.addEventListener("abort", () => resolve(), { once: true });
        }),
    });

    const store = new FindingsStore(assistant, bridge, { pauseWindowMs: 2600 });
    store.setOpenDocument(DOC_ID, "Chapter 1");
    await Promise.resolve();
    syncedDecorations.length = 0;

    // 1. Edit p-1 and pause -> review #1 starts for p-1.
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1"],
      findingUpdates: [],
    });
    await vi.advanceTimersByTimeAsync(2_600);
    expect(pending).toHaveLength(1);
    expect(pending[0]?.signal.aborted).toBe(false);

    // 2. Type in p-2 while review #1 is in flight -> NOT cancelled.
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-2"],
      findingUpdates: [],
    });
    expect(pending[0]?.signal.aborted).toBe(false);

    // 3. Review #1 streams finding + done while typing in p-2 -> underlines are HELD.
    pending[0]?.handlers.onFinding(makeReviewEvent(p1, "very dark"));
    pending[0]?.handlers.onDone({ status: "completed", findingsCount: 1 });
    expect(store.getSnapshot().activeCount).toBe(0);
    expect(syncedDecorations).toHaveLength(0);

    // 4. Next pause flushes held underlines for p-1 and starts review #2 for p-2.
    await vi.advanceTimersByTimeAsync(2_600);
    expect(store.getSnapshot().activeCount).toBe(1);
    expect(syncedDecorations.length).toBeGreaterThan(0);
    expect(pending).toHaveLength(2);
    expect(pending[1]?.req.passages?.map((p) => p.passageId)).toEqual(["p-2"]);

    // 5. Typing inside p-2 while review #2 is in flight CANCELS review #2!
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-2"],
      findingUpdates: [],
    });
    expect(pending[1]?.signal.aborted).toBe(true);
    store.dispose();
  });

  it("handles done status preempted and paused cleanly, keeping streamed findings and unreviewed passages dirty", async () => {
    const bridge = new EditorBridge();
    const p1 = makePassage("p-1", 0, "The harbor felt very dark tonight.");
    const p2 = makePassage("p-2", 1, "She never told anyone about the key.");
    const passages = new Map<string, PassageDescriptor>([
      ["p-1", p1],
      ["p-2", p2],
    ]);
    createFakeEditor(bridge, passages);

    let call = 0;
    const streamMock = vi.fn<FindingsAssistant["streamDocumentReview"]>(
      async (_docId, _req, handlers) => {
        call += 1;
        if (call === 1) {
          handlers.onFinding(
            makeReviewEvent(p1, "very dark", "f-1", "weakProse"),
          );
          handlers.onDone({ status: "preempted", findingsCount: 1 });
        } else if (call === 2) {
          handlers.onDone({ status: "paused", findingsCount: 0 });
        } else {
          handlers.onFinding(
            makeReviewEvent(p1, "very dark", "f-1", "weakProse"),
          );
          handlers.onFinding(
            makeReviewEvent(p2, "never told anyone", "f-2", "openQuestions"),
          );
          handlers.onDone({ status: "completed", findingsCount: 2 });
        }
      },
    );
    const assistant = makeFindingsAssistant({
      streamDocumentReview: streamMock,
    });

    const store = new FindingsStore(assistant, bridge, { pauseWindowMs: 2600 });
    store.setOpenDocument(DOC_ID, "Chapter 1");

    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1", "p-2"],
      findingUpdates: [],
    });
    await vi.advanceTimersByTimeAsync(2_600);

    // Preempted kept the already-streamed finding from p-1 and kept passages dirty.
    expect(store.getSnapshot().activeCount).toBe(1);
    expect(store.getSnapshot().reviewStatus).toBe("waiting");

    // Next chat-finish / resume triggers another pass; paused status leaves passages dirty cleanly.
    store.setChatBusy(true);
    store.setChatBusy(false);
    await vi.advanceTimersByTimeAsync(2_600);
    expect(streamMock).toHaveBeenCalledTimes(2);
    expect(store.getSnapshot().activeCount).toBe(1);

    // Final pass completes and delivers both findings.
    store.setChatBusy(true);
    store.setChatBusy(false);
    await vi.advanceTimersByTimeAsync(2_600);
    expect(streamMock).toHaveBeenCalledTimes(3);
    expect(store.getSnapshot().activeCount).toBe(2);
    store.dispose();
  });

  it("restores persisted findings on open, prefers matching contentHash for repeated quotes, and deletes orphaned findings", async () => {
    const bridge = new EditorBridge();
    const p1 = makePassage("p-1", 0, "The harbor felt very dark at dusk.");
    const p2 = makePassage("p-2", 1, "Later the alley felt very dark too.");
    const passages = new Map<string, PassageDescriptor>([
      ["p-1", p1],
      ["p-2", p2],
    ]);
    createFakeEditor(bridge, passages);

    const repeatedFinding: Finding = {
      ...makeReviewEvent(p2, "very dark", "f-repeat").finding,
    };
    const orphanedFinding: Finding = {
      ...makeReviewEvent(
        makePassage("p-gone", 2, "This sentence was edited outside Writer."),
        "edited outside Writer",
        "f-orphan",
      ).finding,
    };

    const deleteMock = vi
      .fn<FindingsAssistant["deleteFinding"]>()
      .mockResolvedValue(undefined);
    const streamMock = vi.fn<FindingsAssistant["streamDocumentReview"]>();
    const assistant = makeFindingsAssistant({
      listDocumentFindings: vi
        .fn<FindingsAssistant["listDocumentFindings"]>()
        .mockResolvedValue({
          items: [repeatedFinding, orphanedFinding],
          readerReaction: null,
        }),
      deleteFinding: deleteMock,
      streamDocumentReview: streamMock,
    });

    const store = new FindingsStore(assistant, bridge, { pauseWindowMs: 2600 });
    store.setOpenDocument(DOC_ID, "Chapter 1");
    await Promise.resolve();
    await Promise.resolve();

    // Restored with zero review model calls; repeated quote attached to p-2 by contentHash!
    expect(streamMock).not.toHaveBeenCalled();
    expect(store.getSnapshot().findings).toHaveLength(1);
    expect(store.getSnapshot().findings[0]?.findingId).toBe("f-repeat");
    expect(store.getSnapshot().findings[0]?.passageId).toBe("p-2");
    // Orphaned finding whose quote vanished outside Writer was dropped and deleted on the service.
    expect(deleteMock).toHaveBeenCalledWith("f-orphan");

    // Deleting the passage in the editor also calls DELETE /api/v1/findings/{findingId}.
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-2"],
      findingUpdates: [{ findingId: "f-repeat", status: "deleted" }],
    });
    expect(deleteMock).toHaveBeenCalledWith("f-repeat");
    expect(store.getSnapshot().findings).toHaveLength(0);
    store.dispose();
  });

  it("persists Pause and dismissals, honors battery cadence, and sends zero reviews on low-battery auto-pause until Resume anyway", async () => {
    const bridge = new EditorBridge();
    const p1 = makePassage("p-1", 0, "The harbor felt very dark tonight.");
    const passages = new Map<string, PassageDescriptor>([["p-1", p1]]);
    createFakeEditor(bridge, passages);

    const streamMock = vi.fn<FindingsAssistant["streamDocumentReview"]>(
      async (_docId, _req, handlers) => {
        handlers.onFinding(makeReviewEvent(p1, "very dark", "f-1"));
        handlers.onDone({ status: "completed", findingsCount: 1 });
      },
    );
    const dismissMock = vi
      .fn<FindingsAssistant["createDocumentDismissal"]>()
      .mockImplementation(async (docId, req) => ({
        id: req.dismissalId,
        documentId: docId,
        agent: req.agent,
        quote: req.quote,
        quoteSha256: hashText(req.quote),
        dismissedAt: "2026-12-01T10:00:00Z",
      }));
    const pauseMock = vi
      .fn<FindingsAssistant["replacePairWriterPause"]>()
      .mockImplementation(async (req) => ({
        paused: req.paused,
        resumeAnyway: req.resumeAnyway ?? false,
        power: {
          source: "battery",
          batteryPercent: 15,
          lowPowerMode: false,
          policy: "lowBatteryAutoPaused",
          pauseWindowMs: 12_000,
          backgroundAllowed: !req.paused && (req.resumeAnyway ?? false),
          chapterSettledDeferred: true,
          dutyCycleLimited: false,
        },
      }));

    const assistant = makeFindingsAssistant({
      streamDocumentReview: streamMock,
      createDocumentDismissal: dismissMock,
      replacePairWriterPause: pauseMock,
    });

    const lowBatteryPower: PowerPolicyStatus = {
      source: "battery",
      batteryPercent: 15,
      lowPowerMode: false,
      policy: "lowBatteryAutoPaused",
      pauseWindowMs: 12_000,
      backgroundAllowed: false,
      chapterSettledDeferred: true,
      dutyCycleLimited: false,
    };

    const store = new FindingsStore(assistant, bridge);
    store.applyPairWriterStatus(makeStatus({ power: lowBatteryPower }));
    store.setOpenDocument(DOC_ID, "Chapter 1");

    expect(store.getSnapshot().autoPausedLowBattery).toBe(true);
    expect(store.getSnapshot().reviewStatus).toBe("autoPausedLowBattery");

    // Typing while auto-paused on low battery sends ZERO review requests.
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1"],
      findingUpdates: [],
    });
    await vi.advanceTimersByTimeAsync(20_000);
    expect(streamMock).not.toHaveBeenCalled();

    // Clicking Resume anyway persists resumeAnyway=true and uses battery cadence (12 s).
    store.resumeOnLowBattery();
    expect(pauseMock).toHaveBeenCalledWith({
      paused: false,
      resumeAnyway: true,
    });
    await vi.advanceTimersByTimeAsync(5_000);
    expect(streamMock).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(7_500);
    expect(streamMock).toHaveBeenCalledTimes(1);
    expect(store.getSnapshot().activeCount).toBe(1);

    // Dismissing calls POST /api/v1/documents/{documentId}/dismissals.
    store.dismissFinding("f-1");
    expect(dismissMock).toHaveBeenCalledWith(
      DOC_ID,
      expect.objectContaining({ agent: "weakProse", quote: "very dark" }),
    );
    expect(store.getSnapshot().activeCount).toBe(0);

    // Pausing calls PUT /api/v1/pair-writer/pause.
    store.setPaused(true);
    expect(pauseMock).toHaveBeenLastCalledWith({
      paused: true,
      resumeAnyway: false,
    });
    store.dispose();
  });

  it("resyncs status and findings when the workspace SSE event stream reconnects", async () => {
    const bridge = new EditorBridge();
    const p1 = makePassage("p-1", 0, "The harbor felt very dark tonight.");
    const passages = new Map<string, PassageDescriptor>([["p-1", p1]]);
    createFakeEditor(bridge, passages);

    let eventConnections = 0;
    const streamState: {
      closeFirst: (() => void) | null;
      handlers: PairWriterEventHandlers | null;
    } = { closeFirst: null, handlers: null };

    const listFindingsMock = vi
      .fn<Assistant["listDocumentFindings"]>()
      .mockResolvedValue({ items: [], readerReaction: null });
    const checkReadinessMock = vi
      .fn<Assistant["checkReadiness"]>()
      .mockResolvedValue(makeStatus());

    const fullAssistant: Assistant = {
      checkReadiness: checkReadinessMock,
      listThreads: vi
        .fn<Assistant["listThreads"]>()
        .mockResolvedValue({ items: [], nextCursor: null }),
      createThread: vi.fn<Assistant["createThread"]>(),
      getThread: vi.fn<Assistant["getThread"]>(),
      listThreadTurns: vi
        .fn<Assistant["listThreadTurns"]>()
        .mockResolvedValue({ items: [], nextCursor: null }),
      streamThreadTurn: vi.fn<Assistant["streamThreadTurn"]>(),
      stopThreadStream: vi.fn<Assistant["stopThreadStream"]>(),
      replaceThreadRead: vi.fn<Assistant["replaceThreadRead"]>(),
      exportThread: vi.fn<Assistant["exportThread"]>(),
      deleteThread: vi.fn<Assistant["deleteThread"]>(),
      getSnapshot: vi.fn<Assistant["getSnapshot"]>(),
      ...makeFindingsAssistant({ listDocumentFindings: listFindingsMock }),
      subscribePairWriterEvents: vi.fn<Assistant["subscribePairWriterEvents"]>(
        (handlers, signal) => {
          eventConnections += 1;
          streamState.handlers = handlers;
          return new Promise<void>((resolve) => {
            if (eventConnections === 1) {
              streamState.closeFirst = () => resolve();
            }
            signal.addEventListener("abort", () => resolve(), { once: true });
          });
        },
      ),
    };

    const runtime = createAssistantRuntime(bridge, fullAssistant);
    runtime.findings.setOpenDocument(DOC_ID, "Chapter 1");
    await Promise.resolve();
    await Promise.resolve();

    expect(eventConnections).toBe(1);
    expect(checkReadinessMock).toHaveBeenCalledTimes(1);

    // Pause event pushed over SSE updates FindingsStore immediately.
    streamState.handlers?.onPauseChanged?.({
      paused: true,
      resumeAnyway: false,
    });
    expect(runtime.findings.getSnapshot().paused).toBe(true);

    // Disconnect SSE stream -> reconnects after 1 s backoff and resyncs REST endpoints.
    listFindingsMock.mockResolvedValueOnce({
      items: [makeReviewEvent(p1, "very dark", "f-resync").finding],
      readerReaction: null,
    });
    streamState.closeFirst?.();
    await vi.advanceTimersByTimeAsync(1_100);
    await Promise.resolve();
    await Promise.resolve();

    expect(eventConnections).toBe(2);
    expect(checkReadinessMock).toHaveBeenCalledTimes(2);
    expect(runtime.findings.getSnapshot().activeCount).toBe(1);
    expect(runtime.findings.getSnapshot().findings[0]?.findingId).toBe(
      "f-resync",
    );
    runtime.dispose();
  });

  it("caches EditorBridge.hasExactQuote until a transaction or version change", () => {
    const passages = new Map<string, PassageDescriptor>([
      ["p-1", makePassage("p-1", 0, "The harbor felt calm.")],
    ]);
    const bridge = new EditorBridge();
    createFakeEditor(bridge, passages);
    const handle = bridge.activeHandle;
    if (!handle) throw new Error("expected active editor handle");
    const hasExactQuote = vi.spyOn(handle, "hasExactQuote");

    expect(bridge.hasExactQuote(DOC_ID, "harbor felt")).toBe(true);
    expect(bridge.hasExactQuote(DOC_ID, "harbor felt")).toBe(true);
    expect(hasExactQuote).toHaveBeenCalledTimes(1);

    passages.set("p-1", makePassage("p-1", 0, "The quay felt calm."));
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1"],
      findingUpdates: [],
    });

    expect(bridge.hasExactQuote(DOC_ID, "harbor felt")).toBe(false);
    expect(hasExactQuote).toHaveBeenCalledTimes(2);
  });

  it("preserves a restored finding when the writer edits and reverts to the same text before pausing", async () => {
    const bridge = new EditorBridge();
    const original = "The harbor felt very dark at dusk.";
    const p1 = makePassage("p-1", 0, original);
    const passages = new Map<string, PassageDescriptor>([["p-1", p1]]);
    createFakeEditor(bridge, passages);

    const restoredFinding: Finding = {
      ...makeReviewEvent(p1, "very dark", "f-restored").finding,
    };
    const streamMock = vi.fn<FindingsAssistant["streamDocumentReview"]>(
      async (_docId, _req, handlers) => {
        handlers.onDone({ status: "completed", findingsCount: 0 });
      },
    );
    const assistant = makeFindingsAssistant({
      listDocumentFindings: vi
        .fn<FindingsAssistant["listDocumentFindings"]>()
        .mockResolvedValue({
          items: [restoredFinding],
          readerReaction: null,
        }),
      streamDocumentReview: streamMock,
    });

    const store = new FindingsStore(assistant, bridge, { pauseWindowMs: 2600 });
    store.setOpenDocument(DOC_ID, "Chapter 1");
    await Promise.resolve();
    await Promise.resolve();
    expect(store.getSnapshot().activeCount).toBe(1);

    // Edit outside the quote then revert back to the original text before pausing.
    passages.set("p-1", makePassage("p-1", 0, `${original} `));
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1"],
      findingUpdates: [],
    });
    passages.set("p-1", makePassage("p-1", 0, original));
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1"],
      findingUpdates: [],
    });

    await vi.advanceTimersByTimeAsync(2_600);
    expect(streamMock).not.toHaveBeenCalled();
    expect(store.getSnapshot().activeCount).toBe(1);
    expect(store.getSnapshot().findings[0]?.findingId).toBe("f-restored");

    // Edit inside the quote (marking it changed), then undo back to original text before pausing.
    passages.set(
      "p-1",
      makePassage("p-1", 0, "The harbor felt very dark! at dusk."),
    );
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1"],
      findingUpdates: [
        { findingId: "f-restored", status: "changed", from: 17, to: 27 },
      ],
    });
    expect(store.getSnapshot().findings[0]?.status).toBe("changed");

    passages.set("p-1", makePassage("p-1", 0, original));
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1"],
      findingUpdates: [
        { findingId: "f-restored", status: "changed", from: 17, to: 26 },
      ],
    });
    await vi.advanceTimersByTimeAsync(2_600);
    expect(streamMock).not.toHaveBeenCalled();
    expect(store.getSnapshot().activeCount).toBe(1);
    expect(store.getSnapshot().findings[0]?.status).toBe("active");
    store.dispose();
  });

  it("keeps active findings for passages the service skips in a completed or mixed review batch while dropping stale findings on edited passages", async () => {
    const bridge = new EditorBridge();
    const p1 = makePassage("p-1", 0, "The harbor felt very dark tonight.");
    const p2 = makePassage("p-2", 1, "She never told anyone about the key.");
    const p3Old = makePassage(
      "p-3",
      2,
      "The lantern was very bright in the fog.",
    );
    const passages = new Map<string, PassageDescriptor>([
      ["p-1", p1],
      ["p-2", p2],
      ["p-3", p3Old],
    ]);
    createFakeEditor(bridge, passages);

    let call = 0;
    const streamMock = vi.fn<FindingsAssistant["streamDocumentReview"]>(
      async (_docId, req, handlers) => {
        call += 1;
        if (call === 1) {
          // Preempted review streams f-1 for p-1 and f-3 for p-3, leaving p-1..p-3 dirty.
          handlers.onFinding(makeReviewEvent(p1, "very dark", "f-1"));
          handlers.onFinding(makeReviewEvent(p3Old, "very bright", "f-3"));
          handlers.onDone({ status: "preempted", findingsCount: 2 });
          return;
        }
        // Mixed batch: client submits [p-1 (unchanged H1), p-2 (unreviewed), p-3 (edited)].
        // Service skips already-reviewed p-1 without re-emitting f-1, streams f-2 for p-2,
        // and returns no findings for the now-clean edited p-3.
        expect(req.passages?.map((p) => p.passageId).sort()).toEqual([
          "p-1",
          "p-2",
          "p-3",
        ]);
        handlers.onFinding(
          makeReviewEvent(p2, "never told anyone", "f-2", "openQuestions"),
        );
        handlers.onDone({ status: "completed", findingsCount: 1 });
      },
    );
    const assistant = makeFindingsAssistant({
      streamDocumentReview: streamMock,
    });

    const store = new FindingsStore(assistant, bridge, { pauseWindowMs: 2600 });
    store.setOpenDocument(DOC_ID, "Chapter 1");
    await Promise.resolve();

    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1", "p-2", "p-3"],
      findingUpdates: [],
    });
    await vi.advanceTimersByTimeAsync(2_600);
    expect(store.getSnapshot().findings.map((f) => f.findingId)).toEqual([
      "f-1",
      "f-3",
    ]);

    // Edit p-3 to clean prose before the next pause so p-3's hash changes while
    // p-1 keeps its exact already-reviewed hash.
    passages.set(
      "p-3",
      makePassage("p-3", 2, "The brass lantern cut cleanly through the fog."),
    );
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-3"],
      findingUpdates: [],
    });
    await vi.advanceTimersByTimeAsync(2_600);

    expect(streamMock).toHaveBeenCalledTimes(2);
    expect(store.getSnapshot().findings.map((f) => f.findingId)).toEqual([
      "f-1",
      "f-2",
    ]);
    store.dispose();
  });

  it("holds blind review A/B comparisons without colliding underlines and activates only the chosen set", async () => {
    const bridge = new EditorBridge();
    const p1 = makePassage("p-1", 0, "The harbor felt very dark tonight.");
    const passages = new Map<string, PassageDescriptor>([["p-1", p1]]);
    const { syncedDecorations } = createFakeEditor(bridge, passages);

    const chosenFinding = makeReviewEvent(p1, "very dark", "f-chosen").finding;
    const submitChoiceMock = vi
      .fn<NonNullable<FindingsAssistant["submitDocumentReviewAbChoice"]>>()
      .mockResolvedValue({
        findings: [chosenFinding],
        outcome: "challenger",
        trialCompleted: false,
        trialActive: true,
      });

    const streamMock = vi.fn<FindingsAssistant["streamDocumentReview"]>(
      async (_docId, _req, handlers) => {
        handlers.onAbReady?.({
          comparisonId: "cmp-review-1",
          documentId: DOC_ID,
          mode: "pauseReview",
          findingsA: [
            {
              agent: "weakProse",
              agentLabel: "Weak prose",
              category: "prose",
              quote: "very dark",
              note: "Option A note.",
              passages: [{ documentId: DOC_ID, quote: "very dark" }],
            },
          ],
          findingsB: [
            {
              agent: "weakProse",
              agentLabel: "Weak prose",
              category: "prose",
              quote: "very dark",
              note: "Option B note.",
              passages: [{ documentId: DOC_ID, quote: "very dark" }],
            },
          ],
        });
        handlers.onDone({ status: "completed", findingsCount: 0 });
      },
    );

    const assistant = makeFindingsAssistant({
      streamDocumentReview: streamMock,
      submitDocumentReviewAbChoice: submitChoiceMock,
    });

    const store = new FindingsStore(assistant, bridge, { pauseWindowMs: 2600 });
    store.setOpenDocument(DOC_ID, "Chapter 1");
    await Promise.resolve();
    await Promise.resolve();

    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1"],
      findingUpdates: [],
    });
    await vi.advanceTimersByTimeAsync(2_600);
    await Promise.resolve();

    // Pending blind comparison is ready, and editor underlines remain clear.
    expect(store.getSnapshot().pendingComparison?.comparisonId).toBe(
      "cmp-review-1",
    );
    expect(store.getSnapshot().findings).toHaveLength(0);
    const beforeChoiceRanges =
      syncedDecorations[syncedDecorations.length - 1]?.ranges ?? [];
    expect(beforeChoiceRanges).toHaveLength(0);

    // Choose Option B -> activates only chosen findings and draws its underline.
    await store.submitReviewAbChoice("b");
    expect(submitChoiceMock).toHaveBeenCalledWith(DOC_ID, "cmp-review-1", "b");
    expect(store.getSnapshot().pendingComparison).toBeNull();
    expect(store.getSnapshot().findings.map((f) => f.findingId)).toEqual([
      "f-chosen",
    ]);
    const afterChoiceRanges =
      syncedDecorations[syncedDecorations.length - 1]?.ranges ?? [];
    expect(afterChoiceRanges).toHaveLength(1);
    store.dispose();
  });

  it("reports implicit finding acted outcome once when the writer edits the cited passage", async () => {
    const bridge = new EditorBridge();
    const p1 = makePassage("p-1", 0, "The harbor felt very dark at dusk.");
    const passages = new Map<string, PassageDescriptor>([["p-1", p1]]);
    createFakeEditor(bridge, passages);

    const replaceFindingOutcome = vi
      .fn<NonNullable<FindingsAssistant["replaceFindingOutcome"]>>()
      .mockResolvedValue();
    const restoredFinding = makeReviewEvent(
      p1,
      "very dark",
      "f-implicit-1",
    ).finding;

    const assistant = makeFindingsAssistant({
      listDocumentFindings: vi
        .fn<FindingsAssistant["listDocumentFindings"]>()
        .mockResolvedValue({
          items: [restoredFinding],
          readerReaction: null,
        }),
      replaceFindingOutcome,
    });

    const store = new FindingsStore(assistant, bridge, { pauseWindowMs: 2600 });
    store.setOpenDocument(DOC_ID, "Chapter 1");
    await Promise.resolve();
    await Promise.resolve();
    expect(store.getSnapshot().activeCount).toBe(1);

    // First edit transitions active -> changed and reports acted once.
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1"],
      findingUpdates: [
        { findingId: "f-implicit-1", status: "changed", from: 16, to: 26 },
      ],
    });
    // Subsequent edit on the same changed finding does not double-report.
    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1"],
      findingUpdates: [{ findingId: "f-implicit-1", status: "deleted" }],
    });

    expect(replaceFindingOutcome).toHaveBeenCalledTimes(1);
    expect(replaceFindingOutcome).toHaveBeenCalledWith("f-implicit-1", "acted");
    store.dispose();
  });

  it("clears a pending blind review comparison when the writer edits the document", async () => {
    const bridge = new EditorBridge();
    const p1 = makePassage("p-1", 0, "The harbor felt very dark at dusk.");
    const passages = new Map<string, PassageDescriptor>([["p-1", p1]]);
    createFakeEditor(bridge, passages);

    const comparison = {
      comparisonId: "cmp-stale-1",
      documentId: DOC_ID,
      mode: "pauseReview" as const,
      findingsA: [
        {
          agent: "weakProse" as const,
          agentLabel: "Weak prose",
          category: "prose" as const,
          quote: "very dark",
          note: "Option A note",
          passages: [{ documentId: DOC_ID, quote: "very dark" }],
        },
      ],
      findingsB: [
        {
          agent: "weakProse" as const,
          agentLabel: "Weak prose",
          category: "prose" as const,
          quote: "very dark",
          note: "Option B note",
          passages: [{ documentId: DOC_ID, quote: "very dark" }],
        },
      ],
    };

    const assistant = makeFindingsAssistant({
      getDocumentPendingReviewComparison: vi
        .fn<
          NonNullable<FindingsAssistant["getDocumentPendingReviewComparison"]>
        >()
        .mockResolvedValue({ comparison }),
    });

    const store = new FindingsStore(assistant, bridge, { pauseWindowMs: 2600 });
    store.setOpenDocument(DOC_ID, "Chapter 1");
    await Promise.resolve();
    await Promise.resolve();
    expect(store.getSnapshot().pendingComparison?.comparisonId).toBe(
      "cmp-stale-1",
    );

    bridge.reportTransaction({
      documentId: DOC_ID,
      editedPassageIds: ["p-1"],
      findingUpdates: [],
    });
    expect(store.getSnapshot().pendingComparison).toBeNull();
    store.dispose();
  });
});
