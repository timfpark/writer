import {
  useInfiniteQuery,
  useQuery,
  useQueryClient,
} from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import {
  ArrowLeft,
  BarChart3,
  Check,
  ChevronDown,
  ChevronRight,
  FileText,
  Folder,
  GitCommitHorizontal,
  RotateCcw,
} from "lucide-react";
import {
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type FormEvent,
} from "react";
import {
  Button,
  Input,
  Label,
  ListBox,
  ListBoxItem,
  Popover,
  Select,
  SelectValue,
  ToggleButton,
  type Key,
} from "react-aria-components";
import type { Commit, SnapshotError, WorkspaceItem } from "../api/client";
import { languageName } from "../api/languages";
import {
  commitDocumentQueryOptions,
  commitsInfiniteQueryOptions,
  commitsQueryKeyPrefix,
  commitTreeQueryOptions,
  createCommit,
  createCommitRestore,
  workingContentQueryKeyPrefix,
  workingDocumentContentQueryOptions,
} from "../api/historyQueries";
import { progressQueryKeyPrefix } from "../api/progressQueries";
import {
  documentContentQueryOptions,
  documentQueryOptions,
  isNotFound,
  ServiceError,
  workspaceQueryOptions,
} from "../api/queries";
import { buildTree, subtreeIds, type TreeNode } from "../api/workspaceTree";
import {
  useHasUnsettledSaves,
  useReloadVersion,
  useSaveManager,
} from "../saving/saveManager";
import type { EditorBridge } from "./editorBridge";
import { diffMarkdown, type DiffSegment } from "./historyDiff";
import {
  commitTitle,
  formatCommitStats,
  formatTimestamp,
  groupHistoryRows,
  snapshotGroupLabel,
} from "./historyGrouping";
import {
  HistoryRestoreDialog,
  type RestoreTarget,
} from "./HistoryRestoreDialog";
import styles from "./HistoryView.module.css";

interface HistoryViewProps {
  openDocumentId: string | null;
  editorBridge: EditorBridge;
  onClose: () => void;
  onOpenProgress?: () => void;
}

type DetailMode = "read" | "compare";

const WORKING_VERSION = "working";

function problemMessage(action: "commit" | "restore", error: unknown): string {
  const problem = error instanceof ServiceError ? error.problem : undefined;
  if (!problem) {
    return action === "commit"
      ? "Couldn't reach the service to record this commit."
      : "Couldn't reach the service to restore from history.";
  }
  switch (problem.code) {
    case "conflict":
      return action === "commit"
        ? "There are no changes to commit since the latest commit."
        : "Restore couldn't run because a folder being removed has other files in it, or the item already exists.";
    case "unreadableContent":
      return "A document couldn't be read because it isn't valid UTF-8 or exceeds 1 MiB. Fix, delete, or restore it before committing.";
    case "notFound":
      return "That commit or item could not be found.";
    case "validationFailed":
      return action === "commit"
        ? "Commit messages must be 1 to 2,000 characters without control characters."
        : "Restoring that item would exceed workspace item or folder depth limits.";
    default:
      return `The service reported an error (HTTP ${problem.status}).`;
  }
}

function snapshotErrorMessage(
  error: SnapshotError,
  items: readonly WorkspaceItem[] | undefined,
): string {
  const names = error.itemIds
    .map((id) => items?.find((item) => item.id === id)?.title)
    .filter((title): title is string => Boolean(title));
  const affected = names.length > 0 ? ` (${names.join(", ")})` : "";
  if (error.code === "unreadableContent") {
    return `The last automatic snapshot at ${formatTimestamp(error.at)} skipped saving because a document could not be read${affected}.`;
  }
  return `The last automatic snapshot at ${formatTimestamp(error.at)} failed because of a storage error.`;
}

function flattenTree(
  nodes: readonly TreeNode[],
  depth = 0,
): Array<{ node: TreeNode; depth: number }> {
  const rows: Array<{ node: TreeNode; depth: number }> = [];
  for (const node of nodes) {
    rows.push({ node, depth });
    if (node.children.length > 0) {
      rows.push(...flattenTree(node.children, depth + 1));
    }
  }
  return rows;
}

function versionOptionLabel(commit: Commit): string {
  const label = commitTitle(commit);
  return `${label} (${formatTimestamp(commit.createdAt)})`;
}

function renderSegments(segments: readonly DiffSegment[]) {
  return segments.map((segment, index) => {
    if (segment.kind === "added") {
      return (
        <ins key={index} className={styles.inlineAdded}>
          {segment.text}
        </ins>
      );
    }
    if (segment.kind === "removed") {
      return (
        <del key={index} className={styles.inlineRemoved}>
          {segment.text}
        </del>
      );
    }
    return <span key={index}>{segment.text}</span>;
  });
}

