import type { Commit } from "../api/client";

export type HistoryRow =
  | { type: "commit"; commit: Commit }
  | { type: "snapshotGroup"; id: string; snapshots: Commit[] };

// Groups contiguous automatic snapshots between explicit commits per ADR 0015
// unless the writer chose to show all snapshots inline.
export function groupHistoryRows(
  commits: readonly Commit[],
  showAllSnapshots: boolean,
): HistoryRow[] {
  if (showAllSnapshots) {
    return commits.map((commit) => ({ type: "commit", commit }));
  }

  const rows: HistoryRow[] = [];
  let pendingSnapshots: Commit[] = [];

  const flushSnapshots = () => {
    const first = pendingSnapshots[0];
    if (!first) return;
    rows.push({
      type: "snapshotGroup",
      id: first.id,
      snapshots: pendingSnapshots,
    });
    pendingSnapshots = [];
  };

  for (const commit of commits) {
    if (commit.kind === "snapshot") {
      pendingSnapshots.push(commit);
    } else {
      flushSnapshots();
      rows.push({ type: "commit", commit });
    }
  }
  flushSnapshots();
  return rows;
}

export function commitTitle(commit: Commit): string {
  if (commit.kind === "snapshot") return "Automatic snapshot";
  return commit.message ?? "Untitled commit";
}

export function snapshotGroupLabel(count: number): string {
  return count === 1 ? "1 automatic snapshot" : `${count} automatic snapshots`;
}

export function formatCommitStats(commit: Commit): string {
  const { wordsAdded, wordsRemoved, totalWords } = commit.stats;
  const wordLabel = totalWords === 1 ? "word" : "words";
  return `+${wordsAdded} / -${wordsRemoved} · ${totalWords} ${wordLabel}`;
}

export function formatTimestamp(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return new Intl.DateTimeFormat(undefined, {
    dateStyle: "medium",
    timeStyle: "short",
  }).format(date);
}
