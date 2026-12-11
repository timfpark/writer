import { describe, expect, it, vi } from "vitest";
import type {
  TextSnapshot,
  Thread,
  ThreadExport,
  Turn,
  TurnStartedEvent,
} from "../api/client";
import { ConversationStore, type Assistant } from "./conversation";
import { EditorBridge, type EditorHandle } from "./editorBridge";

const DOC_A = "0b6f3c9e-5d1a-4c2b-9e7f-1a2b3c4d5e6f";
const DOC_B = "1c7f4d0e-6e2b-4d3c-8f8a-2b3c4d5e6f7a";
const THREAD_1 = "a1000000-0000-4000-8000-000000000001";
const THREAD_2 = "a1000000-0000-4000-8000-000000000002";
const SNAP_1 = "1".repeat(64);
const SNAP_2 = "2".repeat(64);

function makeThread(overrides: Partial<Thread> = {}): Thread {
  return {
    id: THREAD_1,
    documentId: DOC_A,
    documentTitle: "Chapter One",
    documentDeleted: false,
    findingId: null,
    pinnedFinding: null,
    title: "Opening pacing",
    unread: false,
    streaming: false,
    lastTurnDocumentSnapshotId: SNAP_1,
    lastTurnDraftSnapshotId: SNAP_1,
    turnCount: 1,
    createdAt: "2026-11-30T10:00:00Z",
    lastActivityAt: "2026-11-30T10:05:00Z",
    ...overrides,
  };
}

function makeTurn(overrides: Partial<Turn> = {}): Turn {
  return {
    id: "c1000000-0000-4000-8000-000000000001",
    threadId: THREAD_1,
    sequence: 1,
    initiator: "writer",
    userMessage: "How does this opening pace?",
    assistantReply: '1. In "The lamp burned low.", tighten the beat.',
    status: "completed",
    errorCode: null,
    draftSnapshotId: SNAP_1,
    continuedAgainstCurrentDraft: false,
    selection: null,
    addedDocuments: [],
    whatItRead: {
      sources: [
        {
          kind: "document",
          documentId: DOC_A,
          title: "Chapter One",
          scope: "whole",
          snapshotId: SNAP_1,
          artifactKind: null,
          wordCount: 4,
          label: "Chapter One · whole · 4 words",
        },
      ],
      reason: "Writer message in chat thread",
      trigger: "writerMessage",
      model: "scripted-pair-writer",
      promptVersion: null,
      totalWords: 4,
      droppedHistoryTurns: 0,
      locality: "local",
      provider: "scripted",
      sku: null,
    },
    createdAt: "2026-11-30T10:00:00Z",
    completedAt: "2026-11-30T10:00:02Z",
    ...overrides,
  };
}

function registerEditor(bridge: EditorBridge, documentId: string, md: string) {
  const handle: EditorHandle = {
    documentId,
    readSnapshot: () => ({
      documentId,
      markdown: md,
      plainText: md,
      wordCount: md.trim().split(/\s+/).filter(Boolean).length,
      cursorOffset: 0,
      selectionOffset: null,
      selection: null,
      version: "r1:0",
    }),
    hasExactQuote: (quote) => md.includes(quote),
    highlightQuote: () => true,
    setSelectionIgnored: () => {},
    readPassages: () => [],
    resolveAnchor: () => null,
    syncFindingDecorations: () => {},
    focusFindingRange: () => true,
  };
  return bridge.register(handle);
}

