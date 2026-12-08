import type { Node as PMNode } from "@tiptap/pm/model";
import type { Nodes } from "mdast";
import { parseSyntax } from "./syntax";

const wordSegmenter = new Intl.Segmenter("und", { granularity: "word" });
// Matches Rust's `char::is_alphanumeric()` (`Alphabetic` | `Number`).
const hasAlphanumeric = /[\p{Alphabetic}\p{N}]/u;

/**
 * Strips leading YAML (`---`) or TOML (`+++`) frontmatter matching
 * `writer-domain`'s `strip_frontmatter` and ADR 0008's frontmatter rules.
 * Returns the input unchanged if no valid closed frontmatter block starts at index 0.
 */
export function stripFrontmatter(markdown: string): string {
  if (markdown.length < 3) return markdown;
  const fenceChar = markdown.charCodeAt(0);
  // '-' = 45, '+' = 43
  if (fenceChar !== 45 && fenceChar !== 43) return markdown;
  let fenceLen = 0;
  while (
    fenceLen < markdown.length &&
    markdown.charCodeAt(fenceLen) === fenceChar
  ) {
    fenceLen += 1;
  }
  if (fenceLen < 3) return markdown;
  let pos = fenceLen;
  while (
    pos < markdown.length &&
    (markdown.charCodeAt(pos) === 32 || markdown.charCodeAt(pos) === 9)
  ) {
    pos += 1;
  }
  const ch = markdown.charCodeAt(pos);
  if (ch === 10) {
    pos += 1;
  } else if (ch === 13) {
    pos = markdown.charCodeAt(pos + 1) === 10 ? pos + 2 : pos + 1;
  } else {
    return markdown;
  }

  while (pos < markdown.length) {
    const lineStart = pos;
    let lineEnd = pos;
    while (
      lineEnd < markdown.length &&
      markdown.charCodeAt(lineEnd) !== 10 &&
      markdown.charCodeAt(lineEnd) !== 13
    ) {
      lineEnd += 1;
    }
    let nextPos = lineEnd;
    if (lineEnd < markdown.length) {
      nextPos =
        markdown.charCodeAt(lineEnd) === 13 &&
        markdown.charCodeAt(lineEnd + 1) === 10
          ? lineEnd + 2
          : lineEnd + 1;
    }

    let run = 0;
    while (
      lineStart + run < lineEnd &&
      markdown.charCodeAt(lineStart + run) === fenceChar
    ) {
      run += 1;
    }
    if (run === fenceLen) {
      let restOk = true;
      for (let i = lineStart + run; i < lineEnd; i += 1) {
        const c = markdown.charCodeAt(i);
        if (c !== 32 && c !== 9) {
          restOk = false;
          break;
        }
      }
      if (restOk) {
        return markdown.slice(nextPos);
      }
    }
    pos = nextPos;
  }

  return markdown;
}

/**
 * Segments plain prose text into UAX #29 word tokens containing at least one
 * Unicode alphanumeric character, matching `writer-domain`.
 */
export function extractProseWordTokens(text: string): string[] {
  if (!text) return [];
  const tokens: string[] = [];
  for (const { segment } of wordSegmenter.segment(text)) {
    if (hasAlphanumeric.test(segment)) {
      tokens.push(segment);
    }
  }
  return tokens;
}

/**
 * Counts UAX #29 alphanumeric prose word tokens in plain text.
 * Uses a verified ASCII fast path when no non-ASCII characters or mid-word
 * joiners (`'`, `.`, `,`, `:`) appear, falling back to `Intl.Segmenter`
 * whenever Unicode or UAX #29 mid-letter/mid-num rules could apply.
 */
export function countProseWordsInText(text: string): number {
  const len = text.length;
  if (len === 0) return 0;

  let count = 0;
  let inRun = false;
  let hasAlnum = false;
  let fast = true;

  for (let i = 0; i < len; i += 1) {
    const code = text.charCodeAt(i);
    if (code > 127) {
      fast = false;
      break;
    }
    const isAlnum =
      (code >= 65 && code <= 90) ||
      (code >= 97 && code <= 122) ||
      (code >= 48 && code <= 57);
    if (isAlnum) {
      if (!inRun) {
        inRun = true;
        hasAlnum = true;
        count += 1;
      } else if (!hasAlnum) {
        hasAlnum = true;
        count += 1;
      }
    } else if (code === 95) {
      // '_' (ExtendNumLet) joins adjacent alphanumerics in UAX #29.
      if (!inRun) {
        inRun = true;
        hasAlnum = false;
      }
    } else if (
      (code === 39 || code === 44 || code === 46 || code === 58) &&
      inRun &&
      i + 1 < len
    ) {
      // If `'`, `,`, `.`, or `:` sits between alphanumerics, defer to Intl.Segmenter.
      const next = text.charCodeAt(i + 1);
      if (
        next > 127 ||
        (next >= 65 && next <= 90) ||
        (next >= 97 && next <= 122) ||
        (next >= 48 && next <= 57)
      ) {
        fast = false;
        break;
      }
      inRun = false;
      hasAlnum = false;
    } else {
      inRun = false;
      hasAlnum = false;
    }
  }

  if (fast) return count;

  let segCount = 0;
  for (const { segment } of wordSegmenter.segment(text)) {
    if (hasAlphanumeric.test(segment)) {
      segCount += 1;
    }
  }
  return segCount;
}

