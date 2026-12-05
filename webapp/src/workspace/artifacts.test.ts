import { describe, expect, it, vi } from "vitest";
import type { ArtifactEntry, WorkspaceItem } from "../api/client";
import {
  ArtifactsStore,
  chatLivingArtifactSummaries,
  resolveBookRootId,
  type ArtifactsAssistant,
} from "./artifacts";
import { buildReadingPlan } from "./reading";

function entry(overrides: Partial<ArtifactEntry> = {}): ArtifactEntry {
  return {
    entryId: "a".repeat(64),
    bookRootId: "book-1",
    artifactKind: "storyNotes",
    category: "object",
    title: "Brass Lantern",
    fields: { fact: "Green glass chimney" },
    provenance: "extracted",
    stale: false,
    citations: [
      {
        documentId: "ch-1",
        contentHash: "hash-1",
        quote: "The brass lantern glowed with green glass.",
      },
    ],
    threadState: null,
    ...overrides,
  };
}

describe("resolveBookRootId", () => {
  const tree: WorkspaceItem[] = [
    {
      id: "book-1",
      kind: "folder",
      parentId: null,
      title: "Novel",
      language: null,
    },
    {
      id: "part-1",
      kind: "folder",
      parentId: "book-1",
      title: "Part 1",
      language: null,
    },
    {
      id: "ch-1",
      kind: "document",
      parentId: "part-1",
      title: "Chapter 1",
      language: "en",
    },
    {
      id: "loose-doc",
      kind: "document",
      parentId: null,
      title: "Standalone",
      language: "en",
    },
  ];

  it("walks nested documents up to their top-level ancestor folder", () => {
    expect(resolveBookRootId(tree, "ch-1")).toBe("book-1");
  });

  it("uses the document id itself for top-level documents", () => {
    expect(resolveBookRootId(tree, "loose-doc")).toBe("loose-doc");
  });

  it("returns null when no document is open or unknown", () => {
    expect(resolveBookRootId(tree, null)).toBeNull();
    expect(resolveBookRootId(tree, "missing")).toBeNull();
  });
});

describe("chatLivingArtifactSummaries and buildReadingPlan", () => {
  it("summarizes Story notes and Timeline word counts and includes them in reading plans", () => {
    const summaries = chatLivingArtifactSummaries([
      entry(),
      entry({
        entryId: "b".repeat(64),
        artifactKind: "timeline",
        category: "timeline",
        title: "Monday morning",
        fields: { when: "Monday morning", event: "Mara opened the lock gate." },
      }),
    ]);
    expect(summaries.map((s) => s.title)).toEqual(["Story notes", "Timeline"]);
    expect(summaries[0]?.wordCount).toBeGreaterThan(0);
    expect(summaries[1]?.wordCount).toBeGreaterThan(0);

    const plan = buildReadingPlan({
      documentId: "ch-1",
      documentTitle: "Chapter 1",
      markdown: "Salt mist drifted over the stone pilings.",
      selection: null,
      cursorOffset: 0,
      artifacts: summaries,
      contextDocuments: [],
      history: [],
    });
    expect(plan.artifacts).toHaveLength(2);
    expect(plan.summaryLabel).toContain("Story notes");
    expect(plan.summaryLabel).toContain("Timeline");
    expect(plan.totalWords).toBeGreaterThan(plan.documentWordCount);
  });
});

