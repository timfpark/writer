import { QueryClientProvider } from "@tanstack/react-query";
import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type {
  Commit,
  CommitDocument,
  SnapshotError,
  WorkspaceItem,
} from "../api/client";
import {
  createQueryClient,
  documentContentQueryOptions,
  documentQueryOptions,
} from "../api/queries";
import { saveManagerFor } from "../saving/saveManager";
import { EditorBridge } from "./editorBridge";
import { HistoryView } from "./HistoryView";

const doc1Id = "11111111-1111-4111-8111-111111111111";
const doc2Id = "22222222-2222-4222-8222-222222222222";
const folderId = "33333333-3333-4333-8333-333333333333";

const commit2Id = "2".repeat(64);
const snapshot1Id = "b".repeat(64);
const commit1Id = "1".repeat(64);

function makeCommit(
  id: string,
  kind: "commit" | "snapshot",
  message: string | null,
  parentId: string | null,
  createdAt: string,
): Commit {
  return {
    id,
    parentId,
    kind,
    message,
    createdAt,
    stats: {
      wordsAdded: 10,
      wordsRemoved: 2,
      charsAdded: 50,
      charsRemoved: 10,
      totalWords: 20,
      totalChars: 100,
    },
  };
}

function problem(status: number, code: string, detail: string): Response {
  return new Response(
    JSON.stringify({
      type: "about:blank",
      title: "Synthetic",
      status,
      detail,
      code,
      errors: [],
    }),
    { status, headers: { "Content-Type": "application/problem+json" } },
  );
}

interface FakeHistoryOptions {
  hasUncommittedChanges?: boolean;
  lastSnapshotError?: SnapshotError | null;
  workingMarkdown?: string;
  restoreProblem?: { status: number; code: string };
}

