import type { ArtifactEntry, ArtifactsUpdatedEvent } from "../api/client";
export { resolveBookRootId } from "../api/workspaceTree";
import type { Assistant } from "./conversation";
import { countWords, type LivingArtifactSummary } from "./reading";

export type ReferenceSection = "storyNotes" | "timeline";

export interface ArtifactsSnapshot {
  bookRootId: string | null;
  activeSection: ReferenceSection;
  expanded: boolean;
  entries: readonly ArtifactEntry[];
  loading: boolean;
  error: string | null;
  announcement: { id: number; text: string } | null;
}

export type ArtifactsAssistant = Pick<
  Assistant,
  | "listArtifacts"
  | "replaceArtifactOverride"
  | "deleteArtifactOverride"
  | "deleteArtifactEntry"
  | "createDocumentSettlement"
>;

// Summarizes the active book's merged Story notes and Timeline into compact
// word counts shown in Chat's reading summary above the composer (ADR 0012).
export function chatLivingArtifactSummaries(
  entries: readonly ArtifactEntry[],
): LivingArtifactSummary[] {
  const result: LivingArtifactSummary[] = [];
  const storyNotes = entries.filter((e) => e.artifactKind === "storyNotes");
  if (storyNotes.length > 0) {
    let words = 0;
    for (const e of storyNotes) {
      words += countWords(e.title) + countWords(e.category);
      for (const value of Object.values(e.fields)) {
        words += countWords(value);
      }
    }
    if (words > 0) {
      result.push({
        kind: "storyNotes",
        title: "Story notes",
        wordCount: words,
      });
    }
  }
  const timeline = entries.filter((e) => e.artifactKind === "timeline");
  if (timeline.length > 0) {
    let words = 0;
    for (const e of timeline) {
      words += countWords(e.title);
      for (const value of Object.values(e.fields)) {
        words += countWords(value);
      }
    }
    if (words > 0) {
      result.push({
        kind: "timeline",
        title: "Timeline",
        wordCount: words,
      });
    }
  }
  return result;
}

// Manages book-scoped living artifacts (`Story notes` and `Timeline`),
// `artifactsUpdated` SSE refreshes, inline `Save` (`Edited by you`),
// `Revert to extracted`, deletion suppression, full-width `Expand` state,
// and chapter-settled triggers on document switch. Owned by WorkspaceShell
// alongside ConversationStore and FindingsStore.
export class ArtifactsStore {
  private readonly assistant: ArtifactsAssistant;
  private readonly listeners = new Set<() => void>();
  private openDocumentId: string | null = null;
  private bookRootId: string | null = null;
  private activeSection: ReferenceSection = "storyNotes";
  private expanded = false;
  private entries: readonly ArtifactEntry[] = [];
  private loading = false;
  private error: string | null = null;
  private announcement: { id: number; text: string } | null = null;
  private announcementSeq = 0;
  private loadSeq = 0;
  private loadController: AbortController | null = null;
  private disposed = false;
  private snapshot: ArtifactsSnapshot;

  constructor(assistant: ArtifactsAssistant) {
    this.assistant = assistant;
    this.snapshot = this.buildSnapshot();
  }

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  getSnapshot = (): ArtifactsSnapshot => this.snapshot;

  setScope(documentId: string | null, bookRootId: string | null): void {
    const prevDocId = this.openDocumentId;
    const prevBookRoot = this.bookRootId;
    this.openDocumentId = documentId;
    this.bookRootId = bookRootId;

    // ADR 0011 / ADR 0013 chapter-settled trigger on document switch: notify
    // the service when navigating away from a previously open document.
    if (prevDocId && prevDocId !== documentId) {
      void this.notifyDocumentSettled(prevDocId);
    }

    if (prevBookRoot !== bookRootId) {
      this.loadController?.abort();
      this.loadController = null;
      this.loadSeq += 1;
      this.entries = [];
      this.error = null;
      if (bookRootId === null) {
        this.loading = false;
        this.emit();
        return;
      }
      void this.refresh();
      return;
    }

    if (bookRootId !== null && this.loadSeq === 0) {
      void this.refresh();
    }
  }

  setActiveSection(section: ReferenceSection): void {
    if (this.activeSection === section) return;
    this.activeSection = section;
    this.emit();
  }