function pushSep(parts: string[]): void {
  const last = parts[parts.length - 1];
  if (last !== undefined && last.length > 0 && !/\s$/u.test(last)) {
    parts.push("\n");
  }
}

function collectMdastProse(node: Nodes, parts: string[]): void {
  switch (node.type) {
    case "text":
    case "inlineCode":
    case "code":
      parts.push(node.value);
      if (node.type === "code") pushSep(parts);
      return;
    case "break":
      pushSep(parts);
      return;
    case "image":
    case "imageReference":
      pushSep(parts);
      if (node.alt) parts.push(node.alt);
      pushSep(parts);
      return;
    case "yaml":
    case "html":
    case "thematicBreak":
    case "definition":
    case "footnoteReference":
      return;
    default: {
      if ((node as { type: string }).type === "toml") return;
      if ("children" in node && Array.isArray(node.children)) {
        for (const child of node.children) {
          collectMdastProse(child, parts);
        }
      }
      if (
        node.type === "paragraph" ||
        node.type === "heading" ||
        node.type === "blockquote" ||
        node.type === "listItem" ||
        node.type === "tableCell" ||
        node.type === "tableRow" ||
        node.type === "table" ||
        node.type === "footnoteDefinition"
      ) {
        pushSep(parts);
      }
    }
  }
}

/**
 * Extracts visible prose word tokens from Markdown following ADR 0015 and
 * `writer-domain`'s `extract_markdown_prose_tokens`.
 */
export function extractMarkdownProseTokens(
  markdown: string,
  stripLeadingFrontmatter = true,
): string[] {
  const body = stripLeadingFrontmatter ? stripFrontmatter(markdown) : markdown;
  if (!body) return [];
  const root = parseSyntax(body);
  const parts: string[] = [];
  collectMdastProse(root, parts);
  return extractProseWordTokens(parts.join(""));
}

/** Counts visible prose words in Markdown matching `writer-domain::count_markdown_prose`. */
export function countMarkdownProseWords(
  markdown: string,
  stripLeadingFrontmatter = true,
): number {
  const body = stripLeadingFrontmatter ? stripFrontmatter(markdown) : markdown;
  if (!body) return 0;
  const root = parseSyntax(body);
  const parts: string[] = [];
  collectMdastProse(root, parts);
  return countProseWordsInText(parts.join(""));
}

interface BlockWordCacheEntry {
  count: number;
  hasRaw: boolean;
  defs: string;
}

// Per-block caches keyed by immutable ProseMirror block node references so
// typing in a 1 MiB document only recounts the single edited block.
const blockWordCache = new WeakMap<PMNode, BlockWordCacheEntry>();
const leadingFrontmatterCache = new WeakMap<
  PMNode,
  { defs: string; count: number }
>();
const rawBlockDefsCache = new WeakMap<PMNode, string>();

function extractRawBlockDefinitions(block: PMNode): string {
  const cached = rawBlockDefsCache.get(block);
  if (cached !== undefined) return cached;
  const source = block.textContent;
  if (!source.includes("]:")) {
    rawBlockDefsCache.set(block, "");
    return "";
  }
  const root = parseSyntax(source);
  const defs: string[] = [];
  const walk = (n: Nodes): void => {
    if (n.type === "definition") {
      const label = (n.label ?? n.identifier).replace(/\r\n?|\n/g, " ");
      defs.push(`[${label}]: <https://example.invalid>`);
      return;
    }
    if (n.type === "footnoteDefinition") {
      const label = (n.label ?? n.identifier).replace(/\r\n?|\n/g, " ");
      defs.push(`[^${label}]: .`);
      return;
    }
    if ("children" in n && Array.isArray(n.children)) {
      for (const child of n.children) walk(child);
    }
  };
  walk(root);
  const result = defs.join("\n");
  rawBlockDefsCache.set(block, result);
  return result;
}

