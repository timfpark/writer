import { describe, expect, it } from "vitest";
import type { Commit } from "../api/client";
import {
  commitTitle,
  formatCommitStats,
  groupHistoryRows,
  snapshotGroupLabel,
} from "./historyGrouping";

function makeCommit(
  id: string,
  kind: "commit" | "snapshot",
  message: string | null = null,
): Commit {
  return {
    id,
    parentId: null,
    kind,
    message,
    createdAt: "2026-12-06T12:00:00.000Z",
    stats: {
      wordsAdded: 12,
      wordsRemoved: 3,
      charsAdded: 60,
      charsRemoved: 15,
      totalWords: 42,
      totalChars: 210,
    },
  };
}

describe("groupHistoryRows", () => {
  const commits = [
    makeCommit("s3", "snapshot"),
    makeCommit("c2", "commit", "Second draft"),
    makeCommit("s2", "snapshot"),
    makeCommit("s1", "snapshot"),
    makeCommit("c1", "commit", "First draft"),
  ];

  it("collapses contiguous automatic snapshots into groups by default", () => {
    const rows = groupHistoryRows(commits, false);
    expect(rows).toEqual([
      { type: "snapshotGroup", id: "s3", snapshots: [commits[0]] },
      { type: "commit", commit: commits[1] },
      {
        type: "snapshotGroup",
        id: "s2",
        snapshots: [commits[2], commits[3]],
      },
      { type: "commit", commit: commits[4] },
    ]);
  });

  it("returns every commit and snapshot inline when showAllSnapshots is true", () => {
    const rows = groupHistoryRows(commits, true);
    expect(rows).toHaveLength(5);
    expect(rows.every((row) => row.type === "commit")).toBe(true);
  });

  it("formats labels and stats cleanly", () => {
    expect(commitTitle(makeCommit("c1", "commit", "Checkpoint"))).toBe(
      "Checkpoint",
    );
    expect(commitTitle(makeCommit("c2", "commit", null))).toBe(
      "Untitled commit",
    );
    expect(commitTitle(makeCommit("s1", "snapshot", null))).toBe(
      "Automatic snapshot",
    );
    expect(snapshotGroupLabel(1)).toBe("1 automatic snapshot");
    expect(snapshotGroupLabel(4)).toBe("4 automatic snapshots");
    expect(formatCommitStats(commits[1]!)).toBe("+12 / -3 · 42 words");
  });
});
