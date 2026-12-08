import type { Editor } from "@tiptap/core";
import type { Node as PMNode } from "@tiptap/pm/model";
import { Plugin, PluginKey, type Transaction } from "@tiptap/pm/state";
import type { EditorView } from "@tiptap/pm/view";
import type { EditorBridge } from "../workspace/editorBridge";
import {
  computeEligibleWordsForComposition,
  computeEligibleWordsForTransaction,
} from "./activityAnalyzer";
import { countEditorProseWords } from "./markdown/proseWords";

export { countEditorProseWords, computeEligibleWordsForComposition };

export interface EditorActivityEvent {
  totalDocumentWords: number;
  isUserEdit: boolean;
  eligibleWordsAdded: number;
}

export const activityPluginKey = new PluginKey("writerActivity");

const INELIGIBLE_INPUT_TYPES = new Set([
  "insertFromPaste",
  "insertFromPasteAsQuotation",
  "insertFromYank",
  "insertFromDrop",
  "deleteByDrag",
  "historyUndo",
  "historyRedo",
]);

export function isIneligibleTransaction(
  tr: Transaction,
  recentIneligibleInput: boolean,
): boolean {
  if (tr.getMeta("writer:programmatic") === true) return true;
  if (tr.getMeta("history$") !== undefined) return true;
  if (tr.getMeta("paste") === true) return true;
  const uiEvent: unknown = tr.getMeta("uiEvent");
  if (uiEvent === "paste" || uiEvent === "drop") return true;
  if (recentIneligibleInput) return true;
  return false;
}

interface ProvenanceTracker {
  handlePaste: () => void;
  handleDrop: () => void;
  handleBeforeInput: (inputType: string) => void;
  handleCompositionStart: (view: EditorView) => void;
  handleCompositionEnd: () => void;
  handleTransactions: (
    transactions: readonly Transaction[],
    oldDoc: PMNode,
    newDoc: PMNode,
    view: EditorView | null,
  ) => void;
  destroy: () => void;
}

function createProvenanceTracker(
  onActivity: (event: EditorActivityEvent) => void,
): ProvenanceTracker {
  let composing = false;
  let preCompDoc: PMNode | null = null;
  let preCompFrom = 0;
  let preCompTo = 0;
  let settleTimer: ReturnType<typeof setTimeout> | null = null;
  let recentIneligibleInput = false;
  let ineligibleResetTimer: ReturnType<typeof setTimeout> | null = null;
  let currentView: EditorView | null = null;

  const markRecentIneligible = () => {
    recentIneligibleInput = true;
    if (ineligibleResetTimer !== null) clearTimeout(ineligibleResetTimer);
    ineligibleResetTimer = setTimeout(() => {
      ineligibleResetTimer = null;
      recentIneligibleInput = false;
    }, 50);
  };

  const settleComposition = () => {
    if (settleTimer !== null) {
      clearTimeout(settleTimer);
      settleTimer = null;
    }
    if (!composing || !preCompDoc || !currentView) {
      composing = false;
      preCompDoc = null;
      return;
    }
    const baselineDoc = preCompDoc;
    const from = preCompFrom;
    const to = preCompTo;
    composing = false;
    preCompDoc = null;
    const postDoc = currentView.state.doc;
    if (postDoc === baselineDoc) return;
    onActivity({
      totalDocumentWords: countEditorProseWords(postDoc),
      isUserEdit: true,
      eligibleWordsAdded: computeEligibleWordsForComposition(
        baselineDoc,
        postDoc,
        from,
        to,
        currentView.state.selection.to,
      ),
    });
  };

  return {
    handlePaste: markRecentIneligible,
    handleDrop: markRecentIneligible,
    handleBeforeInput(inputType) {
      if (INELIGIBLE_INPUT_TYPES.has(inputType)) {
        markRecentIneligible();
      } else {
        recentIneligibleInput = false;
      }
    },
    handleCompositionStart(view) {
      currentView = view;
      if (settleTimer !== null) {
        clearTimeout(settleTimer);
        settleTimer = null;
      }
      composing = true;
      preCompDoc = view.state.doc;
      preCompFrom = view.state.selection.from;
      preCompTo = view.state.selection.to;
    },
    handleCompositionEnd() {
      if (!composing) return;
      if (settleTimer !== null) clearTimeout(settleTimer);
      settleTimer = setTimeout(settleComposition, 0);
    },
    handleTransactions(transactions, oldDoc, newDoc, view) {
      if (view) currentView = view;
      const docChanging = transactions.filter((tr) => tr.docChanged);
      if (docChanging.length === 0) return;

      const isProgrammatic = docChanging.every(
        (tr) => tr.getMeta("writer:programmatic") === true,
      );
      const totalDocumentWords = countEditorProseWords(newDoc);
      const recentIneligible = recentIneligibleInput;
      recentIneligibleInput = false;

      if (isProgrammatic) {
        onActivity({
          totalDocumentWords,
          isUserEdit: false,
          eligibleWordsAdded: 0,
        });
        return;
      }

      if (composing || currentView?.composing) {
        onActivity({
          totalDocumentWords,
          isUserEdit: true,
          eligibleWordsAdded: 0,
        });
        return;
      }

      let eligibleWordsAdded = 0;
      let prevDoc = oldDoc;
      for (const tr of docChanging) {
        const nextDoc = tr.doc;
        if (!isIneligibleTransaction(tr, recentIneligible)) {
          eligibleWordsAdded += computeEligibleWordsForTransaction(
            prevDoc,
            nextDoc,
            tr,
          );
        }
        prevDoc = nextDoc;
      }

      onActivity({
        totalDocumentWords,
        isUserEdit: true,
        eligibleWordsAdded,
      });
    },
    destroy() {
      if (settleTimer !== null) {
        clearTimeout(settleTimer);
        settleTimer = null;
      }
      if (ineligibleResetTimer !== null) {
        clearTimeout(ineligibleResetTimer);
        ineligibleResetTimer = null;
      }
      currentView = null;
    },
  };
}