function createMockAssistant(overrides: Partial<Assistant> = {}): Assistant {
  const readyMode = {
    ready: true,
    model: "scripted-pair-writer",
    locality: "local" as const,
    provider: "scripted",
    sku: null,
    issue: null,
    detail: null,
  };
  return {
    checkReadiness: vi.fn<Assistant["checkReadiness"]>().mockResolvedValue({
      ready: true,
      provider: "scripted",
      model: "scripted-pair-writer",
      issue: null,
      detail: null,
      modes: {
        conversation: readyMode,
        pauseReview: readyMode,
        review: readyMode,
      },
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
    }),
    listThreads: vi
      .fn<Assistant["listThreads"]>()
      .mockResolvedValue({ items: [], nextCursor: null }),
    createThread: vi.fn<Assistant["createThread"]>().mockImplementation((req) =>
      Promise.resolve(
        makeThread({
          id: req.threadId,
          documentId: req.documentId,
          documentTitle: req.documentTitle,
          title: req.title ?? "New chat",
          turnCount: 0,
          lastTurnDocumentSnapshotId: null,
          lastTurnDraftSnapshotId: null,
        }),
      ),
    ),
    getThread: vi.fn<Assistant["getThread"]>().mockResolvedValue(makeThread()),
    listThreadTurns: vi
      .fn<Assistant["listThreadTurns"]>()
      .mockResolvedValue({ items: [], nextCursor: null }),
    streamThreadTurn: vi
      .fn<Assistant["streamThreadTurn"]>()
      .mockResolvedValue(undefined),
    stopThreadStream: vi
      .fn<Assistant["stopThreadStream"]>()
      .mockResolvedValue(undefined),
    replaceThreadRead: vi
      .fn<Assistant["replaceThreadRead"]>()
      .mockImplementation((id, readVal) =>
        Promise.resolve(makeThread({ id, unread: !readVal })),
      ),
    exportThread: vi.fn<Assistant["exportThread"]>().mockResolvedValue({
      format: "markdown",
      suggestedFilename: "opening-pacing.md",
      mediaType: "text/markdown; charset=utf-8",
      content: "# Opening pacing\n",
    } satisfies ThreadExport),
    deleteThread: vi
      .fn<Assistant["deleteThread"]>()
      .mockResolvedValue(undefined),
    getSnapshot: vi.fn<Assistant["getSnapshot"]>().mockResolvedValue({
      snapshotId: SNAP_1,
      content: "The lamp burned low.\n",
      wordCount: 4,
      byteLength: 21,
      createdAt: "2026-11-30T10:00:00Z",
    } satisfies TextSnapshot),
    streamDocumentReview: vi
      .fn<Assistant["streamDocumentReview"]>()
      .mockImplementation(async (_docId, _req, handlers) => {
        handlers.onDone({ status: "completed", findingsCount: 0 });
      }),
    listDocumentFindings: vi
      .fn<Assistant["listDocumentFindings"]>()
      .mockResolvedValue({ items: [], readerReaction: null }),
    deleteFinding: vi
      .fn<Assistant["deleteFinding"]>()
      .mockResolvedValue(undefined),
    createDocumentDismissal: vi
      .fn<Assistant["createDocumentDismissal"]>()
      .mockResolvedValue({
        id: "d0000000-0000-4000-8000-000000000001",
        documentId: DOC_A,
        agent: "weakProse",
        quote: "low",
        quoteSha256: "0".repeat(64),
        dismissedAt: "2026-11-30T10:00:00Z",
      }),
    replacePairWriterPause: vi
      .fn<Assistant["replacePairWriterPause"]>()
      .mockImplementation(async (req) => ({
        paused: req.paused,
        resumeAnyway: req.resumeAnyway ?? false,
        power: {
          source: "ac",
          batteryPercent: null,
          lowPowerMode: false,
          policy: "ac",
          pauseWindowMs: 2600,
          backgroundAllowed: !req.paused,
          chapterSettledDeferred: false,
          dutyCycleLimited: false,
        },
      })),
    subscribePairWriterEvents: vi
      .fn<Assistant["subscribePairWriterEvents"]>()
      .mockImplementation(
        (_handlers, signal) =>
          new Promise<void>((resolve) => {
            if (signal.aborted) {
              resolve();
              return;
            }
            signal.addEventListener("abort", () => resolve(), { once: true });
          }),
      ),
    ...overrides,
  };
}

