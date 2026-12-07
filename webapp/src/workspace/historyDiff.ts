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
  simplified: boolean;
}

// Cap Myers' search depth so even a completely rewritten 1 MiB document diffs
// instantaneously without stalling the main thread.
const MAX_MYERS_D = 1000;
const MAX_INLINE_TOKENS = 400;

function splitLines(text: string): string[] {
  if (text.length === 0) return [];
  const normalized = text.replace(/\r\n/g, "\n");
  const lines = normalized.split("\n");
  if (lines.at(-1) === "") lines.pop();
  return lines;
}

type Op<T> = { kind: "equal" | "removed" | "added"; value: T };

function myersDiff(
  before: readonly string[],
  after: readonly string[],
): { ops: Op<string>[]; simplified: boolean } {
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

  const n = midBefore.length;
  const m = midAfter.length;
  let simplified = false;

  if (n === 0) {
    for (const value of midAfter) ops.push({ kind: "added", value });
  } else if (m === 0) {
    for (const value of midBefore) ops.push({ kind: "removed", value });
  } else {
    const maxD = Math.min(n + m, MAX_MYERS_D);
    const offset = maxD;
    const v = new Int32Array(2 * maxD + 1);
    const trace: Int32Array[] = [];
    let foundD = -1;

    for (let d = 0; d <= maxD; d += 1) {
      trace.push(v.slice(offset - d, offset + d + 1));
      for (let k = -d; k <= d; k += 2) {
        let x: number;
        if (
          k === -d ||
          (k !== d && (v[k - 1 + offset] ?? 0) < (v[k + 1 + offset] ?? 0))
        ) {
          x = v[k + 1 + offset] ?? 0;
        } else {
          x = (v[k - 1 + offset] ?? 0) + 1;
        }
        let y = x - k;
        while (x < n && y < m && midBefore[x] === midAfter[y]) {
          x += 1;
          y += 1;
        }
        v[k + offset] = x;
        if (x === n && y === m) {
          foundD = d;
          break;
        }
      }
      if (foundD !== -1) break;
    }

    if (foundD === -1) {
      simplified = true;
      for (const value of midBefore) ops.push({ kind: "removed", value });
      for (const value of midAfter) ops.push({ kind: "added", value });
    } else {
      const midOps: Op<string>[] = [];
      let x = n;
      let y = m;
      for (let d = foundD; d > 0; d -= 1) {
        const vPrev = trace[d];
        const k = x - y;
        let prevK: number;
        if (
          k === -d ||
          (k !== d && (vPrev?.[k - 1 + d] ?? 0) < (vPrev?.[k + 1 + d] ?? 0))
        ) {
          prevK = k + 1;
        } else {
          prevK = k - 1;
        }
        const prevX = vPrev?.[prevK + d] ?? 0;
        const prevY = prevX - prevK;
        while (x > prevX && y > prevY) {
          midOps.push({ kind: "equal", value: midBefore[x - 1] ?? "" });
          x -= 1;
          y -= 1;
        }
        if (x === prevX) {
          midOps.push({ kind: "added", value: midAfter[prevY] ?? "" });
        } else {
          midOps.push({ kind: "removed", value: midBefore[prevX] ?? "" });
        }
        x = prevX;
        y = prevY;
      }
      while (x > 0 && y > 0) {
        midOps.push({ kind: "equal", value: midBefore[x - 1] ?? "" });
        x -= 1;
        y -= 1;
      }
      for (let i = midOps.length - 1; i >= 0; i -= 1) {
        const op = midOps[i];
        if (op) ops.push(op);
      }
    }
  }

  for (let i = before.length - suffix; i < before.length; i += 1) {
    ops.push({ kind: "equal", value: before[i] ?? "" });
  }

  return { ops, simplified };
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
  const { ops } = myersDiff(beforeTokens, afterTokens);
  const removed: DiffSegment[] = [];
  const added: DiffSegment[] = [];
  let hasWordEqual = false;
  for (const op of ops) {
    if (op.kind === "equal") {
      if (/\S/.test(op.value)) hasWordEqual = true;
      removed.push({ kind: "equal", text: op.value });
      added.push({ kind: "equal", text: op.value });
    } else if (op.kind === "removed") {
      removed.push({ kind: "removed", text: op.value });
    } else {
      added.push({ kind: "added", text: op.value });
    }
  }
  if (!hasWordEqual) return null;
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
  const { ops, simplified } = myersDiff(before, after);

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
    simplified,
  };
}
