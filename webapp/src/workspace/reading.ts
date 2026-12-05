// Pure helpers for ADR 0012's 19,000-word reading assembly and advice-only
// reply parsing (verbatim quote links and brief italicized alternatives).

import type { ReadingScope } from "../api/client";
import { countWords } from "./editorBridge";

export { countWords };

export interface ReadingHistoryMessage {
  role: "writer" | "assistant";
  text: string;
}

export const READING_LIMIT_WORDS = 19_000;
export const MAX_HISTORY_MESSAGES = 200;

function isSpaceAt(text: string, index: number): boolean {
  const code = text.charCodeAt(index);
  if (code <= 32) {
    return (
      code === 32 ||
      code === 9 ||
      code === 10 ||
      code === 13 ||
      code === 12 ||
      code === 11
    );
  }
  return /\s/.test(text[index] ?? "");
}

export function formatWords(count: number): string {
  const formatted = count.toLocaleString("en-US");
  return count === 1 ? `${formatted} word` : `${formatted} words`;
}

const scopeLabels: Record<ReadingScope, string> = {
  whole: "whole",
  aroundSelection: "around selection",
  aroundCursor: "around cursor",
};

export function scopeLabel(scope: ReadingScope): string {
  return scopeLabels[scope];
}

// Extracts at most `maxWords` words centered around `focusOffset` in `text`,
// snapped cleanly to word boundaries, scanning only around `focusOffset` so a
// 1 MiB document never allocates a full-document word array.
export function windowAroundOffset(
  text: string,
  focusOffset: number,
  maxWords: number,
): string {
  if (maxWords <= 0 || !text) return "";
  const clamped = Math.max(0, Math.min(focusOffset, text.length));

  // Snap focus to the start of the word containing or following `clamped`.
  let anchor = clamped;
  while (anchor > 0 && !isSpaceAt(text, anchor - 1)) {
    anchor -= 1;
  }

  const half = Math.floor(maxWords / 2);

  // Scan up to `half` words backward from `anchor`.
  let start = anchor;
  let backCount = 0;
  let pos = anchor;
  while (pos > 0 && backCount < half) {
    while (pos > 0 && isSpaceAt(text, pos - 1)) pos -= 1;
    if (pos === 0) break;
    while (pos > 0 && !isSpaceAt(text, pos - 1)) pos -= 1;
    start = pos;
    backCount += 1;
  }

  // Scan forward from `start` until we have `maxWords` words (or reach EOF).
  let end = start;
  let forwardCount = 0;
  let i = start;
  while (i < text.length && forwardCount < maxWords) {
    while (i < text.length && isSpaceAt(text, i)) i += 1;
    if (i >= text.length) break;
    while (i < text.length && !isSpaceAt(text, i)) i += 1;
    end = i;
    forwardCount += 1;
  }

  // If we hit EOF before `maxWords`, extend backward from `start` so the
  // window still holds up to `maxWords` words near the end of the document.
  pos = start;
  while (pos > 0 && forwardCount < maxWords) {
    while (pos > 0 && isSpaceAt(text, pos - 1)) pos -= 1;
    if (pos === 0) break;
    while (pos > 0 && !isSpaceAt(text, pos - 1)) pos -= 1;
    start = pos;
    forwardCount += 1;
  }

  // Trim any leading whitespace if anchor started inside leading spaces.
  while (start < end && isSpaceAt(text, start)) start += 1;
  return text.slice(start, end);
}

export interface ContextDocEntry {
  documentId: string;
  title: string;
  markdown: string;
  wordCount: number;
}

export interface LivingArtifactSummary {
  kind: string;
  title: string;
  wordCount: number;
}

export interface ReadingPlan {
  documentId: string;
  documentTitle: string;
  documentScope: ReadingScope;
  documentText: string;
  documentWordCount: number;
  fullDocumentWordCount: number;
  selection: string | null;
  artifacts: readonly LivingArtifactSummary[];
  contextDocuments: readonly ContextDocEntry[];
  history: readonly ReadingHistoryMessage[];
  droppedHistoryTurns: number;
  totalWords: number;
  remainingContextWords: number;
  summaryLabel: string;
}