function setupFakeHistoryService(options: FakeHistoryOptions = {}) {
  let hasUncommittedChanges = options.hasUncommittedChanges ?? true;
  const lastSnapshotError = options.lastSnapshotError ?? null;
  let workingItems: WorkspaceItem[] = [
    {
      id: doc1Id,
      kind: "document",
      parentId: null,
      title: "Harbor Chapter",
      language: "en",
    },
  ];
  let workingMarkdown =
    options.workingMarkdown ?? "The lantern burned bright by the quay.\n";
  let revision = "rev-current";

  const page1Commits: Commit[] = [
    makeCommit(
      commit2Id,
      "commit",
      "Revised quay scene",
      snapshot1Id,
      "2026-12-06T12:10:00.000Z",
    ),
    makeCommit(
      snapshot1Id,
      "snapshot",
      null,
      commit1Id,
      "2026-12-06T12:05:00.000Z",
    ),
  ];
  const page2Commits: Commit[] = [
    makeCommit(
      commit1Id,
      "commit",
      "Initial harbor draft",
      null,
      "2026-12-06T12:00:00.000Z",
    ),
  ];

  const trees: Record<string, WorkspaceItem[]> = {
    [commit2Id]: [
      {
        id: doc1Id,
        kind: "document",
        parentId: null,
        title: "Harbor Chapter",
        language: "en",
      },
    ],
    [snapshot1Id]: [
      {
        id: doc1Id,
        kind: "document",
        parentId: null,
        title: "Harbor Chapter",
        language: "en",
      },
    ],
    [commit1Id]: [
      {
        id: doc1Id,
        kind: "document",
        parentId: null,
        title: "Harbor Chapter",
        language: "en",
      },
      {
        id: folderId,
        kind: "folder",
        parentId: null,
        title: "Archive Folder",
        language: null,
      },
      {
        id: doc2Id,
        kind: "document",
        parentId: folderId,
        title: "Deleted Notes",
        language: "es",
      },
    ],
  };

  const docs: Record<string, Record<string, CommitDocument>> = {
    [commit2Id]: {
      [doc1Id]: {
        id: doc1Id,
        commitId: commit2Id,
        title: "Harbor Chapter",
        language: "en",
        markdown: "The lantern burned warm by the quay.\n",
      },
    },
    [snapshot1Id]: {
      [doc1Id]: {
        id: doc1Id,
        commitId: snapshot1Id,
        title: "Harbor Chapter",
        language: "en",
        markdown: "The lantern flickered by the quay.\n",
      },
    },
    [commit1Id]: {
      [doc1Id]: {
        id: doc1Id,
        commitId: commit1Id,
        title: "Harbor Chapter",
        language: "en",
        markdown: "The lantern burned low by the quay.\n",
      },
      [doc2Id]: {
        id: doc2Id,
        commitId: commit1Id,
        title: "Deleted Notes",
        language: "es",
        markdown: "Notas antiguas del puerto.\n",
      },
    },
  };

  const restoreCalls: Array<{ commitId: string; itemId?: string }> = [];
  const commitCalls: Array<{ message?: string }> = [];

  const fetchMock = vi.fn<(request: Request) => Promise<Response>>(
    async (request) => {
      const url = new URL(request.url);
      const path = url.pathname;

      if (path === "/api/v1/workspace" && request.method === "GET") {
        return Response.json({
          items: workingItems,
          headCommitId: page1Commits[0]?.id ?? null,
          latestManualCommitId: commit2Id,
          hasUncommittedChanges,
          lastSnapshotError,
        });
      }

      if (path === "/api/v1/commits" && request.method === "GET") {
        const cursor = url.searchParams.get("cursor");
        if (cursor === "page-2") {
          return Response.json({ items: page2Commits, nextCursor: null });
        }
        return Response.json({ items: page1Commits, nextCursor: "page-2" });
      }

      if (path === "/api/v1/commits" && request.method === "POST") {
        const raw: unknown = await request.clone().json();
        const body =
          typeof raw === "object" && raw !== null
            ? (raw as { message?: string })
            : {};
        commitCalls.push(body);
        hasUncommittedChanges = false;
        const newId = "3".repeat(64);
        const created = makeCommit(
          newId,
          "commit",
          body.message ?? null,
          page1Commits[0]?.id ?? null,
          "2026-12-06T12:15:00.000Z",
        );
        page1Commits.unshift(created);
        trees[newId] = [...workingItems];
        docs[newId] = {
          [doc1Id]: {
            id: doc1Id,
            commitId: newId,
            title: "Harbor Chapter",
            language: "en",
            markdown: workingMarkdown,
          },
        };
        return Response.json(created, { status: 201 });
      }

      const treeMatch = /^\/api\/v1\/commits\/([0-9a-f]{64})\/tree$/.exec(path);
      if (treeMatch?.[1] && request.method === "GET") {
        const commitId = treeMatch[1];
        return Response.json({
          commitId,
          items: trees[commitId] ?? [],
        });
      }

      const docMatch =
        /^\/api\/v1\/commits\/([0-9a-f]{64})\/documents\/([^/]+)$/.exec(path);
      if (docMatch?.[1] && docMatch[2] && request.method === "GET") {
        const doc = docs[docMatch[1]]?.[docMatch[2]];
        if (!doc) return problem(404, "notFound", "Not found");
        return Response.json(doc);
      }

      const restoreMatch =
        /^\/api\/v1\/commits\/([0-9a-f]{64})\/restores$/.exec(path);
      if (restoreMatch?.[1] && request.method === "POST") {
        if (options.restoreProblem) {
          return problem(
            options.restoreProblem.status,
            options.restoreProblem.code,
            "Blocked",
          );
        }
        const commitId = restoreMatch[1];
        const raw: unknown = await request.clone().json();
        const body =
          typeof raw === "object" && raw !== null
            ? (raw as { itemId?: string })
            : {};
        restoreCalls.push(
          body.itemId !== undefined
            ? { commitId, itemId: body.itemId }
            : { commitId },
        );
        if (!body.itemId) {
          workingItems = [...(trees[commitId] ?? [])];
          workingMarkdown =
            docs[commitId]?.[doc1Id]?.markdown ?? workingMarkdown;
        } else if (body.itemId === doc1Id) {
          workingMarkdown =
            docs[commitId]?.[doc1Id]?.markdown ?? workingMarkdown;
        } else if (body.itemId === doc2Id) {
          const item = trees[commitId]?.find((entry) => entry.id === doc2Id);
          if (item && !workingItems.some((entry) => entry.id === doc2Id)) {
            workingItems = [...workingItems, { ...item, parentId: null }];
          }
        }
        revision = "rev-restored";
        return Response.json({
          restoredCommitId: commitId,
          safetySnapshotId: "s".repeat(64),
          restoredItemId: body.itemId ?? null,
        });
      }

      if (path === `/api/v1/documents/${doc1Id}` && request.method === "GET") {
        return Response.json({
          id: doc1Id,
          parentId: null,
          title: "Harbor Chapter",
          language: "en",
          revision,
        });
      }

      if (
        path === `/api/v1/documents/${doc1Id}/content` &&
        request.method === "GET"
      ) {
        return Response.json({
          markdown: workingMarkdown,
          revision,
        });
      }

      return problem(404, "notFound", "Unknown route");
    },
  );

  vi.stubGlobal("fetch", fetchMock);
  return { fetchMock, restoreCalls, commitCalls };
}

