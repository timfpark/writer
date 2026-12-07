import { describe, expect, it } from "vitest";
import { diffMarkdown } from "./historyDiff";

describe("diffMarkdown", () => {
  it("reports no changes for identical documents", () => {
    const diff = diffMarkdown(
      "First line.\n\nSecond line.\n",
      "First line.\n\nSecond line.\n",
    );
    expect(diff.changed).toBe(false);
    expect(diff.addedLines).toBe(0);
    expect(diff.removedLines).toBe(0);
    expect(diff.lines.every((line) => line.kind === "equal")).toBe(true);
  });

  it("handles empty to non-empty and non-empty to empty", () => {
    const added = diffMarkdown("", "One\nTwo\n");
    expect(added.changed).toBe(true);
    expect(added.addedLines).toBe(2);
    expect(added.removedLines).toBe(0);

    const removed = diffMarkdown("One\nTwo\n", "");
    expect(removed.changed).toBe(true);
    expect(removed.addedLines).toBe(0);
    expect(removed.removedLines).toBe(2);
  });

  it("highlights inline word changes on modified prose lines", () => {
    const diff = diffMarkdown(
      "The lantern burned low by the quay.\n",
      "The lantern burned bright by the quay.\n",
    );
    expect(diff.changed).toBe(true);
    expect(diff.removedLines).toBe(1);
    expect(diff.addedLines).toBe(1);

    expect(diff.lines[0]).toMatchObject({
      kind: "removed",
      segments: [
        { kind: "equal", text: "The lantern burned " },
        { kind: "removed", text: "low" },
        { kind: "equal", text: " by the quay." },
      ],
    });
    expect(diff.lines[1]).toMatchObject({
      kind: "added",
      segments: [
        { kind: "equal", text: "The lantern burned " },
        { kind: "added", text: "bright" },
        { kind: "equal", text: " by the quay." },
      ],
    });
  });

  it("normalizes CRLF line endings cleanly", () => {
    const diff = diffMarkdown("Alpha\r\nBeta\r\n", "Alpha\nBeta\n");
    expect(diff.changed).toBe(false);
  });

  it("handles large diffs without stalling", () => {
    const before = Array.from({ length: 1200 }, (_, i) => `Old line ${i}`).join(
      "\n",
    );
    const after = Array.from({ length: 1200 }, (_, i) => `New line ${i}`).join(
      "\n",
    );
    const diff = diffMarkdown(before, after);
    expect(diff.changed).toBe(true);
    expect(diff.simplified).toBe(true);
    expect(diff.removedLines).toBe(1200);
    expect(diff.addedLines).toBe(1200);
  });

  it("diffs large documents with scattered edits minimally using Myers", () => {
    const beforeLines = Array.from(
      { length: 1000 },
      (_, i) => `Paragraph ${i}.`,
    );
    const afterLines = [...beforeLines];
    afterLines[5] = "Paragraph 5 revised.";
    afterLines[990] = "Paragraph 990 revised.";

    const diff = diffMarkdown(beforeLines.join("\n"), afterLines.join("\n"));
    expect(diff.changed).toBe(true);
    expect(diff.simplified).toBe(false);
    expect(diff.removedLines).toBe(2);
    expect(diff.addedLines).toBe(2);
  });

  it("skips inline highlights when paired lines share only whitespace", () => {
    const diff = diffMarkdown("Alpha beta gamma.\n", "One two three.\n");
    expect(diff.changed).toBe(true);
    expect(diff.lines[0]).toMatchObject({
      kind: "removed",
      text: "Alpha beta gamma.",
    });
    expect(
      diff.lines[0]?.kind === "removed" ? diff.lines[0].segments : "wrong",
    ).toBeUndefined();
    expect(
      diff.lines[1]?.kind === "added" ? diff.lines[1].segments : "wrong",
    ).toBeUndefined();
  });
});
