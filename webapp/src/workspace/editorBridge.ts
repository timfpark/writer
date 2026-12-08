import { createContext, useContext, useSyncExternalStore } from "react";
import type { BlockKind } from "../api/client";

// Lightweight bridge between the lazily loaded DocumentEditor chunk and the
// workspace shell / assistant pane. Importing this module pulls in nothing
// from src/editor/, preserving ADR 0008's editor chunk split.

export function countWords(text: string): number {
  let count = 0;
  let inWord = false;
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    const space =
      code === 32 ||
      (code >= 9 && code <= 13) ||
      (code > 127 && /\s/.test(text[i] ?? ""));
    if (space) inWord = false;
    else if (!inWord) {
      inWord = true;
      count += 1;
    }
  }
  return count;
}

export interface EditorSelection {
  text: string;
  from: number;
  to: number;
}

export interface PassageDescriptor {
  passageId: string;
  index: number;
  sceneIndex: number;
  blockKind: BlockKind;
  text: string;
}

export type FindingUnderlineStyle = "prose" | "question" | "continuity";

export interface FindingDecorationRange {
  findingId: string;
  from: number;
  to: number;
  quote: string;
  style: FindingUnderlineStyle;
  status: "active" | "changed";
}

export type FindingMapUpdate =
  | {
      findingId: string;
      status: "active" | "changed";
      from: number;
      to: number;
    }
  | {
      findingId: string;
      status: "deleted";
    };

export interface EditorActivityReport {
  documentId: string;
  totalDocumentWords: number;
  isUserEdit: boolean;
  eligibleWordsAdded: number;
}

export interface EditorTransactionReport {
  documentId: string;
  editedPassageIds: readonly string[];
  findingUpdates: readonly FindingMapUpdate[];
}

export interface ResolvedFindingAnchor {
  from: number;
  to: number;
  sceneIndex: number;
}

export interface DocumentSnapshot {
  documentId: string;
  markdown: string;
  plainText: string;
  wordCount: number;
  // Offsets in `markdown` character coordinates for windowing long documents.
  cursorOffset: number;
  selectionOffset: number | null;
  selection: EditorSelection | null;
  version: string;
}

export interface EditorSummary {
  documentId: string;
  wordCount: number;
  cursorOffset: number;
  selection: EditorSelection | null;
  // Changes on revision change or after debounced edits so Chat can re-check
  // exact quote links and the "Document edited since this chat" banner
  // without serializing on every keystroke.
  version: string;
}

export interface EditorHandle {
  documentId: string;
  readSnapshot(): DocumentSnapshot;
  hasExactQuote(quote: string): boolean;
  highlightQuote(quote: string): boolean;
  setSelectionIgnored(ignored: boolean): void;
  readPassages(passageIds?: ReadonlySet<string>): PassageDescriptor[];
  resolveAnchor(anchor: {
    passageId: string;
    startOffset: number;
    endOffset: number;
    quote: string;
  }): ResolvedFindingAnchor | null;
  syncFindingDecorations(
    ranges: readonly FindingDecorationRange[],
    selectedFindingId: string | null,
  ): void;
  focusFindingRange(from: number, to: number, moveCaret: boolean): boolean;
}

export class EditorBridge {
  private handle: EditorHandle | null = null;
  private handleVersion = 0;
  private currentSummary: EditorSummary | null = null;
  private pendingQuoteJump: { documentId: string; quote: string } | null = null;
  private readonly quoteCache = new Map<string, boolean>();
  private readonly listeners = new Set<() => void>();
  private readonly handleListeners = new Set<
    (documentId: string | null) => void
  >();
  private readonly transactionListeners = new Set<
    (report: EditorTransactionReport) => void
  >();
  private readonly findingClickListeners = new Set<
    (documentId: string, findingId: string) => void
  >();
  private readonly activityListeners = new Set<
    (report: EditorActivityReport) => void
  >();
  private lastActivityWordCount: { documentId: string; words: number } | null =
    null;

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  onHandleChange = (
    listener: (documentId: string | null) => void,
  ): (() => void) => {
    this.handleListeners.add(listener);
    return () => this.handleListeners.delete(listener);
  };

  onTransaction = (
    listener: (report: EditorTransactionReport) => void,
  ): (() => void) => {
    this.transactionListeners.add(listener);
    return () => this.transactionListeners.delete(listener);
  };

  onFindingClick = (
    listener: (documentId: string, findingId: string) => void,
  ): (() => void) => {
    this.findingClickListeners.add(listener);
    return () => this.findingClickListeners.delete(listener);
  };

  onActivity = (
    listener: (report: EditorActivityReport) => void,
  ): (() => void) => {
    this.activityListeners.add(listener);
    if (this.lastActivityWordCount) {
      listener({
        documentId: this.lastActivityWordCount.documentId,
        totalDocumentWords: this.lastActivityWordCount.words,
        isUserEdit: false,
        eligibleWordsAdded: 0,
      });
    }
    return () => this.activityListeners.delete(listener);
  };

