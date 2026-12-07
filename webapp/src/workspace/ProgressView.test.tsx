import { QueryClientProvider } from "@tanstack/react-query";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ProgressReport, WorkspaceItem } from "../api/client";
import { createQueryClient } from "../api/queries";
import {
  bucketHeading,
  formatSigned,
  presetDateRange,
  shiftIsoDate,
} from "./progressFormatting";
import { ProgressView } from "./ProgressView";

const folderAId = "11111111-1111-4111-8111-111111111111";
const folderBId = "22222222-2222-4222-8222-222222222222";
const doc1Id = "33333333-3333-4333-8333-333333333333";
const docDeletedId = "44444444-4444-4444-8444-444444444444";

const workspaceItems: WorkspaceItem[] = [
  {
    id: folderAId,
    kind: "folder",
    parentId: null,
    title: "Part One",
    language: null,
  },
  {
    id: folderBId,
    kind: "folder",
    parentId: null,
    title: "Part Two",
    language: null,
  },
  {
    id: doc1Id,
    kind: "document",
    parentId: folderBId,
    title: "Opening Harbor",
    language: "en",
  },
];

const workspaceReport: ProgressReport = {
  from: "2026-11-01T00:00:00.000Z",
  to: "2026-11-04T23:59:59.999Z",
  groupBy: "day",
  totals: {
    wordsAdded: 10,
    wordsRemoved: 3,
    netWords: 7,
    charsAdded: 50,
    charsRemoved: 15,
    netChars: 35,
    commitCount: 4,
    totalWords: 7,
    totalChars: 35,
  },
  buckets: [
    {
      key: "2026-11-01",
      date: "2026-11-01",
      commitId: null,
      commitKind: null,
      commitMessage: null,
      createdAt: null,
      commitCount: 2,
      wordsAdded: 8,
      wordsRemoved: 1,
      netWords: 7,
      charsAdded: 40,
      charsRemoved: 5,
      netChars: 35,
      totalWords: 7,
      totalChars: 35,
    },
    {
      key: "2026-11-02",
      date: "2026-11-02",
      commitId: null,
      commitKind: null,
      commitMessage: null,
      createdAt: null,
      commitCount: 1,
      wordsAdded: 0,
      wordsRemoved: 0,
      netWords: 0,
      charsAdded: 0,
      charsRemoved: 0,
      netChars: 0,
      totalWords: 7,
      totalChars: 35,
    },
    {
      key: "2026-11-04",
      date: "2026-11-04",
      commitId: null,
      commitKind: null,
      commitMessage: null,
      createdAt: null,
      commitCount: 1,
      wordsAdded: 2,
      wordsRemoved: 2,
      netWords: 0,
      charsAdded: 10,
      charsRemoved: 10,
      netChars: 0,
      totalWords: 7,
      totalChars: 35,
    },
  ],
  byItem: [
    {
      itemId: doc1Id,
      kind: "document",
      title: "Opening Harbor",
      parentId: folderBId,
      deleted: false,
      wordsAdded: 8,
      wordsRemoved: 1,
      netWords: 7,
      charsAdded: 40,
      charsRemoved: 5,
      netChars: 35,
      wordCount: 7,
      charCount: 35,
      commitCount: 4,
    },
    {
      itemId: folderAId,
      kind: "folder",
      title: "Part One",
      parentId: null,
      deleted: false,
      wordsAdded: 8,
      wordsRemoved: 3,
      netWords: 5,
      charsAdded: 40,
      charsRemoved: 15,
      netChars: 25,
      wordCount: 0,
      charCount: 0,
      commitCount: 4,
    },
    {
      itemId: docDeletedId,
      kind: "document",
      title: "Scratchpad",
      parentId: null,
      deleted: true,
      wordsAdded: 2,
      wordsRemoved: 2,
      netWords: 0,
      charsAdded: 10,
      charsRemoved: 10,
      netChars: 0,
      wordCount: 0,
      charCount: 0,
      commitCount: 2,
    },
  ],
};

