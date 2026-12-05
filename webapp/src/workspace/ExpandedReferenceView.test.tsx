import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ArtifactEntry } from "../api/client";
import { ArtifactsStore, type ArtifactsAssistant } from "./artifacts";
import { ExpandedReferenceView } from "./ExpandedReferenceView";

afterEach(() => {
  cleanup();
});

function sampleEntry(overrides: Partial<ArtifactEntry> = {}): ArtifactEntry {
  return {
    entryId: "a".repeat(64),
    bookRootId: "book-1",
    artifactKind: "storyNotes",
    category: "object",
    title: "Brass Lantern",
    fields: { fact: "Green glass chimney" },
    provenance: "editedByYou",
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

describe("ExpandedReferenceView", () => {
  it("focuses Back to document on mount and renders error alerts on failed Save, Revert, or Delete", async () => {
    const item = sampleEntry();
    const assistant: ArtifactsAssistant = {
      listArtifacts: vi
        .fn<NonNullable<ArtifactsAssistant["listArtifacts"]>>()
        .mockResolvedValue({ items: [item] }),
      replaceArtifactOverride: vi
        .fn<NonNullable<ArtifactsAssistant["replaceArtifactOverride"]>>()
        .mockRejectedValue(new Error("save failed")),
      deleteArtifactOverride: vi
        .fn<NonNullable<ArtifactsAssistant["deleteArtifactOverride"]>>()
        .mockRejectedValue(new Error("revert failed")),
      deleteArtifactEntry: vi
        .fn<NonNullable<ArtifactsAssistant["deleteArtifactEntry"]>>()
        .mockRejectedValue(new Error("delete failed")),
    };
    const store = new ArtifactsStore(assistant);
    store.setScope("ch-1", "book-1");
    await vi.waitFor(() => {
      expect(store.getSnapshot().entries).toHaveLength(1);
    });

    const onClose = vi.fn<() => void>();
    render(
      <ExpandedReferenceView
        store={store}
        bookRootId="book-1"
        scopeTitle="Book: Novel"
        documentTitles={new Map([["ch-1", "Chapter 1"]])}
        onClose={onClose}
        onJumpToCitation={vi.fn<(documentId: string, quote: string) => void>()}
      />,
    );

    const backButton = screen.getByRole("button", { name: "Back to document" });
    expect(document.activeElement).toBe(backButton);

    // Failed Delete surfaces an accessible alert in the expanded view.
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect((await screen.findByRole("alert")).textContent).toContain(
      "Could not remove entry.",
    );

    // Failed Revert surfaces an accessible alert in the expanded view.
    fireEvent.click(
      screen.getByRole("button", { name: "Revert to extracted" }),
    );
    expect((await screen.findByRole("alert")).textContent).toContain(
      "Could not revert entry.",
    );

    // Failed Save surfaces an accessible alert and keeps edit mode open.
    fireEvent.click(screen.getByRole("button", { name: "Edit" }));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect((await screen.findByRole("alert")).textContent).toContain(
      "Could not save reference edit.",
    );

    store.dispose();
  });
});