// ADR 0015 history view: commit working state, browse paginated commits with
// collapsed automatic snapshots, inspect commit trees and documents read-only,
// compare document versions, and restore documents, deleted folders, or the
// whole workspace with confirmation and ADR 0005 recovery.
export function HistoryView({
  openDocumentId,
  editorBridge,
  onClose,
  onOpenProgress,
}: HistoryViewProps) {
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const saveManager = useSaveManager();
  const hasUnsettledSaves = useHasUnsettledSaves();

  const containerRef = useRef<HTMLElement>(null);
  const backButtonRef = useRef<HTMLButtonElement>(null);

  const [scope, setScope] = useState<"workspace" | "document">("workspace");
  const [showAllSnapshots, setShowAllSnapshots] = useState(false);
  const [expandedGroups, setExpandedGroups] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const [messageInput, setMessageInput] = useState("");
  const [committing, setCommitting] = useState(false);
  const [selectedCommitId, setSelectedCommitId] = useState<string | null>(null);
  const [selectedDocId, setSelectedDocId] = useState<string | null>(null);
  const [detailMode, setDetailMode] = useState<DetailMode>("read");
  const [compareBaseId, setCompareBaseId] = useState<string>(WORKING_VERSION);
  const [compareTargetId, setCompareTargetId] =
    useState<string>(WORKING_VERSION);
  const [restoreTarget, setRestoreTarget] = useState<RestoreTarget | null>(
    null,
  );
  const [restoring, setRestoring] = useState(false);
  const [errorBanner, setErrorBanner] = useState<string | null>(null);
  const [statusBanner, setStatusBanner] = useState<{
    text: string;
    openDocId?: string;
  } | null>(null);

  const effectiveScope =
    scope === "document" && openDocumentId ? "document" : "workspace";
  const filterItemId =
    effectiveScope === "document" && openDocumentId
      ? openDocumentId
      : undefined;

  const workspaceQuery = useQuery(workspaceQueryOptions);
  const workspace = workspaceQuery.data;

  const commitsQuery = useInfiniteQuery(
    commitsInfiniteQueryOptions(
      filterItemId !== undefined ? { itemId: filterItemId } : {},
    ),
  );

  const commits = useMemo(() => {
    const seen = new Set<string>();
    const list: Commit[] = [];
    for (const page of commitsQuery.data?.pages ?? []) {
      for (const commit of page.items) {
        if (seen.has(commit.id)) continue;
        seen.add(commit.id);
        list.push(commit);
      }
    }
    return list;
  }, [commitsQuery.data]);

  const rows = useMemo(
    () => groupHistoryRows(commits, showAllSnapshots),
    [commits, showAllSnapshots],
  );

  // Focus the back button when opening History, and allow Escape to return.
  useEffect(() => {
    backButtonRef.current?.focus({ preventScroll: true });
    const frame = requestAnimationFrame(() => {
      const active = document.activeElement;
      if (
        !containerRef.current?.contains(active) &&
        !active?.closest("[role='dialog'], [role='alertdialog']")
      ) {
        backButtonRef.current?.focus({ preventScroll: true });
      }
    });
    return () => cancelAnimationFrame(frame);
  }, []);

  useEffect(() => {
    function onKeyDown(event: KeyboardEvent) {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      const active = document.activeElement;
      if (
        active?.closest(
          "[role='dialog'], [role='alertdialog'], [role='listbox'], [role='menu']",
        )
      ) {
        return;
      }
      // Keep Escape inside text inputs (such as the commit message field or
      // inline rename) rather than discarding typed text.
      if (
        active instanceof HTMLElement &&
        (active.matches("input, textarea") || active.isContentEditable)
      ) {
        return;
      }
      // Only handle Escape when focus is in History, the writing region, or
      // document.body (for example right after a dialog unmounts).
      const inHistoryOrWriting =
        active === null ||
        active === document.body ||
        Boolean(containerRef.current?.contains(active)) ||
        Boolean(active.closest("[data-region='writing']"));
      if (!inHistoryOrWriting) return;
      event.preventDefault();
      onClose();
    }
    globalThis.addEventListener("keydown", onKeyDown);
    return () => globalThis.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  // Select the newest commit automatically if none is selected (or the
  // selection is no longer in the filtered list).
  const activeCommitId = useMemo(() => {
    if (
      selectedCommitId &&
      commits.some((commit) => commit.id === selectedCommitId)
    ) {
      return selectedCommitId;
    }
    const firstManual = commits.find((commit) => commit.kind === "commit");
    return (firstManual ?? commits[0])?.id ?? null;
  }, [commits, selectedCommitId]);

  const activeCommit = useMemo(
    () => commits.find((commit) => commit.id === activeCommitId) ?? null,
    [commits, activeCommitId],
  );

  const treeQuery = useQuery(commitTreeQueryOptions(activeCommitId ?? ""));
  const commitItems = treeQuery.data?.items;

  const commitTreeRows = useMemo(
    () => flattenTree(buildTree(commitItems ?? [])),
    [commitItems],
  );

  const currentItemIds = useMemo(
    () => new Set((workspace?.items ?? []).map((item) => item.id)),
    [workspace?.items],
  );

  const commitDocuments = useMemo(
    () => (commitItems ?? []).filter((item) => item.kind === "document"),
    [commitItems],
  );

  const activeDocId = useMemo(() => {
    if (
      selectedDocId &&
      commitDocuments.some((item) => item.id === selectedDocId)
    ) {
      return selectedDocId;
    }
    if (
      openDocumentId &&
      commitDocuments.some((item) => item.id === openDocumentId)
    ) {
      return openDocumentId;
    }
    return commitDocuments[0]?.id ?? null;
  }, [commitDocuments, selectedDocId, openDocumentId]);

  const activeDocItem = useMemo(
    () => commitDocuments.find((item) => item.id === activeDocId) ?? null,
    [commitDocuments, activeDocId],
  );

  const docQuery = useQuery(
    commitDocumentQueryOptions(activeCommitId ?? "", activeDocId ?? ""),
  );

  // Keep compare defaults aligned when switching commits or entering compare.
  const effectiveCompareBase =
    compareBaseId === WORKING_VERSION ||
    commits.some((commit) => commit.id === compareBaseId)
      ? compareBaseId
      : (activeCommitId ?? WORKING_VERSION);

  const effectiveCompareTarget =
    compareTargetId === WORKING_VERSION ||
    commits.some((commit) => commit.id === compareTargetId)
      ? compareTargetId
      : WORKING_VERSION;

  const needsWorkingContent =
    detailMode === "compare" &&
    activeDocId !== null &&
    currentItemIds.has(activeDocId) &&
    (effectiveCompareBase === WORKING_VERSION ||
      effectiveCompareTarget === WORKING_VERSION);

  const openDocReloadVersion = useReloadVersion(openDocumentId ?? "");
  const editorSnapshotVersion = useSyncExternalStore(
    editorBridge.subscribe,
    () => editorBridge.snapshotVersion,
  );

  const liveEditorSnapshot = useMemo(() => {
    if (!needsWorkingContent || !activeDocId || activeDocId !== openDocumentId)
      return null;
    if (openDocReloadVersion < 0) return null;
    return editorSnapshotVersion.length >= 0
      ? editorBridge.readSnapshot(activeDocId)
      : null;
  }, [
    needsWorkingContent,
    activeDocId,
    openDocumentId,
    editorBridge,
    openDocReloadVersion,
    editorSnapshotVersion,
  ]);

  const workingDocQuery = useQuery({
    ...workingDocumentContentQueryOptions(activeDocId ?? ""),
    enabled:
      needsWorkingContent &&
      activeDocId !== null &&
      liveEditorSnapshot === null,
  });

  const baseCommitDocQuery = useQuery({
    ...commitDocumentQueryOptions(
      effectiveCompareBase === WORKING_VERSION ? "" : effectiveCompareBase,
      activeDocId ?? "",
    ),
    enabled:
      detailMode === "compare" &&
      effectiveCompareBase !== WORKING_VERSION &&
      activeDocId !== null,
  });

  const targetCommitDocQuery = useQuery({
    ...commitDocumentQueryOptions(
      effectiveCompareTarget === WORKING_VERSION ? "" : effectiveCompareTarget,
      activeDocId ?? "",
    ),
    enabled:
      detailMode === "compare" &&
      effectiveCompareTarget !== WORKING_VERSION &&
      activeDocId !== null,
  });

  const workingMarkdown =
    liveEditorSnapshot?.markdown ?? workingDocQuery.data?.markdown ?? null;

  const compareBaseState = useMemo(() => {
    if (effectiveCompareBase === WORKING_VERSION) {
      if (!activeDocId || !currentItemIds.has(activeDocId)) {
        return { loading: false, missing: true, markdown: "" };
      }
      if (liveEditorSnapshot !== null) {
        return {
          loading: false,
          missing: false,
          markdown: liveEditorSnapshot.markdown,
        };
      }
      if (workingDocQuery.isPending) {
        return { loading: true, missing: false, markdown: "" };
      }
      if (isNotFound(workingDocQuery.error)) {
        return { loading: false, missing: true, markdown: "" };
      }
      return {
        loading: false,
        missing: false,
        markdown: workingMarkdown ?? "",
      };
    }
    if (baseCommitDocQuery.isPending) {
      return { loading: true, missing: false, markdown: "" };
    }
    if (isNotFound(baseCommitDocQuery.error)) {
      return { loading: false, missing: true, markdown: "" };
    }
    return {
      loading: false,
      missing: false,
      markdown: baseCommitDocQuery.data?.markdown ?? "",
    };
  }, [
    effectiveCompareBase,
    activeDocId,
    currentItemIds,
    liveEditorSnapshot,
    workingDocQuery.isPending,
    workingDocQuery.error,
    workingMarkdown,
    baseCommitDocQuery.isPending,
    baseCommitDocQuery.error,
    baseCommitDocQuery.data?.markdown,
  ]);

  const compareTargetState = useMemo(() => {
    if (effectiveCompareTarget === WORKING_VERSION) {
      if (!activeDocId || !currentItemIds.has(activeDocId)) {
        return { loading: false, missing: true, markdown: "" };
      }
      if (liveEditorSnapshot !== null) {
        return {
          loading: false,
          missing: false,
          markdown: liveEditorSnapshot.markdown,
        };
      }
      if (workingDocQuery.isPending) {
        return { loading: true, missing: false, markdown: "" };
      }
      if (isNotFound(workingDocQuery.error)) {
        return { loading: false, missing: true, markdown: "" };
      }
      return {
        loading: false,
        missing: false,
        markdown: workingMarkdown ?? "",
      };
    }
    if (targetCommitDocQuery.isPending) {
      return { loading: true, missing: false, markdown: "" };
    }
    if (isNotFound(targetCommitDocQuery.error)) {
      return { loading: false, missing: true, markdown: "" };
    }
    return {
      loading: false,
      missing: false,
      markdown: targetCommitDocQuery.data?.markdown ?? "",
    };
  }, [
    effectiveCompareTarget,
    activeDocId,
    currentItemIds,
    liveEditorSnapshot,
    workingDocQuery.isPending,
    workingDocQuery.error,
    workingMarkdown,
    targetCommitDocQuery.isPending,
    targetCommitDocQuery.error,
    targetCommitDocQuery.data?.markdown,
  ]);

  const diff = useMemo(() => {
    if (
      detailMode !== "compare" ||
      compareBaseState.loading ||
      compareTargetState.loading
    ) {
      return null;
    }
    return diffMarkdown(compareBaseState.markdown, compareTargetState.markdown);
  }, [
    detailMode,
    compareBaseState.loading,
    compareBaseState.markdown,
    compareTargetState.loading,
    compareTargetState.markdown,
  ]);

  const hasChanges =
    (workspace?.hasUncommittedChanges ?? false) || hasUnsettledSaves;
  // ADR 0015 allows an explicit commit whenever working changes exist or HEAD
  // is an automatic snapshot (even if the working tree matches the last manual
  // commit), so the writer can name and checkpoint the current state.
  const canCommit =
    workspace !== undefined &&
    (hasChanges ||
      (workspace.headCommitId !== null &&
        workspace.headCommitId !== workspace.latestManualCommitId));

  function selectCommit(commitId: string) {
    setSelectedCommitId(commitId);
    setCompareBaseId(commitId);
    setCompareTargetId(WORKING_VERSION);
  }

  function enterCompare() {
    if (activeCommitId) {
      setCompareBaseId(activeCommitId);
      setCompareTargetId(WORKING_VERSION);
    }
    setDetailMode("compare");
  }

  function toggleSnapshotGroup(groupId: string) {
    setExpandedGroups((current) => {
      const next = new Set(current);
      if (!next.delete(groupId)) next.add(groupId);
      return next;
    });
  }

  async function handleCommitSubmit(event: FormEvent) {
    event.preventDefault();
    if (committing || !canCommit) return;
    setCommitting(true);
    setErrorBanner(null);
    setStatusBanner(null);
    try {
      const flushed = await saveManager.flushAllAndWait();
      const trimmed = messageInput.trim();
      const created = await createCommit(
        trimmed.length > 0 ? { message: trimmed } : {},
      );
      setMessageInput("");
      setSelectedCommitId(created.id);
      setCompareBaseId(created.id);
      setCompareTargetId(WORKING_VERSION);
      await Promise.all([
        queryClient.invalidateQueries({
          queryKey: workspaceQueryOptions.queryKey,
        }),
        queryClient.invalidateQueries({ queryKey: commitsQueryKeyPrefix }),
        queryClient.invalidateQueries({ queryKey: progressQueryKeyPrefix }),
      ]);
      const flushNote = flushed
        ? ""
        : " Some unsaved edits could not be flushed first and remain in your open editor.";
      setStatusBanner({
        text: created.message
          ? `Committed “${created.message}”.${flushNote}`
          : `Committed workspace.${flushNote}`,
      });
    } catch (error) {
      setErrorBanner(problemMessage("commit", error));
    } finally {
      setCommitting(false);
    }
  }

  async function handleConfirmRestore() {
    if (!restoreTarget || restoring) return;
    const target = restoreTarget;
    setRestoring(true);
    setErrorBanner(null);
    setStatusBanner(null);
    try {
      // Flush pending autosave first so the service's pre-restore safety
      // snapshot captures the writer's latest keystrokes (ADR 0015).
      const flushed = await saveManager.flushAllAndWait();
      const openDocCouldChange =
        openDocumentId !== null &&
        (target.kind === "workspace" ||
          (target.kind === "document" && target.itemId === openDocumentId));
      const priorOpenRevision = openDocCouldChange
        ? (queryClient.getQueryData(
            documentQueryOptions(openDocumentId).queryKey,
          )?.revision ??
          queryClient.getQueryData(
            documentContentQueryOptions(openDocumentId).queryKey,
          )?.revision)
        : undefined;

      const body = target.kind === "workspace" ? {} : { itemId: target.itemId };
      const outcome = await createCommitRestore(target.commitId, body);

      // Refresh workspace tree and commit list (including any new safety snapshot).
      const freshWorkspace = await queryClient.fetchQuery({
        ...workspaceQueryOptions,
        staleTime: 0,
      });
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: commitsQueryKeyPrefix }),
        queryClient.invalidateQueries({ queryKey: progressQueryKeyPrefix }),
      ]);

      // Reconcile the currently open document per ADR 0015 & ADR 0005 only when
      // the restore could have affected it, preserving undo history otherwise.
      if (openDocCouldChange) {
        const stillExists = freshWorkspace.items.some(
          (item) => item.id === openDocumentId && item.kind === "document",
        );
        const unsettled = saveManager.hasUnsettled(openDocumentId);
        if (!stillExists) {
          if (!unsettled) {
            saveManager.discard([openDocumentId]);
            queryClient.removeQueries({
              queryKey: documentQueryOptions(openDocumentId).queryKey,
            });
            queryClient.removeQueries({
              queryKey: documentContentQueryOptions(openDocumentId).queryKey,
            });
            void navigate({ to: "/" });
          } else {
            // Unsaved text could not flush before restore; let ADR 0005
            // deleted-elsewhere recovery recreate it without data loss.
            saveManager.flushAll();
          }
        } else if (!unsettled) {
          const [, freshContent] = await Promise.all([
            queryClient.fetchQuery({
              ...documentQueryOptions(openDocumentId),
              staleTime: 0,
            }),
            queryClient.fetchQuery({
              ...documentContentQueryOptions(openDocumentId),
              staleTime: 0,
            }),
          ]);
          if (
            priorOpenRevision === undefined ||
            freshContent.revision !== priorOpenRevision
          ) {
            saveManager.markRestored(openDocumentId);
          }
        } else {
          // Unsaved text stayed local; flushing now triggers ADR 0005's
          // revision-checked conflict recovery rather than discarding edits.
          saveManager.flushAll();
        }
      }

      await queryClient.invalidateQueries({
        queryKey: workingContentQueryKeyPrefix,
      });

      const safetyNote = outcome.safetySnapshotId
        ? " Your previous working state was saved in an automatic snapshot."
        : "";
      const flushNote = flushed
        ? ""
        : " Unsaved edits that could not be saved beforehand remain in your open editor for recovery.";
      if (target.kind === "workspace") {
        setStatusBanner({
          text: `Restored workspace to “${target.commitLabel}”.${safetyNote}${flushNote}`,
        });
      } else if (target.kind === "document") {
        setStatusBanner({
          text: target.deleted
            ? `Recovered “${target.title}” from “${target.commitLabel}”.${safetyNote}${flushNote}`
            : `Restored “${target.title}” from “${target.commitLabel}”.${safetyNote}${flushNote}`,
          openDocId: target.itemId,
        });
      } else {
        setStatusBanner({
          text: `Recovered folder “${target.title}” from “${target.commitLabel}”.${safetyNote}${flushNote}`,
        });
      }
      setRestoreTarget(null);
    } catch (error) {
      setErrorBanner(problemMessage("restore", error));
      setRestoreTarget(null);
    } finally {
      setRestoring(false);
    }
  }

  const versionOptions = useMemo(() => {
    return [
      { id: WORKING_VERSION, label: "Working state" },
      ...commits.map((commit) => ({
        id: commit.id,
        label: versionOptionLabel(commit),
      })),
    ];
  }, [commits]);

  const readOnlyBlocks = useMemo(() => {
    const markdown = docQuery.data?.markdown ?? "";
    return markdown
      .replace(/\r\n/g, "\n")
      .split(/\n{2,}/)
      .map((block) => block.trimEnd())
      .filter((block) => block.length > 0);
  }, [docQuery.data?.markdown]);

  return (
    <section
      ref={containerRef}
      className={styles.view}
      aria-label="Workspace history"
    >
      <div className={styles.header}>
        <div className={styles.headerLeft}>
          <Button
            ref={backButtonRef}
            className={styles.backButton}
            data-focus-target=""
            onPress={onClose}
          >
            <ArrowLeft size={16} aria-hidden="true" />
            <span>
              {openDocumentId ? "Back to document" : "Back to workspace"}
            </span>
          </Button>
          <h2 className={styles.heading}>History</h2>
        </div>
        <div className={styles.headerRight}>
          {onOpenProgress ? (
            <Button className={styles.secondaryButton} onPress={onOpenProgress}>
              <BarChart3 size={15} aria-hidden="true" />
              <span>Writing progress</span>
            </Button>
          ) : null}
          <div
            className={`${styles.statusBadge} ${
              hasChanges
                ? styles.statusDirty
                : workspace?.latestManualCommitId
                  ? styles.statusClean
                  : ""
            }`}
            data-history-status={
              hasChanges
                ? "dirty"
                : workspace?.latestManualCommitId
                  ? "clean"
                  : "empty"
            }
          >
            {hasChanges
              ? "Uncommitted changes"
              : workspace?.latestManualCommitId
                ? "Up to date with latest commit"
                : "No commits yet"}
          </div>
        </div>
      </div>

      {workspace?.lastSnapshotError ? (
        <div role="alert" className={styles.bannerAlert}>
          <span>
            {snapshotErrorMessage(workspace.lastSnapshotError, workspace.items)}
          </span>
        </div>
      ) : null}

      {errorBanner ? (
        <div role="alert" className={styles.bannerAlert}>
          <span>{errorBanner}</span>
          <Button
            className={styles.bannerButton}
            onPress={() => setErrorBanner(null)}
          >
            Dismiss
          </Button>
        </div>
      ) : null}

      {statusBanner ? (
        <output aria-live="polite" className={styles.bannerStatus}>
          <span>{statusBanner.text}</span>
          <div className={styles.bannerActions}>
            {statusBanner.openDocId ? (
              <Button
                className={styles.bannerButton}
                onPress={() => {
                  const docId = statusBanner.openDocId;
                  setStatusBanner(null);
                  onClose();
                  if (docId) {
                    void navigate({
                      to: "/documents/$documentId",
                      params: { documentId: docId },
                    });
                  }
                }}
              >
                Open document
              </Button>
            ) : null}
            <Button
              className={styles.bannerButton}
              onPress={() => setStatusBanner(null)}
            >
              Dismiss
            </Button>
          </div>
        </output>
      ) : null}

      <form
        className={styles.commitForm}
        onSubmit={(event) => void handleCommitSubmit(event)}
      >
        <label htmlFor="history-commit-message" className={styles.srOnly}>
          Commit message
        </label>
        <Input
          id="history-commit-message"
          className={styles.commitInput}
          value={messageInput}
          onChange={(event) => setMessageInput(event.target.value)}
          placeholder="Describe what changed (optional)"
          maxLength={2000}
          disabled={committing}
        />
        <Button
          type="submit"
          className={styles.primaryButton}
          isDisabled={committing || !canCommit}
        >
          <GitCommitHorizontal size={16} aria-hidden="true" />
          <span>{committing ? "Committing…" : "Commit"}</span>
        </Button>
      </form>

      <div className={styles.columns}>
        <section className={styles.panel} aria-label="Commits">
          <div className={styles.panelHeader}>
            <h3 className={styles.sectionTitle}>Commits</h3>
          </div>
          <div className={styles.filters}>
            {openDocumentId ? (
              <fieldset className={styles.toggleGroup}>
                <legend className={styles.srOnly}>History scope</legend>
                <ToggleButton
                  className={styles.toggleButton}
                  isSelected={effectiveScope === "workspace"}
                  onChange={(selected) => {
                    if (selected) setScope("workspace");
                  }}
                >
                  Whole workspace
                </ToggleButton>
                <ToggleButton
                  className={styles.toggleButton}
                  isSelected={effectiveScope === "document"}
                  onChange={(selected) => {
                    if (selected) setScope("document");
                  }}
                >
                  Current document
                </ToggleButton>
              </fieldset>
            ) : null}
            <ToggleButton
              className={styles.toggleButton}
              isSelected={showAllSnapshots}
              onChange={setShowAllSnapshots}
            >
              Show all snapshots
            </ToggleButton>
          </div>

          {commitsQuery.isPending ? (
            <p className={styles.muted}>Loading commits…</p>
          ) : commitsQuery.isError ? (
            <p role="alert" className={styles.muted}>
              Couldn&apos;t load commit history.
            </p>
          ) : rows.length === 0 ? (
            <p className={styles.muted}>
              {effectiveScope === "document"
                ? "No commits changed this document yet."
                : "No commits yet. Commit your working state above to record your first checkpoint."}
            </p>
          ) : (
            <ul className={styles.commitList}>
              {rows.map((row) => {
                if (row.type === "commit") {
                  const { commit } = row;
                  const selected = commit.id === activeCommitId;
                  return (
                    <li key={commit.id}>
                      <Button
                        className={styles.commitItem}
                        {...(selected
                          ? { "aria-current": "true" as const }
                          : {})}
                        onPress={() => selectCommit(commit.id)}
                      >
                        <div className={styles.commitItemTop}>
                          <span className={styles.commitMessage}>
                            {commitTitle(commit)}
                          </span>
                          <span className={styles.kindTag}>
                            {commit.kind === "snapshot" ? "Snapshot" : "Commit"}
                          </span>
                        </div>
                        <div className={styles.commitMeta}>
                          <time dateTime={commit.createdAt}>
                            {formatTimestamp(commit.createdAt)}
                          </time>
                          <span>{formatCommitStats(commit)}</span>
                        </div>
                      </Button>
                    </li>
                  );
                }

                const isExpanded = expandedGroups.has(row.id);
                const label = snapshotGroupLabel(row.snapshots.length);
                return (
                  <li key={`group-${row.id}`}>
                    <Button
                      className={styles.snapshotGroupToggle}
                      aria-expanded={isExpanded}
                      onPress={() => toggleSnapshotGroup(row.id)}
                    >
                      <span className={styles.snapshotGroupLabel}>
                        {isExpanded ? (
                          <ChevronDown size={15} aria-hidden="true" />
                        ) : (
                          <ChevronRight size={15} aria-hidden="true" />
                        )}
                        <span>{label}</span>
                      </span>
                    </Button>
                    {isExpanded ? (
                      <ul className={styles.snapshotGroupList}>
                        {row.snapshots.map((snapshot) => {
                          const selected = snapshot.id === activeCommitId;
                          return (
                            <li key={snapshot.id}>
                              <Button
                                className={styles.commitItem}
                                {...(selected
                                  ? { "aria-current": "true" as const }
                                  : {})}
                                onPress={() => selectCommit(snapshot.id)}
                              >
                                <div className={styles.commitItemTop}>
                                  <span className={styles.commitMessage}>
                                    {commitTitle(snapshot)}
                                  </span>
                                  <span className={styles.kindTag}>
                                    Snapshot
                                  </span>
                                </div>
                                <div className={styles.commitMeta}>
                                  <time dateTime={snapshot.createdAt}>
                                    {formatTimestamp(snapshot.createdAt)}
                                  </time>
                                  <span>{formatCommitStats(snapshot)}</span>
                                </div>
                              </Button>
                            </li>
                          );
                        })}
                      </ul>
                    ) : null}
                  </li>
                );
              })}
            </ul>
          )}

          {commitsQuery.hasNextPage ? (
            <Button
              className={styles.secondaryButton}
              isDisabled={commitsQuery.isFetchingNextPage}
              onPress={() => void commitsQuery.fetchNextPage()}
            >
              {commitsQuery.isFetchingNextPage
                ? "Loading older commits…"
                : "Load older commits"}
            </Button>
          ) : null}
        </section>

        <section className={styles.panel} aria-label="Commit details">
          {!activeCommit ? (
            <p className={styles.muted}>
              Select a commit to browse its files, compare versions, or restore.
            </p>
          ) : (
            <>
              <div className={styles.commitDetailHeader}>
                <div>
                  <h3 className={styles.commitDetailTitle}>
                    {commitTitle(activeCommit)}
                  </h3>
                  <div className={styles.commitDetailMeta}>
                    <time dateTime={activeCommit.createdAt}>
                      {formatTimestamp(activeCommit.createdAt)}
                    </time>
                    <span className={styles.mono}>
                      {activeCommit.id.slice(0, 8)}
                    </span>
                    <span>{formatCommitStats(activeCommit)}</span>
                  </div>
                </div>
                <Button
                  className={styles.secondaryButton}
                  onPress={() =>
                    setRestoreTarget({
                      kind: "workspace",
                      commitId: activeCommit.id,
                      commitLabel: commitTitle(activeCommit),
                    })
                  }
                >
                  <RotateCcw size={15} aria-hidden="true" />
                  <span>Restore workspace</span>
                </Button>
              </div>

              <div>
                <h3 className={styles.sectionTitle}>Files in this commit</h3>
                {treeQuery.isPending ? (
                  <p className={styles.muted}>Loading files…</p>
                ) : treeQuery.isError ? (
                  <p role="alert" className={styles.muted}>
                    Couldn&apos;t load the tree for this commit.
                  </p>
                ) : commitTreeRows.length === 0 ? (
                  <p className={styles.muted}>
                    This commit captured an empty workspace.
                  </p>
                ) : (
                  <ul className={styles.treeList}>
                    {commitTreeRows.map(({ node, depth }) => {
                      const deleted = !currentItemIds.has(node.id);
                      const paddingStyle = {
                        paddingInlineStart: `${depth * 1 + 0.5}rem`,
                      };
                      if (node.kind === "folder") {
                        const descendants =
                          subtreeIds(commitItems ?? [], node.id).length - 1;
                        return (
                          <li key={node.id} className={styles.treeRow}>
                            <div
                              className={styles.treeFolderRow}
                              style={paddingStyle}
                            >
                              <Folder size={15} aria-hidden="true" />
                              <span className={styles.treeTitle}>
                                {node.title}
                              </span>
                              {deleted ? (
                                <span className={styles.deletedBadge}>
                                  Deleted
                                </span>
                              ) : null}
                            </div>
                            {deleted ? (
                              <Button
                                className={styles.smallAction}
                                aria-label={`Recover folder ${node.title}`}
                                onPress={() =>
                                  setRestoreTarget({
                                    kind: "folder",
                                    commitId: activeCommit.id,
                                    commitLabel: commitTitle(activeCommit),
                                    itemId: node.id,
                                    title: node.title,
                                    descendants,
                                  })
                                }
                              >
                                Recover folder
                              </Button>
                            ) : null}
                          </li>
                        );
                      }
                      const selected = node.id === activeDocId;
                      return (
                        <li key={node.id} className={styles.treeRow}>
                          <Button
                            className={styles.treeButton}
                            style={paddingStyle}
                            {...(selected
                              ? { "aria-current": "true" as const }
                              : {})}
                            onPress={() => setSelectedDocId(node.id)}
                          >
                            <FileText size={15} aria-hidden="true" />
                            <span className={styles.treeTitle}>
                              {node.title}
                            </span>
                            {deleted ? (
                              <span className={styles.deletedBadge}>
                                Deleted
                              </span>
                            ) : null}
                          </Button>
                        </li>
                      );
                    })}
                  </ul>
                )}
              </div>

              {activeDocItem ? (
                <div className={styles.docSection}>
                  <div className={styles.docHeader}>
                    <div className={styles.docTitleGroup}>
                      <h3
                        className={styles.docTitle}
                        lang={activeDocItem.language ?? undefined}
                      >
                        {activeDocItem.title}
                      </h3>
                      {activeDocItem.language ? (
                        <span className={styles.kindTag}>
                          {languageName(activeDocItem.language)}
                        </span>
                      ) : null}
                      {!currentItemIds.has(activeDocItem.id) ? (
                        <span className={styles.deletedBadge}>Deleted</span>
                      ) : null}
                    </div>
                    <div className={styles.docActions}>
                      <fieldset className={styles.toggleGroup}>
                        <legend className={styles.srOnly}>
                          Document view mode
                        </legend>
                        <ToggleButton
                          className={styles.toggleButton}
                          isSelected={detailMode === "read"}
                          onChange={(selected) => {
                            if (selected) setDetailMode("read");
                          }}
                        >
                          Read
                        </ToggleButton>
                        <ToggleButton
                          className={styles.toggleButton}
                          isSelected={detailMode === "compare"}
                          onChange={(selected) => {
                            if (selected) enterCompare();
                          }}
                        >
                          Compare
                        </ToggleButton>
                      </fieldset>
                      <Button
                        className={styles.secondaryButton}
                        onPress={() =>
                          setRestoreTarget({
                            kind: "document",
                            commitId: activeCommit.id,
                            commitLabel: commitTitle(activeCommit),
                            itemId: activeDocItem.id,
                            title: activeDocItem.title,
                            deleted: !currentItemIds.has(activeDocItem.id),
                          })
                        }
                      >
                        <RotateCcw size={15} aria-hidden="true" />
                        <span>
                          {currentItemIds.has(activeDocItem.id)
                            ? "Restore document"
                            : "Recover document"}
                        </span>
                      </Button>
                    </div>
                  </div>

                  {detailMode === "read" ? (
                    docQuery.isPending ? (
                      <p className={styles.muted}>Loading document…</p>
                    ) : docQuery.isError ? (
                      <p role="alert" className={styles.muted}>
                        Couldn&apos;t read this document at this commit.
                      </p>
                    ) : (
                      <>
                        <p className={styles.muted}>
                          Read-only snapshot from {commitTitle(activeCommit)}
                        </p>
                        <div
                          className={styles.readOnlyPage}
                          lang={docQuery.data.language}
                          data-history-readonly=""
                        >
                          {readOnlyBlocks.length === 0 ? (
                            <p className={styles.emptyProse}>
                              (Empty document at this commit.)
                            </p>
                          ) : (
                            readOnlyBlocks.map((block, index) => (
                              <p key={index} className={styles.readOnlyBlock}>
                                {block}
                              </p>
                            ))
                          )}
                        </div>
                      </>
                    )
                  ) : (
                    <>
                      <div className={styles.compareControls}>
                        <Select
                          className={styles.selectField}
                          value={effectiveCompareBase}
                          onChange={(key: Key | null) => {
                            if (typeof key === "string") setCompareBaseId(key);
                          }}
                        >
                          <Label className={styles.selectLabel}>
                            Compare from
                          </Label>
                          <Button className={styles.selectTrigger}>
                            <SelectValue className={styles.selectValue} />
                            <ChevronDown size={14} aria-hidden="true" />
                          </Button>
                          <Popover
                            className={styles.selectPopover}
                            placement="bottom start"
                            offset={4}
                          >
                            <ListBox
                              className={styles.selectList}
                              items={versionOptions}
                            >
                              {(option) => (
                                <ListBoxItem
                                  id={option.id}
                                  textValue={option.label}
                                  className={styles.selectOption}
                                >
                                  {({ isSelected }) => (
                                    <>
                                      <span>{option.label}</span>
                                      {isSelected ? (
                                        <Check size={14} aria-hidden="true" />
                                      ) : null}
                                    </>
                                  )}
                                </ListBoxItem>
                              )}
                            </ListBox>
                          </Popover>
                        </Select>

                        <Select
                          className={styles.selectField}
                          value={effectiveCompareTarget}
                          onChange={(key: Key | null) => {
                            if (typeof key === "string")
                              setCompareTargetId(key);
                          }}
                        >
                          <Label className={styles.selectLabel}>
                            Compare to
                          </Label>
                          <Button className={styles.selectTrigger}>
                            <SelectValue className={styles.selectValue} />
                            <ChevronDown size={14} aria-hidden="true" />
                          </Button>
                          <Popover
                            className={styles.selectPopover}
                            placement="bottom start"
                            offset={4}
                          >
                            <ListBox
                              className={styles.selectList}
                              items={versionOptions}
                            >
                              {(option) => (
                                <ListBoxItem
                                  id={option.id}
                                  textValue={option.label}
                                  className={styles.selectOption}
                                >
                                  {({ isSelected }) => (
                                    <>
                                      <span>{option.label}</span>
                                      {isSelected ? (
                                        <Check size={14} aria-hidden="true" />
                                      ) : null}
                                    </>
                                  )}
                                </ListBoxItem>
                              )}
                            </ListBox>
                          </Popover>
                        </Select>
                      </div>

                      {compareBaseState.loading ||
                      compareTargetState.loading ? (
                        <p className={styles.muted}>Comparing versions…</p>
                      ) : diff ? (
                        <>
                          <p className={styles.diffSummary}>
                            {compareBaseState.missing &&
                            compareTargetState.missing
                              ? "This document does not exist in either version."
                              : compareBaseState.missing
                                ? `Document did not exist in the base version · +${diff.addedLines} ${diff.addedLines === 1 ? "line" : "lines"}`
                                : compareTargetState.missing
                                  ? `Document is absent from the target version · -${diff.removedLines} ${diff.removedLines === 1 ? "line" : "lines"}`
                                  : !diff.changed
                                    ? "No differences between these versions."
                                    : diff.simplified
                                      ? `Simplified comparison (large change) · +${diff.addedLines} ${diff.addedLines === 1 ? "line" : "lines"} added, -${diff.removedLines} ${diff.removedLines === 1 ? "line" : "lines"} removed`
                                      : `+${diff.addedLines} ${diff.addedLines === 1 ? "line" : "lines"} added, -${diff.removedLines} ${diff.removedLines === 1 ? "line" : "lines"} removed`}
                          </p>
                          <div
                            className={styles.diffBox}
                            lang={activeDocItem.language ?? undefined}
                            data-history-diff=""
                          >
                            {diff.lines.map((line, index) => (
                              <div
                                key={index}
                                className={`${styles.diffLine} ${
                                  line.kind === "added"
                                    ? styles.diffAdded
                                    : line.kind === "removed"
                                      ? styles.diffRemoved
                                      : styles.diffEqual
                                }`}
                                data-diff-kind={line.kind}
                              >
                                <span
                                  className={styles.diffMarker}
                                  aria-hidden="true"
                                >
                                  {line.kind === "added"
                                    ? "+"
                                    : line.kind === "removed"
                                      ? "−"
                                      : " "}
                                </span>
                                <span>
                                  {line.kind !== "equal" && line.segments
                                    ? renderSegments(line.segments)
                                    : line.text || "\u00a0"}
                                </span>
                              </div>
                            ))}
                          </div>
                        </>
                      ) : null}
                    </>
                  )}
                </div>
              ) : null}
            </>
          )}
        </section>
      </div>

      {restoreTarget ? (
        <HistoryRestoreDialog
          target={restoreTarget}
          restoring={restoring}
          onConfirm={() => void handleConfirmRestore()}
          onClose={() => setRestoreTarget(null)}
        />
      ) : null}
    </section>
  );
}