const docCommitReport: ProgressReport = {
  from: "2026-11-01T00:00:00.000Z",
  to: "2026-11-04T23:59:59.999Z",
  groupBy: "commit",
  totals: {
    wordsAdded: 8,
    wordsRemoved: 1,
    netWords: 7,
    charsAdded: 40,
    charsRemoved: 5,
    netChars: 35,
    commitCount: 2,
    totalWords: 7,
    totalChars: 35,
  },
  buckets: [
    {
      key: "a".repeat(64),
      date: "2026-11-01",
      commitId: "a".repeat(64),
      commitKind: "commit",
      commitMessage: "Draft harbor",
      createdAt: "2026-11-01T10:00:00.000Z",
      commitCount: 1,
      wordsAdded: 6,
      wordsRemoved: 1,
      netWords: 5,
      charsAdded: 30,
      charsRemoved: 5,
      netChars: 25,
      totalWords: 5,
      totalChars: 25,
    },
    {
      key: "b".repeat(64),
      date: "2026-11-04",
      commitId: "b".repeat(64),
      commitKind: "snapshot",
      commitMessage: null,
      createdAt: "2026-11-04T15:00:00.000Z",
      commitCount: 1,
      wordsAdded: 2,
      wordsRemoved: 0,
      netWords: 2,
      charsAdded: 10,
      charsRemoved: 0,
      netChars: 10,
      totalWords: 7,
      totalChars: 35,
    },
  ],
  byItem: [workspaceReport.byItem[0]!],
};

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("progressFormatting", () => {
  it("shifts dates across leap days and formats presets and signed deltas", () => {
    expect(shiftIsoDate("2024-03-01", -1)).toBe("2024-02-29");
    expect(presetDateRange("7d", "2026-11-10")).toEqual({
      from: "2026-11-04",
      to: "2026-11-10",
    });
    expect(formatSigned(12)).toBe("+12");
    expect(formatSigned(-4)).toBe("-4");
    expect(formatSigned(0)).toBe("0");
    expect(bucketHeading(docCommitReport.buckets[0]!)).toBe("Draft harbor");
    expect(bucketHeading(docCommitReport.buckets[1]!)).toBe(
      "Automatic snapshot",
    );
  });
});

function requestUrl(input: RequestInfo | URL): string {
  if (typeof input === "string") return input;
  if (input instanceof URL) return input.href;
  return input.url;
}