  setExpanded(expanded: boolean): void {
    if (this.expanded === expanded) return;
    this.expanded = expanded;
    this.emit();
  }

  handleArtifactsUpdated(event: ArtifactsUpdatedEvent): void {
    if (this.bookRootId !== null && this.bookRootId === event.bookRootId) {
      void this.refresh();
    }
  }

  resyncAfterReconnect(): void {
    if (this.bookRootId !== null) {
      void this.refresh();
    }
  }

  async refresh(): Promise<void> {
    if (this.disposed || !this.assistant.listArtifacts) return;
    const targetBook = this.bookRootId;
    if (targetBook === null) {
      this.loadController?.abort();
      this.loadController = null;
      this.loadSeq += 1;
      this.entries = [];
      this.loading = false;
      this.error = null;
      this.emit();
      return;
    }

    this.loadController?.abort();
    const controller = new AbortController();
    this.loadController = controller;
    const seq = ++this.loadSeq;

    this.loading = true;
    this.error = null;
    this.emit();

    try {
      const list = await this.assistant.listArtifacts(
        { bookRootId: targetBook },
        controller.signal,
      );
      if (this.disposed || seq !== this.loadSeq) return;
      this.entries = list.items;
      this.loading = false;
      this.error = null;
      this.emit();
    } catch {
      if (this.disposed || seq !== this.loadSeq || controller.signal.aborted) {
        return;
      }
      this.loading = false;
      this.error = "Could not load reference notes.";
      this.emit();
    }
  }

  async saveOverride(
    entryId: string,
    title: string,
    fields: Record<string, string>,
  ): Promise<boolean> {
    if (this.disposed || !this.assistant.replaceArtifactOverride) return false;
    try {
      const updated = await this.assistant.replaceArtifactOverride(entryId, {
        title: title.trim(),
        fields,
      });
      if (this.disposed) return false;
      this.entries = this.entries.map((entry) =>
        entry.entryId === entryId ? updated : entry,
      );
      this.error = null;
      this.announce(
        updated.artifactKind === "timeline"
          ? `Saved changes to ${updated.title} in Timeline.`
          : `Saved changes to ${updated.title} in Story notes.`,
      );
      this.emit();
      return true;
    } catch {
      if (this.disposed) return false;
      this.error = "Could not save reference edit.";
      this.emit();
      return false;
    }
  }

  async revertOverride(entryId: string): Promise<boolean> {
    if (this.disposed || !this.assistant.deleteArtifactOverride) return false;
    try {
      await this.assistant.deleteArtifactOverride(entryId);
      if (this.disposed) return false;
      this.announce("Reverted entry to extracted value.");
      await this.refresh();
      return true;
    } catch {
      if (this.disposed) return false;
      this.error = "Could not revert entry.";
      this.emit();
      return false;
    }
  }

  async deleteEntry(entryId: string): Promise<boolean> {
    if (this.disposed || !this.assistant.deleteArtifactEntry) return false;
    try {
      await this.assistant.deleteArtifactEntry(entryId);
      if (this.disposed) return false;
      this.entries = this.entries.filter((entry) => entry.entryId !== entryId);
      this.announce("Removed entry from Reference.");
      this.emit();
      return true;
    } catch {
      if (this.disposed) return false;
      this.error = "Could not remove entry.";
      this.emit();
      return false;
    }
  }

  private async notifyDocumentSettled(documentId: string): Promise<void> {
    if (this.disposed || !this.assistant.createDocumentSettlement) return;
    try {
      await this.assistant.createDocumentSettlement(documentId);
    } catch {
      // Best-effort chapter-settled trigger; restart recovery catches missed settles.
    }
  }

  dispose(): void {
    this.disposed = true;
    this.loadController?.abort();
    this.listeners.clear();
  }

  private announce(text: string): void {
    this.announcementSeq += 1;
    this.announcement = { id: this.announcementSeq, text };
  }

  private buildSnapshot(): ArtifactsSnapshot {
    return {
      bookRootId: this.bookRootId,
      activeSection: this.activeSection,
      expanded: this.expanded,
      entries: this.entries,
      loading: this.loading,
      error: this.error,
      announcement: this.announcement,
    };
  }

  private emit(): void {
    this.snapshot = this.buildSnapshot();
    for (const listener of this.listeners) listener();
  }
}