describe("ArtifactsStore", () => {
  it("loads book artifacts, settles previous document on switch, saves overrides, reverts, and deletes", async () => {
    const initial = entry();
    const edited = entry({
      provenance: "editedByYou",
      fields: { fact: "Blue glass chimney" },
    });

    const listArtifacts = vi
      .fn<NonNullable<ArtifactsAssistant["listArtifacts"]>>()
      .mockResolvedValue({ items: [initial] });
    const replaceArtifactOverride = vi
      .fn<NonNullable<ArtifactsAssistant["replaceArtifactOverride"]>>()
      .mockResolvedValue(edited);
    const deleteArtifactOverride = vi
      .fn<NonNullable<ArtifactsAssistant["deleteArtifactOverride"]>>()
      .mockResolvedValue(undefined);
    const deleteArtifactEntry = vi
      .fn<NonNullable<ArtifactsAssistant["deleteArtifactEntry"]>>()
      .mockResolvedValue(undefined);
    const createDocumentSettlement = vi
      .fn<NonNullable<ArtifactsAssistant["createDocumentSettlement"]>>()
      .mockResolvedValue({ documentId: "ch-1", queued: true });

    const store = new ArtifactsStore({
      listArtifacts,
      replaceArtifactOverride,
      deleteArtifactOverride,
      deleteArtifactEntry,
      createDocumentSettlement,
    });

    store.setScope("ch-1", "book-1");
    await vi.waitFor(() => {
      expect(store.getSnapshot().entries).toHaveLength(1);
    });
    expect(listArtifacts).toHaveBeenCalledWith(
      { bookRootId: "book-1" },
      expect.any(AbortSignal),
    );

    // Switching to another document fires a chapter-settled trigger for ch-1.
    store.setScope("ch-2", "book-1");
    expect(createDocumentSettlement).toHaveBeenCalledWith("ch-1");

    // Inline save updates entry immediately to `editedByYou`.
    const saved = await store.saveOverride(initial.entryId, "Brass Lantern", {
      fact: "Blue glass chimney",
    });
    expect(saved).toBe(true);
    expect(store.getSnapshot().entries[0]?.provenance).toBe("editedByYou");
    expect(store.getSnapshot().announcement?.text).toContain("Brass Lantern");

    // Revert calls DELETE /override and refreshes from REST.
    const reverted = await store.revertOverride(initial.entryId);
    expect(reverted).toBe(true);
    expect(deleteArtifactOverride).toHaveBeenCalledWith(initial.entryId);

    // Delete removes the entry immediately.
    const deleted = await store.deleteEntry(initial.entryId);
    expect(deleted).toBe(true);
    expect(deleteArtifactEntry).toHaveBeenCalledWith(initial.entryId);
    expect(store.getSnapshot().entries).toHaveLength(0);

    // SSE artifactsUpdated refreshes matching book.
    listArtifacts.mockClear();
    store.handleArtifactsUpdated({ bookRootId: "other-book" });
    expect(listArtifacts).not.toHaveBeenCalled();
    store.handleArtifactsUpdated({ bookRootId: "book-1" });
    expect(listArtifacts).toHaveBeenCalledTimes(1);

    store.dispose();
  });

  it("skips fetches until bookRootId resolves and clears old book entries immediately on book switch or load failure", async () => {
    const book1Entry = entry({ bookRootId: "book-1", title: "Book 1 Lantern" });
    let resolveBook2: ((val: { items: ArtifactEntry[] }) => void) | null = null;
    const listArtifacts = vi
      .fn<NonNullable<ArtifactsAssistant["listArtifacts"]>>()
      .mockResolvedValueOnce({ items: [book1Entry] })
      .mockImplementationOnce(
        () =>
          new Promise<{ items: ArtifactEntry[] }>((resolve) => {
            resolveBook2 = resolve;
          }),
      )
      .mockRejectedValueOnce(new Error("network failure"));

    const store = new ArtifactsStore({ listArtifacts });

    // Before workspace tree resolves, bookRootId is null: must NOT fetch workspace-wide artifacts.
    store.setScope("ch-1", null);
    expect(listArtifacts).not.toHaveBeenCalled();
    expect(store.getSnapshot().entries).toEqual([]);

    // SSE event while bookRootId is null must also be ignored.
    store.handleArtifactsUpdated({ bookRootId: "book-1" });
    expect(listArtifacts).not.toHaveBeenCalled();

    // Resolving book-1 fetches book-1 entries.
    store.setScope("ch-1", "book-1");
    await vi.waitFor(() => {
      expect(store.getSnapshot().entries).toHaveLength(1);
    });
    expect(store.getSnapshot().entries[0]?.title).toBe("Book 1 Lantern");

    // Switching to book-2 clears book-1 entries immediately while book-2 is still loading.
    store.setScope("ch-2", "book-2");
    expect(store.getSnapshot().entries).toEqual([]);
    expect(store.getSnapshot().loading).toBe(true);
    expect(store.getSnapshot().bookRootId).toBe("book-2");

    // Resolve book-2 with empty items.
    resolveBook2!({ items: [] });
    await vi.waitFor(() => {
      expect(store.getSnapshot().loading).toBe(false);
    });

    // Switch to book-3 whose fetch fails: entries stay empty and error is reported.
    store.setScope("ch-3", "book-3");
    await vi.waitFor(() => {
      expect(store.getSnapshot().error).toBe("Could not load reference notes.");
    });
    expect(store.getSnapshot().entries).toEqual([]);

    store.dispose();
  });
});