async function flush() {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

describe("ConversationStore (service-backed)", () => {
  it("restores a document's last thread, loads cursor pages, and clears unread via PUT /read", async () => {
    const t1 = makeThread({ id: THREAD_1, unread: true });
    const t2 = makeThread({
      id: THREAD_2,
      documentId: DOC_B,
      documentTitle: "Chapter Two",
      documentDeleted: true,
      title: "Deleted chapter chat",
      lastActivityAt: "2026-11-30T09:00:00Z",
    });
    const listThreads = vi
      .fn<Assistant["listThreads"]>()
      .mockImplementation((params) => {
        if (params?.documentId === DOC_A) {
          if (!params.cursor) {
            return Promise.resolve({
              items: [t1],
              nextCursor: "doc-cursor-2",
            });
          }
          return Promise.resolve({
            items: [
              makeThread({
                id: "a1000000-0000-4000-8000-000000000003",
                title: "Older doc chat",
              }),
            ],
            nextCursor: null,
          });
        }
        if (!params?.cursor) {
          return Promise.resolve({ items: [t1], nextCursor: "all-cursor-2" });
        }
        return Promise.resolve({ items: [t2], nextCursor: null });
      });
    const listThreadTurns = vi
      .fn<Assistant["listThreadTurns"]>()
      .mockResolvedValue({
        items: [
          makeTurn({ sequence: 1 }),
          makeTurn({
            id: "c1000000-0000-4000-8000-000000000002",
            sequence: 2,
            continuedAgainstCurrentDraft: true,
            draftSnapshotId: SNAP_2,
          }),
        ],
        nextCursor: null,
      });
    const replaceThreadRead = vi
      .fn<Assistant["replaceThreadRead"]>()
      .mockResolvedValue(makeThread({ id: THREAD_1, unread: false }));

    const assistant = createMockAssistant({
      listThreads,
      listThreadTurns,
      replaceThreadRead,
    });
    const bridge = new EditorBridge();
    const store = new ConversationStore(assistant, bridge);

    store.setAssistantOpen(true);
    store.setOpenDocument(DOC_A, "Chapter One");
    await flush();
    await flush();

    const snap = store.getSnapshot();
    expect(snap.activeThreadId).toBe(THREAD_1);
    expect(snap.activeThread?.messages.some((m) => m.role === "divider")).toBe(
      true,
    );
    expect(replaceThreadRead).toHaveBeenCalledWith(THREAD_1, true);
    expect(snap.docNextCursor).toBe("doc-cursor-2");
    expect(snap.allNextCursor).toBe("all-cursor-2");

    await store.loadMoreDocumentThreads();
    await store.loadMoreAllThreads();
    const afterPages = store.getSnapshot();
    expect(afterPages.docThreads).toHaveLength(2);
    expect(afterPages.threads).toHaveLength(2);
    expect(afterPages.threads[1]?.documentDeleted).toBe(true);
    expect(afterPages.docNextCursor).toBeNull();
    expect(afterPages.allNextCursor).toBeNull();
    store.dispose();
  });

  it("opens snapshots via GET /snapshots/{id} with immutable caching and exports threads", async () => {
    const getSnapshot = vi.fn<Assistant["getSnapshot"]>().mockResolvedValue({
      snapshotId: SNAP_1,
      content: "Verbatim historical draft.\n",
      wordCount: 3,
      byteLength: 27,
      createdAt: "2026-11-30T10:00:00Z",
    });
    const exportThread = vi.fn<Assistant["exportThread"]>().mockResolvedValue({
      format: "json",
      suggestedFilename: "opening-pacing.json",
      mediaType: "application/json",
      content: '{"thread":{}}\n',
    } satisfies ThreadExport);

    const assistant = createMockAssistant({ getSnapshot, exportThread });
    const store = new ConversationStore(assistant, new EditorBridge());

    expect(
      await store.openSnapshotSource({
        snapshotId: SNAP_1,
        documentId: DOC_A,
        title: "Chapter One",
        subtitle: "whole · 3 words · as read",
      }),
    ).toBe(true);
    expect(store.getSnapshot().viewingSource?.markdown).toBe(
      "Verbatim historical draft.\n",
    );
    // Second open hits the immutable snapshot cache.
    await store.openSnapshotSource({
      snapshotId: SNAP_1,
      documentId: DOC_A,
      title: "Chapter One",
    });
    expect(getSnapshot).toHaveBeenCalledTimes(1);

    const clickSpy = vi
      .spyOn(HTMLAnchorElement.prototype, "click")
      .mockImplementation(() => {});
    try {
      const exported = await store.exportThread(THREAD_1, "json");
      expect(exportThread).toHaveBeenCalledWith(THREAD_1, {
        format: "json",
        includeSnapshots: true,
      });
      expect(exported?.suggestedFilename).toBe("opening-pacing.json");
      expect(clickSpy).toHaveBeenCalledTimes(1);
      expect(store.getSnapshot().announcement?.text).toBe(
        "Exported opening-pacing.json.",
      );
    } finally {
      clickSpy.mockRestore();
    }
    store.dispose();
  });

  it("waits for started before calling DELETE /threads/{id}/stream when Stop is pressed early", async () => {
    let captureHandlers:
      | {
          onStarted: (ev: TurnStartedEvent) => void;
          onDone: (ev: { turn: Turn; unread: boolean }) => void;
        }
      | undefined;
    const stopThreadStream = vi
      .fn<Assistant["stopThreadStream"]>()
      .mockResolvedValue(undefined);
    const streamThreadTurn = vi
      .fn<Assistant["streamThreadTurn"]>()
      .mockImplementation((_tid, _req, handlers) => {
        captureHandlers = handlers;
        return new Promise<void>(() => {});
      });

    const assistant = createMockAssistant({
      streamThreadTurn,
      stopThreadStream,
    });
    const bridge = new EditorBridge();
    registerEditor(bridge, DOC_A, "The lamp burned low.\n");
    const store = new ConversationStore(assistant, bridge);
    store.setOpenDocument(DOC_A, "Chapter One");
    await flush();

    const sendPromise = store.send("Check pacing");
    await flush();
    await sendPromise;

    // Click Stop before the server's `started` event arrives.
    store.stopStreaming();
    expect(stopThreadStream).not.toHaveBeenCalled();

    const activeId = store.getSnapshot().activeThreadId!;
    captureHandlers?.onStarted({
      turnId: "c1000000-0000-4000-8000-000000000001",
      sequence: 1,
      continuedAgainstCurrentDraft: false,
      sources: [],
    });
    await flush();
    expect(stopThreadStream).toHaveBeenCalledWith(activeId);
    store.dispose();
  });

  it("preserves the live transcript when the thread list refreshes during a stream", async () => {
    let captureHandlers:
      | {
          onStarted: (ev: TurnStartedEvent) => void;
          onDelta: (ev: { text: string }) => void;
          onDone: (ev: { turn: Turn; unread: boolean }) => void;
        }
      | undefined;

    const existingTurn = makeTurn({
      id: "c1000000-0000-4000-8000-000000000001",
      sequence: 1,
      userMessage: "First question",
      assistantReply: "First answer.",
    });
    const listThreads = vi
      .fn<Assistant["listThreads"]>()
      .mockResolvedValueOnce({
        items: [makeThread({ id: THREAD_1, turnCount: 1, streaming: false })],
        nextCursor: null,
      })
      .mockResolvedValue({
        items: [makeThread({ id: THREAD_1, turnCount: 2, streaming: true })],
        nextCursor: null,
      });
    const listThreadTurns = vi
      .fn<Assistant["listThreadTurns"]>()
      .mockResolvedValue({ items: [existingTurn], nextCursor: null });
    const streamThreadTurn = vi
      .fn<Assistant["streamThreadTurn"]>()
      .mockImplementation((_tid, _req, handlers) => {
        captureHandlers = handlers;
        return new Promise<void>(() => {});
      });

    const assistant = createMockAssistant({
      listThreads,
      listThreadTurns,
      streamThreadTurn,
    });
    const bridge = new EditorBridge();
    registerEditor(bridge, DOC_A, "The lamp burned low.\n");
    const store = new ConversationStore(assistant, bridge);
    store.setAssistantOpen(true);
    store.setChatTabVisible(true);
    store.setOpenDocument(DOC_A, "Chapter One");
    await flush();

    // Baseline: 1 earlier turn = 2 messages.
    expect(store.getSnapshot().activeThread?.messages).toHaveLength(2);

    const sendPromise = store.send("Second question");
    await flush();
    await sendPromise;

    expect(store.getSnapshot().activeThread?.messages).toHaveLength(4);
    captureHandlers?.onDelta({ text: "Part one. " });

    // Trigger list refreshes while streaming: Chats back button, pane reopen,
    // and document switch + return.
    store.showThreadList();
    await flush();
    store.setAssistantOpen(false);
    store.setAssistantOpen(true);
    await flush();
    store.selectThread(THREAD_1);
    await flush();

    // Earlier turn and live streaming reply are intact and still receive deltas.
    captureHandlers?.onDelta({ text: "Part two." });
    const midThread = store.getSnapshot().activeThread!;
    expect(midThread.streaming).toBe(true);
    expect(midThread.messages).toHaveLength(4);
    expect(midThread.messages[0]?.text).toBe("First question");
    expect(midThread.messages[3]?.text).toBe("Part one. Part two.");

    const completedTurn = makeTurn({
      id: "c1000000-0000-4000-8000-000000000002",
      sequence: 2,
      userMessage: "Second question",
      assistantReply: "Part one. Part two.",
    });
    captureHandlers?.onDone({ turn: completedTurn, unread: true });
    await flush();

    const finalThread = store.getSnapshot().activeThread!;
    expect(finalThread.streaming).toBe(false);
    expect(finalThread.turnsLoaded).toBe(true);
    expect(finalThread.messages).toHaveLength(4);
    expect(finalThread.messages[3]?.text).toBe("Part one. Part two.");
    store.dispose();
  });

  it("sanitizes finding handoff and prompt titles for Title::parse and astral code points", async () => {
    const createdTitles: string[] = [];
    const createThread = vi
      .fn<Assistant["createThread"]>()
      .mockImplementation((req) => {
        if (req.title) createdTitles.push(req.title);
        return Promise.resolve(
          makeThread({
            id: req.threadId,
            documentId: req.documentId,
            documentTitle: req.documentTitle,
            title: req.title ?? "New chat",
            turnCount: 0,
            lastTurnDocumentSnapshotId: null,
            lastTurnDraftSnapshotId: null,
          }),
        );
      });
    const streamThreadTurn = vi
      .fn<Assistant["streamThreadTurn"]>()
      .mockResolvedValue(undefined);

    const assistant = createMockAssistant({ createThread, streamThreadTurn });
    const bridge = new EditorBridge();
    registerEditor(bridge, DOC_A, "Line one.\nLine two.\n");
    const store = new ConversationStore(assistant, bridge);
    store.setOpenDocument(DOC_A, "Chapter One");
    await flush();

    // 1. Finding handoff whose quote spans newlines, control chars, and an emoji
    //    right across the 30-code-unit truncation boundary.
    const findingQuote = `${"a".repeat(29)}🌟\nsecond\u0007\u2028line`;
    store.openFindingThread({
      findingId: "f1000000-0000-4000-8000-000000000001",
      documentId: DOC_A,
      agent: "clarity",
      agentLabel: "Clarity",
      quote: findingQuote,
      note: "Tighten the line break.",
    });
    await flush();

    // 2. Prompt with an emoji straddling UTF-16 index 44 and control characters.
    store.startNewThread();
    const promptWithEmoji = `${"b".repeat(43)}🌟\u0000 trailing\nprose`;
    await store.send(promptWithEmoji);
    await flush();

    expect(createdTitles).toHaveLength(2);
    for (const title of createdTitles) {
      // No control characters, U+2028, or U+2029.
      expect(title).not.toMatch(/[\p{Cc}\u2028\u2029]/u);
      // No leading or trailing whitespace.
      expect(title).toBe(title.trim());
      // No lone UTF-16 surrogates (every surrogate pair is valid).
      for (const ch of title) {
        const cp = ch.codePointAt(0) ?? 0;
        expect(cp < 0xd800 || cp > 0xdfff).toBe(true);
      }
      // Within 200 Unicode scalar values.
      expect(Array.from(title).length).toBeGreaterThanOrEqual(1);
      expect(Array.from(title).length).toBeLessThanOrEqual(200);
    }
    expect(createdTitles[0]).toBe(`Clarity: “${"a".repeat(29)}🌟…”`);
    expect(createdTitles[1]).toBe(`${"b".repeat(43)}🌟…`);
    store.dispose();
  });

  it("avoids re-fetching turns on resync ticks while another tab streams unchanged turns", async () => {
    vi.useFakeTimers();
    try {
      const streamingThread = makeThread({
        id: THREAD_1,
        turnCount: 1,
        streaming: true,
      });
      const finishedThread = makeThread({
        id: THREAD_1,
        turnCount: 1,
        streaming: false,
      });
      const streamingTurn = makeTurn({
        status: "streaming",
        assistantReply: "",
      });
      const finishedTurn = makeTurn({
        status: "completed",
        assistantReply: "Finished reply.",
      });

      const listThreads = vi.fn<Assistant["listThreads"]>().mockResolvedValue({
        items: [streamingThread],
        nextCursor: null,
      });
      const getThread = vi
        .fn<Assistant["getThread"]>()
        .mockResolvedValueOnce(streamingThread)
        .mockResolvedValueOnce(finishedThread);
      const listThreadTurns = vi
        .fn<Assistant["listThreadTurns"]>()
        .mockResolvedValueOnce({ items: [streamingTurn], nextCursor: null })
        .mockResolvedValueOnce({ items: [finishedTurn], nextCursor: null });

      const assistant = createMockAssistant({
        listThreads,
        getThread,
        listThreadTurns,
      });
      const bridge = new EditorBridge();
      registerEditor(bridge, DOC_A, "The lamp burned low.\n");
      const store = new ConversationStore(assistant, bridge);
      store.setOpenDocument(DOC_A, "Chapter One");
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();

      // Initial load fetched turns once and scheduled a resync timer.
      expect(listThreadTurns).toHaveBeenCalledTimes(1);

      // First resync tick: still streaming with same turnCount -> skips listThreadTurns.
      await vi.advanceTimersByTimeAsync(600);
      expect(getThread).toHaveBeenCalledTimes(1);
      expect(listThreadTurns).toHaveBeenCalledTimes(1);

      // Second resync tick: streaming finished -> reloads turns once.
      await vi.advanceTimersByTimeAsync(600);
      expect(getThread).toHaveBeenCalledTimes(2);
      expect(listThreadTurns).toHaveBeenCalledTimes(2);
      expect(store.getSnapshot().activeThread?.messages[1]?.text).toBe(
        "Finished reply.",
      );
      store.dispose();
    } finally {
      vi.useRealTimers();
    }
  });

  it("streams blind A/B candidates side by side and commits only the chosen reply into thread history", async () => {
    let streamed = false;
    const submitTurnChoice = vi
      .fn<NonNullable<Assistant["submitTurnChoice"]>>()
      .mockResolvedValue({
        turn: makeTurn({
          id: "c9000000-0000-4000-8000-000000000001",
          sequence: 1,
          userMessage: "Check this opening.",
          assistantReply: "Chosen blind Option B reply.",
        }),
        outcome: "challenger",
        trialCompleted: true,
        trialActive: false,
      });

    const streamThreadTurn = vi
      .fn<Assistant["streamThreadTurn"]>()
      .mockImplementation(async (_threadId, _req, handlers) => {
        streamed = true;
        handlers.onStarted({
          turnId: "c9000000-0000-4000-8000-000000000001",
          sequence: 1,
          continuedAgainstCurrentDraft: false,
          sources: [],
        });
        handlers.onAbDelta?.({ slot: "a", text: "Unchosen Option A reply." });
        handlers.onAbDelta?.({
          slot: "b",
          text: "Chosen blind Option B reply.",
        });
        handlers.onAbReady?.({
          comparisonId: "cmp-1",
          threadId: THREAD_1,
          turnId: "c9000000-0000-4000-8000-000000000001",
          replyA: "Unchosen Option A reply.",
          replyB: "Chosen blind Option B reply.",
        });
      });

    const assistant = createMockAssistant({
      listThreads: vi.fn<Assistant["listThreads"]>().mockResolvedValue({
        items: [],
        nextCursor: null,
      }),
      createThread: vi
        .fn<Assistant["createThread"]>()
        .mockImplementation(async (req) =>
          makeThread({
            id: req.threadId,
            documentId: req.documentId,
            documentTitle: req.documentTitle,
            title: req.title ?? "New chat",
            turnCount: 0,
            lastTurnDocumentSnapshotId: null,
            lastTurnDraftSnapshotId: null,
          }),
        ),
      streamThreadTurn,
      submitTurnChoice,
    });

    const bridge = new EditorBridge();
    registerEditor(bridge, DOC_A, "The harbor bell rang once at dawn.\n");
    const store = new ConversationStore(assistant, bridge);
    store.setOpenDocument(DOC_A, "Chapter One");
    await flush();

    await store.send("Check this opening.");
    await flush();

    expect(streamed).toBe(true);
    const pendingThread = store.getSnapshot().activeThread!;
    const assistantMsg = pendingThread.messages[1];
    if (assistantMsg?.role !== "assistant") {
      throw new Error("Expected assistant message");
    }
    expect(assistantMsg.abComparison?.ready).toBe(true);
    expect(assistantMsg.abComparison?.replyA).toBe("Unchosen Option A reply.");
    expect(assistantMsg.abComparison?.replyB).toBe(
      "Chosen blind Option B reply.",
    );
    await store.submitAbChoice(pendingThread.id, assistantMsg.turnId, "b");
    await flush();

    const finalThread = store.getSnapshot().activeThread!;
    expect(finalThread.streaming).toBe(false);
    const committed = finalThread.messages[1];
    if (committed?.role !== "assistant") {
      throw new Error("Expected committed assistant message");
    }
    expect(committed.abComparison).toBeNull();
    expect(committed.text).toBe("Chosen blind Option B reply.");
    expect(committed.text).not.toContain("Unchosen Option A reply.");
    expect(store.getSnapshot().abTrialActive).toBe(false);
    store.dispose();
  });

  it("clears abComparison when a sampled A/B turn is stopped or fails", async () => {
    const turnStopId = "c9000000-0000-4000-8000-000000000002";
    const turnErrId = "c9000000-0000-4000-8000-000000000003";
    let callIdx = 0;

    const streamThreadTurn = vi
      .fn<Assistant["streamThreadTurn"]>()
      .mockImplementation(async (_threadId, _req, handlers) => {
        callIdx += 1;
        if (callIdx === 1) {
          handlers.onStarted({
            turnId: turnStopId,
            sequence: 1,
            continuedAgainstCurrentDraft: false,
            sources: [],
          });
          handlers.onAbDelta?.({ slot: "a", text: "Partial Option A..." });
          handlers.onDone({
            turn: makeTurn({
              id: turnStopId,
              sequence: 1,
              userMessage: "Stop me mid-AB.",
              assistantReply: "",
              status: "stopped",
            }),
            unread: false,
          });
        } else {
          handlers.onStarted({
            turnId: turnErrId,
            sequence: 2,
            continuedAgainstCurrentDraft: false,
            sources: [],
          });
          handlers.onAbDelta?.({ slot: "a", text: "Partial Option A..." });
          handlers.onError({
            message: "Challenger model failed to load.",
          });
        }
      });

    const assistant = createMockAssistant({
      listThreads: vi.fn<Assistant["listThreads"]>().mockResolvedValue({
        items: [],
        nextCursor: null,
      }),
      createThread: vi
        .fn<Assistant["createThread"]>()
        .mockImplementation(async (req) =>
          makeThread({
            id: req.threadId,
            documentId: req.documentId,
            documentTitle: req.documentTitle,
            title: req.title ?? "New chat",
            turnCount: 0,
            lastTurnDocumentSnapshotId: null,
            lastTurnDraftSnapshotId: null,
          }),
        ),
      streamThreadTurn,
    });

    const bridge = new EditorBridge();
    registerEditor(bridge, DOC_A, "The harbor bell rang once at dawn.\n");
    const store = new ConversationStore(assistant, bridge);
    store.setOpenDocument(DOC_A, "Chapter One");
    await flush();

    // 1. Stopped A/B turn clears abComparison.
    await store.send("Stop me mid-AB.");
    await flush();
    const afterStop = store.getSnapshot().activeThread!;
    const stoppedMsg = afterStop.messages[1];
    if (stoppedMsg?.role !== "assistant") {
      throw new Error("Expected assistant message");
    }
    expect(stoppedMsg.stopped).toBe(true);
    expect(stoppedMsg.abComparison).toBeNull();
    expect(afterStop.streaming).toBe(false);

    // 2. Failed A/B turn clears abComparison so sending stays enabled.
    await store.send("Fail me mid-AB.");
    await flush();
    const afterFail = store.getSnapshot().activeThread!;
    const failedMsg = afterFail.messages[3];
    if (failedMsg?.role !== "assistant") {
      throw new Error("Expected assistant message");
    }
    expect(failedMsg.error).toBe("Challenger model failed to load.");
    expect(failedMsg.abComparison).toBeNull();
    expect(afterFail.streaming).toBe(false);
    store.dispose();
  });

  it("surfaces a pending comparison that becomes ready after SSE interruption via resync", async () => {
    vi.useFakeTimers();
    try {
      const turnId = "c9000000-0000-4000-8000-000000000004";
      let pendingCalls = 0;

      const getPendingComparison = vi
        .fn<NonNullable<Assistant["getPendingComparison"]>>()
        .mockImplementation(async () => {
          pendingCalls += 1;
          if (pendingCalls === 1) {
            return { comparison: null };
          }
          return {
            comparison: {
              comparisonId: "cmp-resync",
              threadId: THREAD_1,
              turnId,
              replyA: "Recovered Option A",
              replyB: "Recovered Option B",
            },
          };
        });

      const streamingThread = makeThread({
        id: THREAD_1,
        streaming: true,
        turnCount: 1,
      });

      const assistant = createMockAssistant({
        listThreads: vi.fn<Assistant["listThreads"]>().mockResolvedValue({
          items: [streamingThread],
          nextCursor: null,
        }),
        getThread: vi
          .fn<Assistant["getThread"]>()
          .mockResolvedValue(streamingThread),
        listThreadTurns: vi
          .fn<Assistant["listThreadTurns"]>()
          .mockResolvedValue({
            items: [
              makeTurn({
                id: turnId,
                sequence: 1,
                status: "streaming",
                assistantReply: "",
                completedAt: null,
              }),
            ],
            nextCursor: null,
          }),
        getPendingComparison,
      });

      const bridge = new EditorBridge();
      registerEditor(bridge, DOC_A, "The harbor bell rang once at dawn.\n");
      const store = new ConversationStore(assistant, bridge);
      store.setOpenDocument(DOC_A, "Chapter One");
      await vi.advanceTimersByTimeAsync(0);

      // Initial load saw streaming=true and comparison=null (still generating Option B).
      store.selectThread(THREAD_1);
      await vi.advanceTimersByTimeAsync(0);
      const beforeReady = store.getSnapshot().activeThread!.messages[1];
      if (beforeReady?.role !== "assistant") {
        throw new Error("Expected assistant message");
      }
      expect(beforeReady.abComparison).toBeUndefined();

      // Next 600 ms resync polls getPendingComparison even though turnCount is unchanged.
      await vi.advanceTimersByTimeAsync(650);
      const afterReady = store.getSnapshot().activeThread!.messages[1];
      if (afterReady?.role !== "assistant") {
        throw new Error("Expected assistant message");
      }
      expect(afterReady.abComparison?.ready).toBe(true);
      expect(afterReady.abComparison?.replyA).toBe("Recovered Option A");
      expect(afterReady.abComparison?.replyB).toBe("Recovered Option B");
      store.dispose();
    } finally {
      vi.useRealTimers();
    }
  });

  it("tracks passive conversation suggestion adoption (kept, edited, discarded) without extra clicks", async () => {
    vi.useFakeTimers();
    try {
      const turnId1 = "c9000000-0000-4000-8000-000000000011";
      const turnId2 = "c9000000-0000-4000-8000-000000000012";
      const recordedOutcomes: Array<[string, string, string]> = [];
      let callCount = 0;

      const replaceSuggestionOutcome = vi
        .fn<NonNullable<Assistant["replaceThreadTurnSuggestionOutcome"]>>()
        .mockImplementation(async (tid, turnId, outcome) => {
          recordedOutcomes.push([tid, turnId, outcome]);
        });

      const streamThreadTurn = vi
        .fn<Assistant["streamThreadTurn"]>()
        .mockImplementation(async (_threadId, _req, handlers) => {
          callCount += 1;
          const id = callCount === 1 ? turnId1 : turnId2;
          handlers.onStarted({
            turnId: id,
            sequence: callCount,
            continuedAgainstCurrentDraft: false,
            sources: [],
          });
          handlers.onDone({
            turn: makeTurn({
              id,
              sequence: callCount,
              userMessage: "Tighten this line.",
              assistantReply:
                '1. On "The harbor felt dark at dusk." try *cold brine hissed under the timber pier*.',
            }),
            unread: false,
          });
        });

      const assistant = createMockAssistant({
        listThreads: vi.fn<Assistant["listThreads"]>().mockResolvedValue({
          items: [],
          nextCursor: null,
        }),
        createThread: vi
          .fn<Assistant["createThread"]>()
          .mockImplementation(async (req) =>
            makeThread({
              id: req.threadId,
              documentId: req.documentId,
              documentTitle: req.documentTitle,
              title: req.title ?? "New chat",
              turnCount: 0,
              lastTurnDocumentSnapshotId: null,
              lastTurnDraftSnapshotId: null,
            }),
          ),
        streamThreadTurn,
        replaceThreadTurnSuggestionOutcome: replaceSuggestionOutcome,
      });

      const bridge = new EditorBridge();
      let docMarkdown = "The harbor felt dark at dusk.\n";
      let docVersion = 1;
      bridge.register({
        documentId: DOC_A,
        readSnapshot: () => ({
          documentId: DOC_A,
          markdown: docMarkdown,
          plainText: docMarkdown,
          wordCount: 6,
          selection: null,
          selectionOffset: null,
          cursorOffset: 0,
          version: String(docVersion),
        }),
        hasExactQuote: () => true,
        highlightQuote: () => true,
        setSelectionIgnored: () => {},
        readPassages: () => [],
        resolveAnchor: () => null,
        syncFindingDecorations: () => {},
        focusFindingRange: () => true,
      });

      const store = new ConversationStore(assistant, bridge);
      store.setOpenDocument(DOC_A, "Chapter One");
      await vi.advanceTimersByTimeAsync(0);

      // Turn 1 completes -> writer adopts verbatim (*kept*), then tweaks it (*edited*), then undoes (*discarded*).
      await store.send("Tighten this line.");
      await vi.advanceTimersByTimeAsync(0);

      docMarkdown = "Cold brine hissed under the timber pier.\n";
      docVersion += 1;
      bridge.reportTransaction({
        documentId: DOC_A,
        editedPassageIds: ["p-1"],
        findingUpdates: [],
      });
      await vi.advanceTimersByTimeAsync(1_250);

      docMarkdown = "Cold brine hissed beside the weathered stones.\n";
      docVersion += 1;
      bridge.reportTransaction({
        documentId: DOC_A,
        editedPassageIds: ["p-1"],
        findingUpdates: [],
      });
      await vi.advanceTimersByTimeAsync(1_250);

      docMarkdown = "The harbor felt dark at dusk.\n";
      docVersion += 1;
      bridge.reportTransaction({
        documentId: DOC_A,
        editedPassageIds: ["p-1"],
        findingUpdates: [],
      });
      await vi.advanceTimersByTimeAsync(1_250);

      // Turn 2 completes -> writer switches away from the document without editing -> *discarded*.
      await store.send("Try another angle.");
      await vi.advanceTimersByTimeAsync(0);
      store.setOpenDocument(DOC_B, "Chapter Two");
      await vi.advanceTimersByTimeAsync(0);

      const activeThreadId = store.getSnapshot().threads[0]!.id;
      expect(recordedOutcomes).toEqual([
        [activeThreadId, turnId1, "kept"],
        [activeThreadId, turnId1, "edited"],
        [activeThreadId, turnId1, "discarded"],
        [activeThreadId, turnId2, "discarded"],
      ]);
      store.dispose();
    } finally {
      vi.useRealTimers();
    }
  });

  it("flushes a tracked suggestion as discarded when another thread on the same document completes with a new suggestion", async () => {
    vi.useFakeTimers();
    try {
      const turnId1 = "c9000000-0000-4000-8000-000000000021";
      const turnId2 = "c9000000-0000-4000-8000-000000000022";
      const recordedOutcomes: Array<[string, string, string]> = [];
      let callCount = 0;

      const replaceSuggestionOutcome = vi
        .fn<NonNullable<Assistant["replaceThreadTurnSuggestionOutcome"]>>()
        .mockImplementation(async (tid, turnId, outcome) => {
          recordedOutcomes.push([tid, turnId, outcome]);
        });

      const streamThreadTurn = vi
        .fn<Assistant["streamThreadTurn"]>()
        .mockImplementation(async (threadId, _req, handlers) => {
          callCount += 1;
          const id = callCount === 1 ? turnId1 : turnId2;
          const reply =
            callCount === 1
              ? '1. On "The harbor felt dark at dusk." try *cold brine hissed under the timber pier*.'
              : '1. On "The harbor felt dark at dusk." try *salt fog swallowed the eastern piling*.';
          handlers.onStarted({
            turnId: id,
            sequence: 1,
            continuedAgainstCurrentDraft: false,
            sources: [],
          });
          handlers.onDone({
            turn: makeTurn({
              id,
              threadId,
              sequence: 1,
              userMessage: "Tighten this line.",
              assistantReply: reply,
            }),
            unread: false,
          });
        });

      const assistant = createMockAssistant({
        listThreads: vi.fn<Assistant["listThreads"]>().mockResolvedValue({
          items: [],
          nextCursor: null,
        }),
        createThread: vi
          .fn<Assistant["createThread"]>()
          .mockImplementation(async (req) =>
            makeThread({
              id: req.threadId,
              documentId: req.documentId,
              documentTitle: req.documentTitle,
              title: req.title ?? "New chat",
              turnCount: 0,
              lastTurnDocumentSnapshotId: null,
              lastTurnDraftSnapshotId: null,
            }),
          ),
        streamThreadTurn,
        replaceThreadTurnSuggestionOutcome: replaceSuggestionOutcome,
      });

      const bridge = new EditorBridge();
      registerEditor(bridge, DOC_A, "The harbor felt dark at dusk.\n");

      const store = new ConversationStore(assistant, bridge);
      store.setOpenDocument(DOC_A, "Chapter One");
      await vi.advanceTimersByTimeAsync(0);

      // Thread 1 completes with a suggestion; writer does not adopt it.
      await store.send("Tighten this line.");
      await vi.advanceTimersByTimeAsync(0);
      const thread1Id = store.getSnapshot().activeThread!.id;

      // Writer starts a second thread on the SAME open document and receives a new suggestion.
      store.startNewThread();
      await store.send("Give a second option.");
      await vi.advanceTimersByTimeAsync(0);
      const thread2Id = store.getSnapshot().activeThread!.id;
      expect(thread2Id).not.toBe(thread1Id);

      // Switching documents flushes Thread 2's un-adopted suggestion as well.
      store.setOpenDocument(DOC_B, "Chapter Two");
      await vi.advanceTimersByTimeAsync(0);

      expect(recordedOutcomes).toEqual([
        [thread1Id, turnId1, "discarded"],
        [thread2Id, turnId2, "discarded"],
      ]);
      store.dispose();
    } finally {
      vi.useRealTimers();
    }
  });
});