// Finds the occurrence of `needle` (or its first non-empty line when `needle`
// spans multiple paragraphs) in `haystack` closest to `hintOffset`.
function findNearestOccurrence(
  haystack: string,
  needle: string,
  hintOffset: number,
): number | null {
  const findBest = (target: string): number | null => {
    if (!target) return null;
    let best: number | null = null;
    let bestDist = Infinity;
    let searchFrom = 0;
    while (searchFrom <= haystack.length) {
      const idx = haystack.indexOf(target, searchFrom);
      if (idx === -1) break;
      const dist = Math.abs(idx - hintOffset);
      if (dist < bestDist) {
        best = idx;
        bestDist = dist;
      }
      searchFrom = idx + 1;
    }
    return best;
  };

  const exact = findBest(needle);
  if (exact !== null) return exact;
  const firstLine = needle
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find((line) => line.length > 0);
  if (firstLine && firstLine !== needle) {
    return findBest(firstLine);
  }
  return null;
}

// Builds ADR 0012's reading plan before a turn is sent so the composer shows
// what the next turn will read and `What it read` keeps the exact text read.
export function buildReadingPlan(input: {
  documentId: string;
  documentTitle: string;
  markdown: string;
  selection: string | null;
  cursorOffset: number;
  selectionOffset?: number | null;
  artifacts?: readonly LivingArtifactSummary[];
  contextDocuments: readonly ContextDocEntry[];
  history: readonly ReadingHistoryMessage[];
}): ReadingPlan {
  const fullDocumentWordCount = countWords(input.markdown);
  const trimmedSelection = input.selection?.trim() || null;

  let documentScope: ReadingScope = "whole";
  let documentText = input.markdown;
  if (fullDocumentWordCount > READING_LIMIT_WORDS) {
    if (trimmedSelection) {
      documentScope = "aroundSelection";
      const hint = input.selectionOffset ?? input.cursorOffset;
      const found = findNearestOccurrence(
        input.markdown,
        trimmedSelection,
        hint,
      );
      const focus = found ?? hint;
      documentText = windowAroundOffset(
        input.markdown,
        focus,
        READING_LIMIT_WORDS,
      );
    } else {
      documentScope = "aroundCursor";
      documentText = windowAroundOffset(
        input.markdown,
        input.cursorOffset,
        READING_LIMIT_WORDS,
      );
    }
  }

  const documentWordCount = countWords(documentText);
  let usedWords = documentWordCount;

  const includedArtifacts: LivingArtifactSummary[] = [];
  for (const artifact of input.artifacts ?? []) {
    if (artifact.wordCount <= 0) continue;
    if (usedWords + artifact.wordCount <= READING_LIMIT_WORDS) {
      usedWords += artifact.wordCount;
      includedArtifacts.push(artifact);
    }
  }

  const includedContext: ContextDocEntry[] = [];
  for (const doc of input.contextDocuments) {
    if (doc.documentId === input.documentId) continue;
    if (usedWords + doc.wordCount <= READING_LIMIT_WORDS) {
      usedWords += doc.wordCount;
      includedContext.push(doc);
    }
  }

  // Keep the newest history turns that fit inside both the word budget and the
  // service's per-request message limit.
  const historyBudget = Math.max(0, READING_LIMIT_WORDS - usedWords);
  const keptReversed: ReadingHistoryMessage[] = [];
  let historyWords = 0;
  for (let i = input.history.length - 1; i >= 0; i -= 1) {
    if (keptReversed.length >= MAX_HISTORY_MESSAGES) break;
    const entry = input.history[i];
    if (!entry) continue;
    const words = countWords(entry.text);
    if (historyWords + words <= historyBudget) {
      historyWords += words;
      keptReversed.push(entry);
    } else {
      break;
    }
  }
  keptReversed.reverse();
  const droppedHistoryTurns = input.history.length - keptReversed.length;

  const totalWords = usedWords + historyWords;
  const remainingContextWords = Math.max(0, READING_LIMIT_WORDS - usedWords);
  const artifactLabels = includedArtifacts.map((a) => a.title);
  const summaryParts = [
    input.documentTitle,
    scopeLabel(documentScope),
    ...artifactLabels,
    formatWords(totalWords),
  ];
  const summaryLabel = summaryParts.join(" · ");

  return {
    documentId: input.documentId,
    documentTitle: input.documentTitle,
    documentScope,
    documentText,
    documentWordCount,
    fullDocumentWordCount,
    selection: trimmedSelection,
    artifacts: includedArtifacts,
    contextDocuments: includedContext,
    history: keptReversed,
    droppedHistoryTurns,
    totalWords,
    remainingContextWords,
    summaryLabel,
  };
}

export type ReplyInlineSegment =
  | { kind: "text"; text: string }
  | { kind: "quote"; text: string }
  | { kind: "italic"; text: string };

