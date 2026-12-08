import { Editor, Extension } from "@tiptap/core";
import { describe, expect, it } from "vitest";
import {
  computeEligibleWordsForComposition,
  createActivityPlugin,
  type EditorActivityEvent,
} from "./activityPlugin";
import { editorExtensions } from "./extensions";

function createTestEditor(initialContent = "") {
  const events: EditorActivityEvent[] = [];
  const editor = new Editor({
    extensions: [
      ...editorExtensions(),
      Extension.create({
        name: "writerActivityTracking",
        priority: 50,
        addProseMirrorPlugins() {
          return [createActivityPlugin((event) => events.push(event))];
        },
      }),
    ],
    content: initialContent,
  });
  return {
    editor,
    events,
    totalEligible: () =>
      events.reduce((sum, e) => sum + e.eligibleWordsAdded, 0),
    lastDocWords: () => events[events.length - 1]?.totalDocumentWords ?? 0,
  };
}

describe("editor activity word provenance", () => {
  it("counts typing 'hello' character by character once, and replacing it with 'goodbye' as one more word", () => {
    const { editor, totalEligible, lastDocWords } = createTestEditor("<p></p>");

    for (const ch of "hello") {
      editor.view.dispatch(editor.state.tr.insertText(ch));
    }
    expect(totalEligible()).toBe(1);
    expect(lastDocWords()).toBe(1);

    // Select "hello" (positions 1..6 in <p>hello</p>) and type "goodbye" char by char.
    editor.view.dispatch(editor.state.tr.insertText("g", 1, 6));
    for (const ch of "oodbye") {
      editor.view.dispatch(editor.state.tr.insertText(ch));
    }
    expect(totalEligible()).toBe(2);
    expect(lastDocWords()).toBe(1);
    editor.destroy();
  });

  it("never decreases daily credit on deletion (500 added then 200 deleted reports 500)", () => {
    const { editor, totalEligible, lastDocWords } = createTestEditor("<p></p>");

    const words500 = Array.from({ length: 500 }, (_, i) => `word${i}`).join(
      " ",
    );
    editor.view.dispatch(editor.state.tr.insertText(words500));
    expect(totalEligible()).toBe(500);
    expect(lastDocWords()).toBe(500);

    // Delete the last 200 words.
    const remaining300 = Array.from({ length: 300 }, (_, i) => `word${i}`).join(
      " ",
    );
    const end = editor.state.doc.content.size - 1;
    editor.view.dispatch(editor.state.tr.delete(1 + remaining300.length, end));
    expect(totalEligible()).toBe(500);
    expect(lastDocWords()).toBe(300);
    editor.destroy();
  });

  it("excludes pasted text, drop, undo/redo, and programmatic edits while preserving provenance for later typing", () => {
    const { editor, events, totalEligible, lastDocWords } =
      createTestEditor("<p></p>");

    // Paste 4 words -> 0 daily credit, 4 document words, still establishes user edit for active time.
    editor.view.dispatch(
      editor.state.tr
        .insertText("The quick brown fox")
        .setMeta("paste", true)
        .setMeta("uiEvent", "paste"),
    );
    expect(totalEligible()).toBe(0);
    expect(lastDocWords()).toBe(4);
    expect(events[events.length - 1]?.isUserEdit).toBe(true);

    // Typing after paste credits only the newly typed word ("jumps"), not the pasted passage.
    for (const ch of " jumps") {
      editor.view.dispatch(editor.state.tr.insertText(ch));
    }
    expect(totalEligible()).toBe(1);
    expect(lastDocWords()).toBe(5);

    // Drag-and-drop earns 0 daily credit.
    editor.view.dispatch(
      editor.state.tr.insertText(" dropped").setMeta("uiEvent", "drop"),
    );
    expect(totalEligible()).toBe(1);
    expect(lastDocWords()).toBe(6);

    // Real undo / redo earn 0 daily credit.
    expect(editor.commands.undo()).toBe(true);
    expect(totalEligible()).toBe(1);
    expect(editor.commands.redo()).toBe(true);
    expect(totalEligible()).toBe(1);
    expect(lastDocWords()).toBe(6);

    // Programmatic insertion earns 0 daily credit and does not count as user edit.
    editor.view.dispatch(
      editor.state.tr
        .insertText(" generated")
        .setMeta("writer:programmatic", true),
    );
    expect(totalEligible()).toBe(1);
    expect(lastDocWords()).toBe(7);
    expect(events[events.length - 1]?.isUserEdit).toBe(false);

    editor.destroy();
  });

  it("does not double-count words when an inline mark input rule replaces delimiters", () => {
    const { editor, totalEligible, lastDocWords } = createTestEditor("<p></p>");

    // Type "*hello" -> 1 word.
    for (const ch of "*hello") {
      editor.view.dispatch(editor.state.tr.insertText(ch));
    }
    expect(totalEligible()).toBe(1);

    // Simulate input rule replacing "*hello" with italic "hello".
    const italic = editor.schema.marks["italic"]!.create();
    editor.view.dispatch(
      editor.state.tr.replaceWith(1, 7, editor.schema.text("hello", [italic])),
    );
    expect(totalEligible()).toBe(1);
    expect(lastDocWords()).toBe(1);
    editor.destroy();
  });

  it("credits IME composition once on settlement and counts whole-word replacement once", () => {
    const { editor } = createTestEditor("<p>hello</p>");
    const preDoc = editor.state.doc;

    // Appending a new composed word.
    const appendedTr = editor.state.tr.insertText(" world", 6);
    expect(
      computeEligibleWordsForComposition(preDoc, appendedTr.doc, 6, 6, 12),
    ).toBe(1);

    // Replacing selected "hello" (1..6) via IME composition.
    const replacedTr = editor.state.tr.insertText("café", 1, 6);
    expect(
      computeEligibleWordsForComposition(preDoc, replacedTr.doc, 1, 6, 5),
    ).toBe(1);

    editor.destroy();
  });
});
