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
  return {
    checkReadiness: vi.fn<Assistant["checkReadiness"]>().mockResolvedValue({
      ready: true,
      provider: "scripted",
      model: "scripted-pair-writer",
      issue: null,
      detail: null,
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
    reviewPassages: vi
      .fn<Assistant["reviewPassages"]>()
      .mockResolvedValue({ ok: false, unavailable: false }),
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
});