export function createActivityPlugin(
  onActivity: (event: EditorActivityEvent) => void,
): Plugin {
  const tracker = createProvenanceTracker(onActivity);
  let currentView: EditorView | null = null;
  return new Plugin({
    key: activityPluginKey,
    view(view) {
      currentView = view;
      return {
        destroy() {
          tracker.destroy();
          currentView = null;
        },
      };
    },
    props: {
      handleDOMEvents: {
        paste() {
          tracker.handlePaste();
          return false;
        },
        drop() {
          tracker.handleDrop();
          return false;
        },
        beforeinput(_view, event) {
          tracker.handleBeforeInput(event.inputType);
          return false;
        },
        compositionstart(view) {
          tracker.handleCompositionStart(view);
          return false;
        },
        compositionend() {
          tracker.handleCompositionEnd();
          return false;
        },
      },
    },
    appendTransaction(transactions, oldState, newState) {
      tracker.handleTransactions(
        transactions,
        oldState.doc,
        newState.doc,
        currentView,
      );
      return null;
    },
  });
}

/**
 * Attaches live word counting and provenance tracking directly through Tiptap's
 * transaction events and DOM listeners so no ProseMirror state reconfiguration
 * runs on large manuscripts.
 */
export default function attachActivityPlugin(
  editor: Editor,
  documentId: string,
  bridge: EditorBridge,
  version: string,
): () => void {
  const tracker = createProvenanceTracker((event) =>
    bridge.reportActivity({ documentId, ...event }),
  );
  const dom = editor.view.dom;
  const onPaste = () => tracker.handlePaste();
  const onDrop = () => tracker.handleDrop();
  const onBeforeInput = (event: Event) => {
    const inputType =
      "inputType" in event && typeof event.inputType === "string"
        ? event.inputType
        : "";
    tracker.handleBeforeInput(inputType);
  };
  const onCompStart = () => {
    if (!editor.isDestroyed) tracker.handleCompositionStart(editor.view);
  };
  const onCompEnd = () => tracker.handleCompositionEnd();
  const onTransaction = ({ transaction }: { transaction: Transaction }) => {
    if (!transaction.docChanged || editor.isDestroyed) return;
    const oldDoc = transaction.docs[0] ?? transaction.doc;
    tracker.handleTransactions(
      [transaction],
      oldDoc,
      transaction.doc,
      editor.view,
    );
  };

  dom.addEventListener("paste", onPaste, true);
  dom.addEventListener("drop", onDrop, true);
  dom.addEventListener("beforeinput", onBeforeInput, true);
  dom.addEventListener("compositionstart", onCompStart, true);
  dom.addEventListener("compositionend", onCompEnd, true);
  editor.on("transaction", onTransaction);

  // Defer the initial word count past the first editable paint frame.
  const timer = setTimeout(() => {
    if (editor.isDestroyed) return;
    const words = countEditorProseWords(editor.state.doc);
    const { from, to, empty } = editor.state.selection;
    const text = empty
      ? ""
      : editor.state.doc.textBetween(from, to, "\n").trim();
    bridge.updateSummary({
      documentId,
      wordCount: words,
      cursorOffset: 0,
      selection: text ? { text, from, to } : null,
      version,
    });
    bridge.reportActivity({
      documentId,
      totalDocumentWords: words,
      isUserEdit: false,
      eligibleWordsAdded: 0,
    });
  }, 0);

  return () => {
    clearTimeout(timer);
    dom.removeEventListener("paste", onPaste, true);
    dom.removeEventListener("drop", onDrop, true);
    dom.removeEventListener("beforeinput", onBeforeInput, true);
    dom.removeEventListener("compositionstart", onCompStart, true);
    dom.removeEventListener("compositionend", onCompEnd, true);
    editor.off("transaction", onTransaction);
    tracker.destroy();
  };
}