function collectDocumentDefinitions(doc: PMNode): string {
  let defs: string[] | null = null;
  for (let i = 0; i < doc.childCount; i += 1) {
    const child = doc.child(i);
    if (child.type.name === "rawBlock") {
      const blockDefs = extractRawBlockDefinitions(child);
      if (blockDefs) {
        if (!defs) defs = [];
        defs.push(blockDefs);
      }
    }
  }
  return defs ? defs.join("\n") : "";
}

function collectBlockProse(
  node: PMNode,
  parts: string[],
  docDefs: string,
): boolean {
  if (node.isText) {
    if (node.text) parts.push(node.text);
    return false;
  }
  const name = node.type.name;
  if (name === "hardBreak") {
    pushSep(parts);
    return false;
  }
  if (name === "horizontalRule") {
    return false;
  }
  if (name === "rawInline") {
    const source = String(node.attrs["source"] ?? "");
    if (source && !/^\[\^[^\s\]]+\]$/.test(source)) {
      const input = docDefs ? `${source}\n\n${docDefs}` : source;
      const root = parseSyntax(input);
      collectMdastProse(root, parts);
    }
    return true;
  }
  if (name === "rawBlock") {
    const source = node.textContent;
    if (source) {
      const input = docDefs ? `${source}\n\n${docDefs}` : source;
      const root = parseSyntax(input);
      collectMdastProse(root, parts);
      pushSep(parts);
    }
    return true;
  }
  let hasRaw = false;
  node.forEach((child) => {
    if (collectBlockProse(child, parts, docDefs)) {
      hasRaw = true;
    }
  });
  if (node.isBlock) {
    pushSep(parts);
  }
  return hasRaw;
}

export function extractEditorBlockProseTokens(
  block: PMNode,
  isFirstBlock: boolean,
  docDefs = "",
): string[] {
  if (block.type.name === "rawBlock") {
    const source = block.textContent;
    const withDefs = docDefs ? `${source}\n\n${docDefs}` : source;
    if (isFirstBlock) {
      const stripped = stripFrontmatter(
        source.endsWith("\n") ? source : `${source}\n`,
      );
      if (stripped.length === 0) return [];
      return extractMarkdownProseTokens(withDefs, true);
    }
    return extractMarkdownProseTokens(withDefs, false);
  }
  const parts: string[] = [];
  collectBlockProse(block, parts, docDefs);
  return extractProseWordTokens(parts.join(""));
}

function countEditorBlockWords(
  block: PMNode,
  isFirstBlock: boolean,
  docDefs: string,
): number {
  if (block.type.name === "rawBlock") {
    if (isFirstBlock) {
      const cached = leadingFrontmatterCache.get(block);
      if (cached !== undefined && cached.defs === docDefs) return cached.count;
      const source = block.textContent;
      const stripped = stripFrontmatter(
        source.endsWith("\n") ? source : `${source}\n`,
      );
      const count =
        stripped.length === 0
          ? 0
          : countMarkdownProseWords(
              docDefs ? `${source}\n\n${docDefs}` : source,
              true,
            );
      leadingFrontmatterCache.set(block, { defs: docDefs, count });
      return count;
    }
    const cached = blockWordCache.get(block);
    if (cached !== undefined && cached.defs === docDefs) return cached.count;
    const source = block.textContent;
    const count = countMarkdownProseWords(
      docDefs ? `${source}\n\n${docDefs}` : source,
      false,
    );
    blockWordCache.set(block, { count, hasRaw: true, defs: docDefs });
    return count;
  }

  const cached = blockWordCache.get(block);
  if (cached !== undefined && (!cached.hasRaw || cached.defs === docDefs)) {
    return cached.count;
  }
  const parts: string[] = [];
  const hasRaw = collectBlockProse(block, parts, docDefs);
  const count = countProseWordsInText(parts.join(""));
  blockWordCache.set(block, { count, hasRaw, defs: hasRaw ? docDefs : "" });
  return count;
}

/**
 * Counts stripped-Markdown UAX #29 prose words across an active ProseMirror
 * editor document with per-block WeakMap caching.
 */
export function countEditorProseWords(doc: PMNode): number {
  const docDefs = collectDocumentDefinitions(doc);
  let total = 0;
  for (let i = 0; i < doc.childCount; i += 1) {
    total += countEditorBlockWords(doc.child(i), i === 0, docDefs);
  }
  return total;
}
