// Deterministic line-and-word diff for comparing Markdown documents across
// commits or against the working state, with zero external dependencies.

export type DiffSegment =
  | { kind: "equal"; text: string }
  | { kind: "added"; text: string }
  | { kind: "removed"; text: string };

export type DiffLine =
  | { kind: "equal"; text: string; oldLine: number; newLine: number }
  | {
      kind: "removed";
      text: string;
      oldLine: number;
      segments?: DiffSegment[];
    }
  | {
      kind: "added";
      text: string;
      newLine: number;
      segments?: DiffSegment[];
    };

export interface DocumentDiff {
  lines: DiffLine[];
  addedLines: number;
  removedLines: number;
  changed: boolean;
}

// Cap quadratic DP work so even a 1 MiB document diffs instantaneously.
const MAX_LCS_CELLS = 160_000;
const MAX_INLINE_TOKENS = 400;

function splitLines(text: string): string[] {
  if (text.length === 0) return [];
  const normalized = text.replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");
  if (lines.at(-1) === "") lines.pop();
  return lines;
}

type Op<T> = { kind: "equal" | "removed" | "added"; value: T };

function lcsDiff(
  before: readonly string[],
  after: readonly string[],
): Op<string>[] {
  let prefix = 0;
  while (
    prefix < before.length &&
    prefix < after.length &&
    before[prefix] === after[prefix]
  ) {
    prefix += 1;
  }

  let suffix = 0;
  while (
    suffix < before.length - prefix &&
    suffix < after.length - prefix &&
    before[before.length - 1 - suffix] === after[after.length - 1 - suffix]
  ) {
    suffix += 1;
  }

  const midBefore = before.slice(prefix, before.length - suffix);
  const midAfter = after.slice(prefix, after.length - suffix);

  const ops: Op<string>[] = [];
  for (let i = 0; i < prefix; i += 1) {
    ops.push({ kind: "equal", value: before[i] ?? "" });
  }

  const m = midBefore.length;
  const n = midAfter.length;
  if (m === 0) {
    for (const value of midAfter) ops.push({ kind: "added", value });
  } else if (n === 0) {
    for (const value of midBefore) ops.push({ kind: "removed", value });
  } else if (m * n > MAX_LCS_CELLS) {
    for (const value of midBefore) ops.push({ kind: "removed", value });
    for (const value of midAfter) ops.push({ kind: "added", value });
  } else {
    const stride = n + 1;
    const table = new Uint32Array((m + 1) * stride);
    for (let i = m - 1; i >= 0; i -= 1) {
      const row = i * stride;
      const nextRow = (i + 1) * stride;
      for (let j = n - 1; j >= 0; j -= 1) {
        if (midBefore[i] === midAfter[j]) {
          table[row + j] = (table[nextRow + j + 1] ?? 0) + 1;
        } else {
          const down = table[nextRow + j] ?? 0;
          const right = table[row + j + 1] ?? 0;
          table[row + j] = down >= right ? down : right;
        }
      }
    }

    let i = 0;
    let j = 0;
    while (i < m && j < n) {
      if (midBefore[i] === midAfter[j]) {
        ops.push({ kind: "equal", value: midBefore[i] ?? "" });
        i += 1;
        j += 1;
      } else if (
        (table[(i + 1) * stride + j] ?? 0) >= (table[i * stride + j + 1] ?? 0)
      ) {
        ops.push({ kind: "removed", value: midBefore[i] ?? "" });
        i += 1;
      } else {
        ops.push({ kind: "added", value: midAfter[j] ?? "" });
        j += 1;
      }
    }
    while (i < m) {
      ops.push({ kind: "removed", value: midBefore[i] ?? "" });
      i += 1;
    }
    while (j < n) {
      ops.push({ kind: "added", value: midAfter[j] ?? "" });
      j += 1;
    }
  }

  for (let i = before.length - suffix; i < before.length; i += 1) {
    ops.push({ kind: "equal", value: before[i] ?? "" });
  }

  return ops;
}

function tokenizeInline(line: string): string[] {
  return line.match(/\s+|[^\s]+/g) ?? [];
}

function mergeSegments(segments: DiffSegment[]): DiffSegment[] {
  const merged: DiffSegment[] = [];
  for (const seg of segments) {
    if (seg.text.length === 0) continue;
    const prev = merged.at(-1);
    if (prev && prev.kind === seg.kind) {
      prev.text += seg.text;
    } else {
      merged.push({ ...seg });
    }
  }
  return merged;
}

function inlineSegments(
  removedText: string,
  addedText: string,
): { removed: DiffSegment[]; added: DiffSegment[] } | null {
  const beforeTokens = tokenizeInline(removedText);
  const afterTokens = tokenizeInline(addedText);
  if (
    beforeTokens.length === 0 ||
    afterTokens.length === 0 ||
    beforeTokens.length > MAX_INLINE_TOKENS ||
    afterTokens.length > MAX_INLINE_TOKENS
  ) {
    return null;
  }
  const ops = lcsDiff(beforeTokens, afterTokens);
  const removed: DiffSegment[] = [];
  const added: DiffSegment[] = [];
  let hasEqual = false;
  for (const op of ops) {
    if (op.kind === "equal") {
      hasEqual = true;
      removed.push({ kind: "equal", text: op.value });
      added.push({ kind: "equal", text: op.value });
    } else if (op.kind === "removed") {
      removed.push({ kind: "removed", text: op.value });
    } else {
      added.push({ kind: "added", text: op.value });
    }
  }
  if (!hasEqual) return null;
  return {
    removed: mergeSegments(removed),
    added: mergeSegments(added),
  };
}

export function diffMarkdown(
  beforeText: string,
  afterText: string,
): DocumentDiff {
  const before = splitLines(beforeText);
  const after = splitLines(afterText);
  const ops = lcsDiff(before, after);

  const lines: DiffLine[] = [];
  let oldLine = 1;
  let newLine = 1;
  let addedLines = 0;
  let removedLines = 0;

  for (const op of ops) {
    if (op.kind === "equal") {
      lines.push({
        kind: "equal",
        text: op.value,
        oldLine: oldLine++,
        newLine: newLine++,
      });
    } else if (op.kind === "removed") {
      removedLines += 1;
      lines.push({ kind: "removed", text: op.value, oldLine: oldLine++ });
    } else {
      addedLines += 1;
      lines.push({ kind: "added", text: op.value, newLine: newLine++ });
    }
  }

  // Pair equal-length adjacent removed/added hunks for inline word highlights.
  let idx = 0;
  while (idx < lines.length) {
    if (lines[idx]?.kind !== "removed") {
      idx += 1;
      continue;
    }
    const remStart = idx;
    while (lines[idx]?.kind === "removed") idx += 1;
    const remEnd = idx;
    const addStart = idx;
    while (lines[idx]?.kind === "added") idx += 1;
    const addEnd = idx;

    const pairs = Math.min(remEnd - remStart, addEnd - addStart);
    for (let k = 0; k < pairs; k += 1) {
      const rem = lines[remStart + k];
      const add = lines[addStart + k];
      if (rem?.kind === "removed" && add?.kind === "added") {
        const inline = inlineSegments(rem.text, add.text);
        if (inline) {
          rem.segments = inline.removed;
          add.segments = inline.added;
        }
      }
    }
  }

  return {
    lines,
    addedLines,
    removedLines,
    changed: addedLines > 0 || removedLines > 0,
  };
}