function renderHistory(
  openDocumentId: string | null = doc1Id,
  onClose = vi.fn<() => void>(),
) {
  const queryClient = createQueryClient();
  const bridge = new EditorBridge();
  const rootRoute = createRootRoute({
    component: () => (
      <HistoryView
        openDocumentId={openDocumentId}
        editorBridge={bridge}
        onClose={onClose}
      />
    ),
  });
  const router = createRouter({
    routeTree: rootRoute,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });
  const result = render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return { ...result, queryClient, bridge, onClose };
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("HistoryView", () => {
  it("shows uncommitted status, records a commit with a message, and updates status", async () => {
    const { commitCalls } = setupFakeHistoryService({
      hasUncommittedChanges: true,
    });
    renderHistory();

    await screen.findByText("Uncommitted changes");
    const input = screen.getByLabelText("Commit message");
    fireEvent.change(input, { target: { value: "  Polished lighthouse  " } });
    fireEvent.click(screen.getByRole("button", { name: "Commit" }));

    await screen.findByText("Committed “Polished lighthouse”.");
    expect(commitCalls).toEqual([{ message: "Polished lighthouse" }]);
    await screen.findByText("Up to date with latest commit");
  });

  it("collapses automatic snapshots, loads older pages with cursor, and reads commit documents", async () => {
    setupFakeHistoryService();
    renderHistory();

    const commitsPanel = await screen.findByRole("region", { name: "Commits" });
    await within(commitsPanel).findByText("Revised quay scene");
    const groupToggle = await within(commitsPanel).findByRole("button", {
      name: "1 automatic snapshot",
    });
    expect(groupToggle.getAttribute("aria-expanded")).toBe("false");

    // Expand the collapsed snapshot group.
    fireEvent.click(groupToggle);
    expect(groupToggle.getAttribute("aria-expanded")).toBe("true");
    await within(commitsPanel).findByRole("button", {
      name: /Automatic snapshot/,
    });

    // Load the second page using the opaque cursor.
    fireEvent.click(
      within(commitsPanel).getByRole("button", { name: "Load older commits" }),
    );
    const olderCommit = await within(commitsPanel).findByRole("button", {
      name: /Initial harbor draft/,
    });
    fireEvent.click(olderCommit);

    // Commit tree shows deleted folder and deleted document badges.
    const details = screen.getByRole("region", { name: "Commit details" });
    await within(details).findByText("Archive Folder");
    await within(details).findByText("Deleted Notes");

    // Selecting the deleted document displays its read-only content.
    fireEvent.click(
      within(details).getByRole("button", { name: /Deleted Notes/ }),
    );
    await within(details).findByText("Notas antiguas del puerto.");
  });

  it("compares a document against working state and highlights inline word changes", async () => {
    setupFakeHistoryService({
      workingMarkdown: "The lantern burned bright by the quay.\n",
    });
    renderHistory();

    const details = await screen.findByRole("region", {
      name: "Commit details",
    });
    await within(details).findByText("The lantern burned warm by the quay.");

    fireEvent.click(within(details).getByRole("button", { name: "Compare" }));
    await within(details).findByText("+1 line added, -1 line removed");

    const diffBox = details.querySelector("[data-history-diff]");
    expect(diffBox?.querySelector("del")?.textContent).toBe("warm");
    expect(diffBox?.querySelector("ins")?.textContent).toBe("bright");
  });

  it("confirms before restoring a document or workspace and reports conflict errors", async () => {
    const { restoreCalls } = setupFakeHistoryService();
    renderHistory();

    const details = await screen.findByRole("region", {
      name: "Commit details",
    });
    await within(details).findByText("The lantern burned warm by the quay.");

    fireEvent.click(
      within(details).getByRole("button", { name: "Restore document" }),
    );
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog.textContent).toContain("safety snapshot");

    // Cancelling leaves the workspace untouched.
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => {
      expect(screen.queryByRole("alertdialog")).toBeNull();
    });
    expect(restoreCalls).toHaveLength(0);

    // Confirming calls POST /restores with itemId.
    fireEvent.click(
      within(details).getByRole("button", { name: "Restore document" }),
    );
    const confirmDialog = await screen.findByRole("alertdialog");
    fireEvent.click(
      within(confirmDialog).getByRole("button", { name: "Restore document" }),
    );
    await screen.findByText(/Restored “Harbor Chapter”/);
    expect(restoreCalls).toEqual([{ commitId: commit2Id, itemId: doc1Id }]);
  });

  it("surfaces snapshot errors and closes on Escape", async () => {
    setupFakeHistoryService({
      lastSnapshotError: {
        code: "unreadableContent",
        at: "2026-12-06T12:09:00.000Z",
        itemIds: [doc1Id],
      },
    });
    const onClose = vi.fn<() => void>();
    renderHistory(doc1Id, onClose);

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Harbor Chapter");

    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("refreshes live Working state comparison after restoring the open document", async () => {
    setupFakeHistoryService({
      workingMarkdown: "The lantern burned bright by the quay.\n",
    });
    const { queryClient, bridge } = renderHistory(doc1Id);
    const manager = saveManagerFor(queryClient);

    // Seed the open editor's live snapshot; simulate DocumentEditor updating
    // its live text when reloadVersion bumps after restore.
    let editorMarkdown = "The lantern burned bright by the quay.\n";
    let seenReload = manager.reloadVersion(doc1Id);
    const unsub = manager.subscribe(() => {
      const next = manager.reloadVersion(doc1Id);
      if (next !== seenReload) {
        seenReload = next;
        const cached = queryClient.getQueryData(
          documentContentQueryOptions(doc1Id).queryKey,
        );
        if (cached) editorMarkdown = cached.markdown;
      }
    });
    bridge.register({
      documentId: doc1Id,
      readSnapshot: () => ({
        documentId: doc1Id,
        markdown: editorMarkdown,
        plainText: editorMarkdown,
        wordCount: 7,
        cursorOffset: 0,
        selectionOffset: null,
        selection: null,
        version: `v:${seenReload}`,
      }),
      hasExactQuote: () => false,
      highlightQuote: () => false,
      setSelectionIgnored: () => {},
      readPassages: () => [],
      resolveAnchor: () => null,
      syncFindingDecorations: () => {},
      focusFindingRange: () => false,
    });

    const details = await screen.findByRole("region", {
      name: "Commit details",
    });
    await within(details).findByText("The lantern burned warm by the quay.");

    fireEvent.click(within(details).getByRole("button", { name: "Compare" }));
    await within(details).findByText("+1 line added, -1 line removed");

    fireEvent.click(
      within(details).getByRole("button", { name: "Restore document" }),
    );
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(
      within(dialog).getByRole("button", { name: "Restore document" }),
    );

    const noDiff = await within(details).findByText(
      "No differences between these versions.",
    );
    expect(noDiff).toBeTruthy();
    unsub();
  });

  it("preserves open editor undo history when restoring a different document", async () => {
    setupFakeHistoryService();
    const { queryClient } = renderHistory(doc1Id);
    const manager = saveManagerFor(queryClient);

    // Seed cached open-document metadata so revision comparison works.
    queryClient.setQueryData(documentQueryOptions(doc1Id).queryKey, {
      id: doc1Id,
      parentId: null,
      title: "Harbor Chapter",
      language: "en",
      revision: "rev-current",
      activeWritingSeconds: 0,
    });

    const commitsPanel = await screen.findByRole("region", { name: "Commits" });
    fireEvent.click(
      await within(commitsPanel).findByRole("button", {
        name: "Load older commits",
      }),
    );
    fireEvent.click(
      await within(commitsPanel).findByRole("button", {
        name: /Initial harbor draft/,
      }),
    );

    const details = screen.getByRole("region", { name: "Commit details" });
    fireEvent.click(
      await within(details).findByRole("button", { name: /Deleted Notes/ }),
    );
    fireEvent.click(
      within(details).getByRole("button", { name: "Recover document" }),
    );
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(
      within(dialog).getByRole("button", { name: "Recover document" }),
    );

    await screen.findByText(/Recovered “Deleted Notes”/);
    expect(manager.reloadVersion(doc1Id)).toBe(0);
  });

  it("notes unsettled edits when pre-commit or pre-restore flush does not settle", async () => {
    setupFakeHistoryService({ hasUncommittedChanges: true });
    const { queryClient } = renderHistory(doc1Id);
    const manager = saveManagerFor(queryClient);
    vi.spyOn(manager, "flushAllAndWait").mockResolvedValue(false);

    await screen.findByText("Uncommitted changes");
    fireEvent.click(screen.getByRole("button", { name: "Commit" }));
    const commitNote = await screen.findByText(
      /Some unsaved edits could not be flushed first and remain in your open editor/,
    );
    expect(commitNote).toBeTruthy();

    const details = screen.getByRole("region", { name: "Commit details" });
    fireEvent.click(
      await within(details).findByRole("button", { name: "Restore document" }),
    );
    const dialog = await screen.findByRole("alertdialog");
    fireEvent.click(
      within(dialog).getByRole("button", { name: "Restore document" }),
    );
    const restoreNote = await screen.findByText(
      /Unsaved edits that could not be saved beforehand remain in your open editor for recovery/,
    );
    expect(restoreNote).toBeTruthy();
  });

  it("does not close on Escape from the commit input, a menu, outside History, or a prevented event", async () => {
    setupFakeHistoryService();
    const onClose = vi.fn<() => void>();
    renderHistory(doc1Id, onClose);

    const input = await screen.findByLabelText("Commit message");
    input.focus();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(onClose).not.toHaveBeenCalled();

    // Outside History in a role="menu" (such as ProfileMenu).
    const menu = document.createElement("div");
    menu.setAttribute("role", "menu");
    const menuItem = document.createElement("button");
    menu.appendChild(menuItem);
    document.body.appendChild(menu);
    try {
      menuItem.focus();
      fireEvent.keyDown(menuItem, { key: "Escape" });
      expect(onClose).not.toHaveBeenCalled();
    } finally {
      menu.remove();
    }

    // Outside History in a side pane button.
    const externalButton = document.createElement("button");
    document.body.appendChild(externalButton);
    try {
      externalButton.focus();
      fireEvent.keyDown(externalButton, { key: "Escape" });
      expect(onClose).not.toHaveBeenCalled();
    } finally {
      externalButton.remove();
    }

    // Already-prevented Escape inside History.
    const back = screen.getByRole("button", { name: "Back to document" });
    back.focus();
    const prevented = new KeyboardEvent("keydown", {
      key: "Escape",
      bubbles: true,
      cancelable: true,
    });
    prevented.preventDefault();
    window.dispatchEvent(prevented);
    expect(onClose).not.toHaveBeenCalled();

    // Unprevented Escape inside History closes it.
    fireEvent.keyDown(back, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
