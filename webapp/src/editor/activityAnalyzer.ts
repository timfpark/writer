import type { Node as PMNode, Slice } from "@tiptap/pm/model";
import type { Transaction } from "@tiptap/pm/state";
import {
  countEditorProseWords,
  extractProseWordTokens,
} from "./markdown/proseWords";

interface ReplaceLikeStep {
  from: number;
  to: number;
  slice: Slice;
}

function isReplaceStep(step: unknown): step is ReplaceLikeStep {
  return (
    typeof step === "object" &&
    step !== null &&
    "from" in step &&
    "to" in step &&
    "slice" in step &&
    typeof step.from === "number" &&
    typeof step.to === "number" &&
    step.slice !== null &&
    typeof step.slice === "object"
  );
}

const wordChar = /[\p{Alphabetic}\p{N}]/u;

function isWordChar(ch: string): boolean {
  return ch.length > 0 && wordChar.test(ch);
}

function charBeforeInBlock(doc: PMNode, pos: number): string {
  if (pos <= 0 || pos > doc.content.size) return "";
  const $pos = doc.resolve(pos);
  if ($pos.parentOffset <= 0) return "";
  return doc.textBetween(pos - 1, pos, "");
}

function charAfterInBlock(doc: PMNode, pos: number): string {
  if (pos < 0 || pos >= doc.content.size) return "";
  const $pos = doc.resolve(pos);
  if ($pos.parentOffset >= $pos.parent.content.size) return "";
  return doc.textBetween(pos, pos + 1, "");
}

function lcsLength(a: readonly string[], b: readonly string[]): number {
  if (a.length === 0 || b.length === 0) return 0;
  if (a.length * b.length > 100_000) {
    const counts = new Map<string, number>();
    for (const token of a) counts.set(token, (counts.get(token) ?? 0) + 1);
    let matched = 0;
    for (const token of b) {
      const remaining = counts.get(token) ?? 0;
      if (remaining > 0) {
        matched += 1;
        counts.set(token, remaining - 1);
      }
    }
    return matched;
  }
  const prev = new Uint32Array(b.length + 1);
  const curr = new Uint32Array(b.length + 1);
  for (let i = 1; i <= a.length; i += 1) {
    for (let j = 1; j <= b.length; j += 1) {
      if (a[i - 1] === b[j - 1]) {
        curr[j] = (prev[j - 1] ?? 0) + 1;
      } else {
        const up = prev[j] ?? 0;
        const left = curr[j - 1] ?? 0;
        curr[j] = up > left ? up : left;
      }
    }
    prev.set(curr);
    curr.fill(0);
  }
  return prev[b.length] ?? 0;
}

function countAddedTokens(
  deletedTokens: readonly string[],
  insertedTokens: readonly string[],
): number {
  if (insertedTokens.length === 0) return 0;
  if (deletedTokens.length === 0) return insertedTokens.length;
  return insertedTokens.length - lcsLength(deletedTokens, insertedTokens);
}

export function computeEligibleWordsForTransaction(
  oldDoc: PMNode,
  newDoc: PMNode,
  tr: Transaction,
): number {
  const oldTotal = countEditorProseWords(oldDoc);
  const newTotal = countEditorProseWords(newDoc);
  const netAdded = Math.max(0, newTotal - oldTotal);

  let replacementAdded = 0;
  for (let i = 0; i < tr.steps.length; i += 1) {
    const step = tr.steps[i];
    if (!isReplaceStep(step)) continue;
    if (step.from >= step.to || step.slice.size === 0) continue;
    const docBefore = tr.docs[i] ?? oldDoc;
    const before = charBeforeInBlock(docBefore, step.from);
    const after = charAfterInBlock(docBefore, step.to);
    if (isWordChar(before) || isWordChar(after)) continue;

    const deletedText = docBefore.textBetween(step.from, step.to, "\n");
    const insertedText = step.slice.content.textBetween(
      0,
      step.slice.content.size,
      "\n",
    );
    const deletedTokens = extractProseWordTokens(deletedText);
    const insertedTokens = extractProseWordTokens(insertedText);
    if (deletedTokens.length > 0 && insertedTokens.length > 0) {
      replacementAdded += countAddedTokens(deletedTokens, insertedTokens);
    }
  }

  return Math.max(netAdded, replacementAdded);
}

export function computeEligibleWordsForComposition(
  preDoc: PMNode,
  postDoc: PMNode,
  preFrom: number,
  preTo: number,
  postTo: number,
): number {
  const netAdded = Math.max(
    0,
    countEditorProseWords(postDoc) - countEditorProseWords(preDoc),
  );
  if (preFrom >= preTo) return netAdded;
  const before = charBeforeInBlock(preDoc, preFrom);
  const after = charAfterInBlock(preDoc, preTo);
  if (isWordChar(before) || isWordChar(after)) return netAdded;

  const deletedText = preDoc.textBetween(preFrom, preTo, "\n");
  const clampedStart = Math.min(preFrom, postDoc.content.size);
  const clampedEnd = Math.max(
    clampedStart,
    Math.min(postTo, postDoc.content.size),
  );
  const insertedText = postDoc.textBetween(clampedStart, clampedEnd, "\n");
  const deletedTokens = extractProseWordTokens(deletedText);
  const insertedTokens = extractProseWordTokens(insertedText);
  const replacementAdded =
    deletedTokens.length > 0 && insertedTokens.length > 0
      ? countAddedTokens(deletedTokens, insertedTokens)
      : 0;
  return Math.max(netAdded, replacementAdded);
}

export interface ActivityAnalyzer {
  countEditorProseWords: typeof countEditorProseWords;
  computeEligibleWordsForTransaction: typeof computeEligibleWordsForTransaction;
  computeEligibleWordsForComposition: typeof computeEligibleWordsForComposition;
}

export const activityAnalyzer: ActivityAnalyzer = {
  countEditorProseWords,
  computeEligibleWordsForTransaction,
  computeEligibleWordsForComposition,
};
