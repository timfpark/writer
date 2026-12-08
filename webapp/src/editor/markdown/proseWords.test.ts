import { getSchema } from "@tiptap/core";
import { describe, expect, it } from "vitest";
import parityFixturesRaw from "../../../../service/crates/writer-domain/fixtures/prose-word-count-parity.txt?raw";
import { editorExtensions } from "../extensions";
import { parseMarkdown } from "./index";
import {
  countEditorProseWords,
  countMarkdownProseWords,
  extractMarkdownProseTokens,
  stripFrontmatter,
} from "./proseWords";

interface ParityCase {
  name: string;
  expectedWords: number;
  markdown: string;
}

function loadSharedParityFixtures(): ParityCase[] {
  const lines = parityFixturesRaw.split(/\r?\n/);
  const cases: ParityCase[] = [];
  let i = 0;
  while (i < lines.length) {
    const header = lines[i] ?? "";
    if (!header) {
      i += 1;
      continue;
    }
    const match = /^=== CASE: (.+) \| WORDS: (\d+) ===$/.exec(header);
    if (!match) {
      throw new Error(`invalid fixture header at line ${i + 1}: ${header}`);
    }
    const name = match[1]!;
    const expectedWords = Number(match[2]!);
    i += 1;
    const bodyLines: string[] = [];
    while (i < lines.length && lines[i] !== "=== END ===") {
      bodyLines.push(lines[i]!);
      i += 1;
    }
    i += 1; // skip === END ===
    cases.push({ name, expectedWords, markdown: bodyLines.join("\n") });
  }
  return cases;
}

describe("stripped-Markdown prose word counting parity with writer-domain", () => {
  const cases = loadSharedParityFixtures();
  const schema = getSchema(editorExtensions());

  it("loads the shared parity fixture suite", () => {
    expect(cases.length).toBeGreaterThanOrEqual(10);
  });

  it.each(cases)(
    "matches writer-domain count for '$name'",
    ({ markdown, expectedWords }) => {
      expect(countMarkdownProseWords(markdown)).toBe(expectedWords);
      expect(extractMarkdownProseTokens(markdown).length).toBe(expectedWords);
      const { doc } = parseMarkdown(markdown, schema);
      expect(countEditorProseWords(doc)).toBe(expectedWords);
    },
  );

  it("strips only valid closed frontmatter starting at index 0", () => {
    expect(stripFrontmatter("---\ntitle: A\n---\nHello")).toBe("Hello");
    expect(stripFrontmatter("+++\ntitle = 'A'\n+++\r\nHello")).toBe("Hello");
    expect(stripFrontmatter("---\nUnclosed")).toBe("---\nUnclosed");
    expect(stripFrontmatter("Leading\n---\ntitle: A\n---\n")).toBe(
      "Leading\n---\ntitle: A\n---\n",
    );
  });
});