describe("ProgressView", () => {
  it("renders workspace totals, daily breakdown, deleted items, and drills into a document by commit", async () => {
    const requestedUrls: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn((input: RequestInfo | URL) => {
        const parsed = new URL(requestUrl(input), "http://localhost");
        requestedUrls.push(`${parsed.pathname}${parsed.search}`);
        if (parsed.pathname === "/api/v1/workspace") {
          return Promise.resolve(
            new Response(
              JSON.stringify({
                items: workspaceItems,
                headCommitId: "b".repeat(64),
                latestManualCommitId: "a".repeat(64),
                hasUncommittedChanges: false,
                lastSnapshotError: null,
              }),
              {
                status: 200,
                headers: { "Content-Type": "application/json" },
              },
            ),
          );
        }
        if (parsed.pathname === "/api/v1/progress") {
          const itemId = parsed.searchParams.get("itemId");
          const groupBy = parsed.searchParams.get("groupBy");
          const body =
            itemId === doc1Id && groupBy === "commit"
              ? docCommitReport
              : itemId === doc1Id
                ? { ...docCommitReport, groupBy: "day" as const }
                : workspaceReport;
          return Promise.resolve(
            new Response(JSON.stringify(body), {
              status: 200,
              headers: { "Content-Type": "application/json" },
            }),
          );
        }
        return Promise.resolve(new Response(null, { status: 404 }));
      }),
    );

    const onClose = vi.fn<() => void>();
    const onOpenHistory = vi.fn<() => void>();
    const queryClient = createQueryClient();

    render(
      <QueryClientProvider client={queryClient}>
        <ProgressView
          openDocumentId={doc1Id}
          onClose={onClose}
          onOpenHistory={onOpenHistory}
        />
      </QueryClientProvider>,
    );

    const summary = await screen.findByRole("region", {
      name: "Progress summary",
    });
    expect(within(summary).getByText("+10")).toBeTruthy();
    expect(within(summary).getByText("-3")).toBeTruthy();
    expect(within(summary).getByText("+7")).toBeTruthy();
    expect(within(summary).getByText("4 commits in range")).toBeTruthy();

    // Documents and folders breakdown shows active, folder, and deleted items.
    const itemsSection = screen.getByRole("region", {
      name: "Documents and folders",
    });
    expect(within(itemsSection).getByText("Opening Harbor")).toBeTruthy();
    expect(within(itemsSection).getByText("Part One")).toBeTruthy();
    expect(within(itemsSection).getByText("Scratchpad")).toBeTruthy();
    expect(within(itemsSection).getByText("Deleted")).toBeTruthy();

    // Switch measure to Characters and verify summary updates without re-fetching.
    fireEvent.click(screen.getByRole("button", { name: "Characters" }));
    expect(within(summary).getByText("+50")).toBeTruthy();
    expect(within(summary).getByText("-15")).toBeTruthy();

    // Switch back to Words, drill into Opening Harbor, and group by commit.
    fireEvent.click(screen.getByRole("button", { name: "Words" }));
    fireEvent.click(
      within(itemsSection).getByRole("button", { name: /Opening Harbor/ }),
    );
    fireEvent.click(screen.getByRole("button", { name: "By commit" }));

    await waitFor(() => {
      expect(
        requestedUrls.some(
          (url) =>
            url.includes(`itemId=${doc1Id}`) && url.includes("groupBy=commit"),
        ),
      ).toBe(true);
    });

    const chart = await screen.findByRole("region", {
      name: "Progress over time",
    });
    expect(await within(chart).findByText("Draft harbor")).toBeTruthy();

    // Chart is a single-tab-stop horizontal listbox: only one element across the
    // listbox and its options is in the tab order at any time.
    const chartListBox = within(chart).getByRole("listbox", {
      name: "Commit writing chart",
    });
    const barOptions = within(chartListBox).getAllByRole("option");
    expect(barOptions.length).toBe(2);
    expect(
      [chartListBox, ...barOptions].filter((el) => el.tabIndex === 0).length,
    ).toBe(1);
    expect(barOptions[1]!.getAttribute("aria-selected")).toBe("true");

    // ArrowLeft moves focus and selection to the first commit bar.
    barOptions[1]!.focus();
    fireEvent.keyDown(barOptions[1]!, { key: "ArrowLeft" });
    await waitFor(() => {
      expect(barOptions[0]!.getAttribute("aria-selected")).toBe("true");
    });
    expect(
      [chartListBox, ...barOptions].filter((el) => el.tabIndex === 0).length,
    ).toBe(1);

    // Escape closes ProgressView even when focus is inside the chart listbox.
    fireEvent.keyDown(barOptions[0]!, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);

    // History link works as expected.
    fireEvent.click(screen.getByRole("button", { name: "History" }));
    expect(onOpenHistory).toHaveBeenCalledTimes(1);
  });

  it("resets item filter when switching to document scope, preserves deleted folder kind, and validates reversed custom ranges", async () => {
    const deletedFolderId = "55555555-5555-4555-8555-555555555555";
    const deletedFolderItem = {
      itemId: deletedFolderId,
      kind: "folder" as const,
      title: "Cut Act",
      parentId: null,
      deleted: true,
      wordsAdded: 2,
      wordsRemoved: 2,
      netWords: 0,
      charsAdded: 10,
      charsRemoved: 10,
      netChars: 0,
      wordCount: 0,
      charCount: 0,
      commitCount: 2,
    };
    const reportWithDeletedFolder: ProgressReport = {
      ...workspaceReport,
      byItem: [...workspaceReport.byItem, deletedFolderItem],
    };
    const requestedProgressUrls: string[] = [];

    vi.stubGlobal(
      "fetch",
      vi.fn((input: RequestInfo | URL) => {
        const parsed = new URL(requestUrl(input), "http://localhost");
        if (parsed.pathname === "/api/v1/workspace") {
          return Promise.resolve(
            new Response(
              JSON.stringify({
                items: workspaceItems,
                headCommitId: "b".repeat(64),
                latestManualCommitId: "a".repeat(64),
                hasUncommittedChanges: false,
                lastSnapshotError: null,
              }),
              {
                status: 200,
                headers: { "Content-Type": "application/json" },
              },
            ),
          );
        }
        if (parsed.pathname === "/api/v1/progress") {
          requestedProgressUrls.push(`${parsed.pathname}${parsed.search}`);
          const itemId = parsed.searchParams.get("itemId");
          const body =
            itemId === doc1Id
              ? { ...docCommitReport, groupBy: "day" as const }
              : itemId === deletedFolderId
                ? {
                    ...workspaceReport,
                    byItem: [workspaceReport.byItem[2]!],
                  }
                : reportWithDeletedFolder;
          return Promise.resolve(
            new Response(JSON.stringify(body), {
              status: 200,
              headers: { "Content-Type": "application/json" },
            }),
          );
        }
        return Promise.resolve(new Response(null, { status: 404 }));
      }),
    );

    const queryClient = createQueryClient();
    render(
      <QueryClientProvider client={queryClient}>
        <ProgressView openDocumentId={doc1Id} onClose={vi.fn<() => void>()} />
      </QueryClientProvider>,
    );

    const itemsSection = await screen.findByRole("region", {
      name: "Documents and folders",
    });

    // Filter to Folders, then switch to Current document: document row must still be visible.
    fireEvent.click(
      within(itemsSection).getByRole("button", { name: "Folders" }),
    );
    expect(within(itemsSection).queryByText("Opening Harbor")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Current document" }));
    const docItemsSection = await screen.findByRole("region", {
      name: "Documents and folders",
    });
    expect(
      await within(docItemsSection).findByText("Opening Harbor"),
    ).toBeTruthy();
    expect(
      within(docItemsSection).queryByRole("button", { name: "Folders" }),
    ).toBeNull();

    // Return to whole workspace and drill into a deleted folder: filter controls stay visible.
    fireEvent.click(screen.getByRole("button", { name: "Whole workspace" }));
    const wsItemsSection = await screen.findByRole("region", {
      name: "Documents and folders",
    });
    const cutActButton = await within(wsItemsSection).findByRole("button", {
      name: /Cut Act/,
    });
    fireEvent.click(cutActButton);
    const deletedFolderSection = await screen.findByRole("region", {
      name: "Documents and folders",
    });
    expect(
      await within(deletedFolderSection).findByText("Scratchpad"),
    ).toBeTruthy();
    expect(
      within(deletedFolderSection).getByRole("button", { name: "Documents" }),
    ).toBeTruthy();
    expect(
      within(deletedFolderSection).getByRole("button", { name: "Folders" }),
    ).toBeTruthy();

    // Typing a reversed custom date range shows a clear alert without requesting the service.
    fireEvent.click(screen.getByRole("button", { name: "Custom" }));
    const fromInput = screen.getByLabelText("From");
    const toInput = screen.getByLabelText("To");
    const requestCountBefore = requestedProgressUrls.length;
    fireEvent.change(fromInput, { target: { value: "2099-01-10" } });

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("on or before the end date");
    expect(requestedProgressUrls.length).toBe(requestCountBefore);

    // Moving To past From restores a valid range and fetches again.
    fireEvent.change(toInput, { target: { value: "2099-01-15" } });
    await waitFor(() => {
      expect(
        requestedProgressUrls.some(
          (url) =>
            url.includes("from=2099-01-10") && url.includes("to=2099-01-15"),
        ),
      ).toBe(true);
    });
  });

  it("shows a problem-aware alert when the service returns 400 malformedRequest", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn((input: RequestInfo | URL) => {
        const parsed = new URL(requestUrl(input), "http://localhost");
        if (parsed.pathname === "/api/v1/workspace") {
          return Promise.resolve(
            new Response(
              JSON.stringify({
                items: [],
                headCommitId: null,
                latestManualCommitId: null,
                hasUncommittedChanges: false,
                lastSnapshotError: null,
              }),
              {
                status: 200,
                headers: { "Content-Type": "application/json" },
              },
            ),
          );
        }
        return Promise.resolve(
          new Response(
            JSON.stringify({
              type: "about:blank",
              title: "Malformed request",
              status: 400,
              detail: "Too many commits",
              code: "malformedRequest",
              errors: [],
            }),
            {
              status: 400,
              headers: { "Content-Type": "application/problem+json" },
            },
          ),
        );
      }),
    );

    const queryClient = createQueryClient();
    render(
      <QueryClientProvider client={queryClient}>
        <ProgressView openDocumentId={null} onClose={vi.fn<() => void>()} />
      </QueryClientProvider>,
    );

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("366 days");
  });
});