  reportActivity(report: EditorActivityReport): void {
    this.lastActivityWordCount = {
      documentId: report.documentId,
      words: report.totalDocumentWords,
    };
    for (const listener of this.activityListeners) listener(report);
  }

  get summary(): EditorSummary | null {
    return this.currentSummary;
  }

  // Changes whenever an editor handle registers/re-registers (such as after a
  // restore reload) or its summary version updates.
  get snapshotVersion(): string {
    return `${this.handleVersion}:${this.currentSummary?.version ?? ""}`;
  }

  get activeHandle(): EditorHandle | null {
    return this.handle;
  }

  register(handle: EditorHandle, initial?: EditorSummary): () => void {
    this.handle = handle;
    this.handleVersion += 1;
    this.quoteCache.clear();
    if (initial) {
      this.currentSummary = initial;
    }
    this.emit();
    if (
      this.pendingQuoteJump &&
      this.pendingQuoteJump.documentId === handle.documentId
    ) {
      const { quote } = this.pendingQuoteJump;
      this.pendingQuoteJump = null;
      handle.highlightQuote(quote);
    }
    for (const listener of this.handleListeners) listener(handle.documentId);
    return () => {
      if (this.handle !== handle) return;
      this.handle = null;
      this.handleVersion += 1;
      this.currentSummary = null;
      this.quoteCache.clear();
      this.emit();
      for (const listener of this.handleListeners) listener(null);
    };
  }

  updateSummary(next: EditorSummary): void {
    if (this.handle?.documentId !== next.documentId) return;
    const prev = this.currentSummary;
    if (
      prev &&
      prev.documentId === next.documentId &&
      prev.wordCount === next.wordCount &&
      prev.cursorOffset === next.cursorOffset &&
      prev.version === next.version &&
      prev.selection?.text === next.selection?.text &&
      prev.selection?.from === next.selection?.from &&
      prev.selection?.to === next.selection?.to
    ) {
      return;
    }
    if (prev?.version !== next.version) {
      this.quoteCache.clear();
    }
    this.currentSummary = next;
    this.emit();
  }

  reportTransaction(report: EditorTransactionReport): void {
    if (this.handle?.documentId !== report.documentId) return;
    this.quoteCache.clear();
    for (const listener of this.transactionListeners) listener(report);
  }

  reportFindingClick(documentId: string, findingId: string): void {
    if (this.handle?.documentId !== documentId) return;
    for (const listener of this.findingClickListeners) {
      listener(documentId, findingId);
    }
  }

  readSnapshot(documentId: string): DocumentSnapshot | null {
    if (this.handle?.documentId !== documentId) return null;
    return this.handle.readSnapshot();
  }

  hasExactQuote(documentId: string, quote: string): boolean {
    if (this.handle?.documentId !== documentId) return false;
    const cached = this.quoteCache.get(quote);
    if (cached !== undefined) return cached;
    const matched = this.handle.hasExactQuote(quote);
    this.quoteCache.set(quote, matched);
    return matched;
  }

  highlightQuote(documentId: string, quote: string): boolean {
    if (this.handle?.documentId !== documentId) {
      this.pendingQuoteJump = { documentId, quote };
      return false;
    }
    this.pendingQuoteJump = null;
    return this.handle.highlightQuote(quote);
  }

  setSelectionIgnored(documentId: string, ignored: boolean): void {
    if (this.handle?.documentId !== documentId) return;
    this.handle.setSelectionIgnored(ignored);
  }

  readPassages(
    documentId: string,
    passageIds?: ReadonlySet<string>,
  ): PassageDescriptor[] {
    if (this.handle?.documentId !== documentId) return [];
    return this.handle.readPassages(passageIds);
  }

  resolveAnchor(
    documentId: string,
    anchor: {
      passageId: string;
      startOffset: number;
      endOffset: number;
      quote: string;
    },
  ): ResolvedFindingAnchor | null {
    if (this.handle?.documentId !== documentId) return null;
    return this.handle.resolveAnchor(anchor);
  }

  syncFindingDecorations(
    documentId: string,
    ranges: readonly FindingDecorationRange[],
    selectedFindingId: string | null,
  ): void {
    if (this.handle?.documentId !== documentId) return;
    this.handle.syncFindingDecorations(ranges, selectedFindingId);
  }

  focusFindingRange(
    documentId: string,
    from: number,
    to: number,
    moveCaret: boolean,
  ): boolean {
    if (this.handle?.documentId !== documentId) return false;
    return this.handle.focusFindingRange(from, to, moveCaret);
  }

  private emit(): void {
    for (const listener of this.listeners) listener();
  }
}

export const EditorBridgeContext = createContext<EditorBridge>(
  new EditorBridge(),
);

export function useEditorBridge(): EditorBridge {
  return useContext(EditorBridgeContext);
}

export function useEditorSummary(): EditorSummary | null {
  const bridge = useEditorBridge();
  return useSyncExternalStore(bridge.subscribe, () => bridge.summary);
}