// Splits one reply paragraph into plain text, double-quoted passages, and
// italicized alternatives so exact quotes of the current document link to
// their passages while changed quotes remain plain.
export function parseReplyInline(text: string): ReplyInlineSegment[] {
  const segments: ReplyInlineSegment[] = [];
  const pattern = /"([^"\n]+)"|\*([^*\n]+)\*/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      segments.push({
        kind: "text",
        text: text.slice(lastIndex, match.index),
      });
    }
    if (match[1] !== undefined) {
      segments.push({ kind: "quote", text: match[1] });
    } else if (match[2] !== undefined) {
      segments.push({ kind: "italic", text: match[2] });
    }
    lastIndex = pattern.lastIndex;
  }
  if (lastIndex < text.length) {
    segments.push({ kind: "text", text: text.slice(lastIndex) });
  }
  return segments;
}

// Pure-JS SHA-256 fallback used only when Web Crypto (`crypto.subtle`) is
// unavailable (for example on a non-loopback plain HTTP origin).
const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1,
  0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
  0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
  0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147,
  0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
  0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
  0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
  0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
  0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

function rotr(value: number, bits: number): number {
  return (value >>> bits) | (value << (32 - bits));
}

export function sha256FallbackHex(bytes: Uint8Array): string {
  const bitLen = bytes.length * 8;
  const paddedLen = Math.ceil((bytes.length + 9) / 64) * 64;
  const padded = new Uint8Array(paddedLen);
  padded.set(bytes);
  padded[bytes.length] = 0x80;
  const view = new DataView(padded.buffer);
  view.setUint32(paddedLen - 8, Math.floor(bitLen / 0x100000000), false);
  view.setUint32(paddedLen - 4, bitLen >>> 0, false);

  let h0 = 0x6a09e667;
  let h1 = 0xbb67ae85;
  let h2 = 0x3c6ef372;
  let h3 = 0xa54ff53a;
  let h4 = 0x510e527f;
  let h5 = 0x9b05688c;
  let h6 = 0x1f83d9ab;
  let h7 = 0x5be0cd19;

  const w = new Uint32Array(64);
  for (let offset = 0; offset < paddedLen; offset += 64) {
    for (let i = 0; i < 16; i += 1) {
      w[i] = view.getUint32(offset + i * 4, false);
    }
    for (let i = 16; i < 64; i += 1) {
      const w15 = w[i - 15] ?? 0;
      const w2 = w[i - 2] ?? 0;
      const s0 = rotr(w15, 7) ^ rotr(w15, 18) ^ (w15 >>> 3);
      const s1 = rotr(w2, 17) ^ rotr(w2, 19) ^ (w2 >>> 10);
      w[i] = ((w[i - 16] ?? 0) + s0 + (w[i - 7] ?? 0) + s1) >>> 0;
    }

    let a = h0;
    let b = h1;
    let c = h2;
    let d = h3;
    let e = h4;
    let f = h5;
    let g = h6;
    let h = h7;

    for (let i = 0; i < 64; i += 1) {
      const s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
      const ch = (e & f) ^ (~e & g);
      const temp1 = (h + s1 + ch + (SHA256_K[i] ?? 0) + (w[i] ?? 0)) >>> 0;
      const s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const temp2 = (s0 + maj) >>> 0;

      h = g;
      g = f;
      f = e;
      e = (d + temp1) >>> 0;
      d = c;
      c = b;
      b = a;
      a = (temp1 + temp2) >>> 0;
    }

    h0 = (h0 + a) >>> 0;
    h1 = (h1 + b) >>> 0;
    h2 = (h2 + c) >>> 0;
    h3 = (h3 + d) >>> 0;
    h4 = (h4 + e) >>> 0;
    h5 = (h5 + f) >>> 0;
    h6 = (h6 + g) >>> 0;
    h7 = (h7 + h) >>> 0;
  }

  return [h0, h1, h2, h3, h4, h5, h6, h7]
    .map((word) => word.toString(16).padStart(8, "0"))
    .join("");
}

// Computes the full 64-character lowercase SHA-256 hex digest of UTF-8 text,
// matching ADR 0014's `snapshotId` and `lastTurnDraftSnapshotId`.
export async function sha256Hex(text: string): Promise<string> {
  const bytes = new TextEncoder().encode(text);
  if (globalThis.crypto?.subtle) {
    const digest = await globalThis.crypto.subtle.digest("SHA-256", bytes);
    return Array.from(new Uint8Array(digest), (byte) =>
      byte.toString(16).padStart(2, "0"),
    ).join("");
  }
  return sha256FallbackHex(bytes);
}
