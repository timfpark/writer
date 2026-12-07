import { useQuery } from "@tanstack/react-query";
import {
  ArrowLeft,
  ChevronDown,
  FileText,
  Folder,
  History,
  RefreshCw,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import {
  Button,
  Label,
  ListBox,
  ListBoxItem,
  Popover,
  Select,
  SelectValue,
  ToggleButton,
  type Key,
} from "react-aria-components";
import type { ItemStats, ProgressBucket, ProgressGroupBy } from "../api/client";
import { progressQueryOptions } from "../api/progressQueries";
import { ServiceError, workspaceQueryOptions } from "../api/queries";
import { buildTree, type TreeNode } from "../api/workspaceTree";
import {
  bucketHeading,
  bucketMetrics,
  bucketSubtitle,
  formatCount,
  formatShortDate,
  formatSigned,
  localDateIso,
  localTzOffsetMin,
  maxBucketActivity,
  presetDateRange,
  type ProgressMetric,
  type RangePreset,
} from "./progressFormatting";
import styles from "./ProgressView.module.css";

interface ProgressViewProps {
  openDocumentId: string | null;
  onClose: () => void;
  onOpenHistory?: () => void;
}

const WORKSPACE_SCOPE = "__workspace__";

type ItemFilter = "all" | "document" | "folder";

interface ScopeOption {
  id: string;
  label: string;
  kind: "workspace" | "folder" | "document";
  deleted?: boolean;
}

function flattenWorkspaceOptions(
  nodes: readonly TreeNode[],
  depth = 0,
): ScopeOption[] {
  const options: ScopeOption[] = [];
  const indent = depth > 0 ? "\u00A0\u00A0".repeat(depth) : "";
  for (const node of nodes) {
    const prefix = node.kind === "folder" ? "Folder: " : "";
    options.push({
      id: node.id,
      label: `${indent}${prefix}${node.title}`,
      kind: node.kind,
    });
    if (node.children.length > 0) {
      options.push(...flattenWorkspaceOptions(node.children, depth + 1));
    }
  }
  return options;
}

function progressErrorMessage(error: unknown): string {
  const problem = error instanceof ServiceError ? error.problem : undefined;
  if (!problem) {
    return "Couldn't reach the service to load writing progress.";
  }
  switch (problem.code) {
    case "malformedRequest":
      return "That date range or grouping can't be shown (max 366 days by day, or 500 commits by commit). Try a narrower date range.";
    case "notFound":
      return "That document or folder could not be found in the workspace or its history.";
    default:
      return `The service reported an error (HTTP ${problem.status}).`;
  }
}

// ADR 0015 writing progress view: tracks words and characters added, removed,
// net change, and cumulative totals over days or commits for the whole
// workspace, any folder subtree, or any document (including renamed, moved,
// and deleted items).
export function ProgressView({
  openDocumentId,
  onClose,
  onOpenHistory,
}: ProgressViewProps) {
  const containerRef = useRef<HTMLElement>(null);
  const backButtonRef = useRef<HTMLButtonElement>(null);
  const barRefs = useRef<Map<string, HTMLButtonElement>>(new Map());

  const today = useMemo(() => localDateIso(), []);
  const tzOffsetMin = useMemo(() => localTzOffsetMin(), []);
  const initialRange = useMemo(() => presetDateRange("30d", today), [today]);

  const [scopeId, setScopeId] = useState<string>(WORKSPACE_SCOPE);
  const [deletedScopeTitle, setDeletedScopeTitle] = useState<string | null>(
    null,
  );
  const [preset, setPreset] = useState<RangePreset>("30d");
  const [fromDate, setFromDate] = useState<string>(initialRange.from);
  const [toDate, setToDate] = useState<string>(initialRange.to);
  const [groupBy, setGroupBy] = useState<ProgressGroupBy>("day");
  const [metric, setMetric] = useState<ProgressMetric>("words");
  const [itemFilter, setItemFilter] = useState<ItemFilter>("all");
  const [showQuietDays, setShowQuietDays] = useState(false);
  const [selectedBucketKey, setSelectedBucketKey] = useState<string | null>(
    null,
  );

  // Focus back button on open, matching HistoryView.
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

  // Allow Escape to return to the writing surface when not inside a popup or input.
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
      if (
        active instanceof HTMLElement &&
        (active.matches("input, textarea") || active.isContentEditable)
      ) {
        return;
      }
      const inViewOrWriting =
        active === null ||
        active === document.body ||
        Boolean(containerRef.current?.contains(active)) ||
        Boolean(active.closest("[data-region='writing']"));
      if (!inViewOrWriting) return;
      event.preventDefault();
      onClose();
    }
    globalThis.addEventListener("keydown", onKeyDown);
    return () => globalThis.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  const workspaceQuery = useQuery(workspaceQueryOptions);
  const workspaceItems = workspaceQuery.data?.items;

  const scopeOptions = useMemo(() => {
    const base: ScopeOption[] = [
      { id: WORKSPACE_SCOPE, label: "Whole workspace", kind: "workspace" },
      ...flattenWorkspaceOptions(buildTree(workspaceItems ?? [])),
    ];
    if (
      scopeId !== WORKSPACE_SCOPE &&
      !base.some((option) => option.id === scopeId)
    ) {
      base.push({
        id: scopeId,
        label: deletedScopeTitle
          ? `${deletedScopeTitle} (deleted)`
          : "Deleted item",
        kind: "document",
        deleted: true,
      });
    }
    return base;
  }, [workspaceItems, scopeId, deletedScopeTitle]);

  const activeScopeOption = useMemo(
    () =>
      scopeOptions.find((option) => option.id === scopeId) ?? scopeOptions[0],
    [scopeOptions, scopeId],
  );

  const queryParams = useMemo(
    () => ({
      from: fromDate,
      to: toDate,
      ...(scopeId !== WORKSPACE_SCOPE ? { itemId: scopeId } : {}),
      groupBy,
      tzOffsetMin,
    }),
    [fromDate, toDate, scopeId, groupBy, tzOffsetMin],
  );

  const progressQuery = useQuery(progressQueryOptions(queryParams));
  const report = progressQuery.data;

  const buckets = useMemo(() => report?.buckets ?? [], [report?.buckets]);
  const maxActivity = useMemo(
    () => maxBucketActivity(buckets, metric),
    [buckets, metric],
  );

  // Pick the selected bucket, defaulting to the most recent active bucket (or latest bucket).
  const activeBucket: ProgressBucket | null = useMemo(() => {
    if (buckets.length === 0) return null;
    if (selectedBucketKey) {
      const match = buckets.find((bucket) => bucket.key === selectedBucketKey);
      if (match) return match;
    }
    for (let i = buckets.length - 1; i >= 0; i -= 1) {
      const candidate = buckets[i]!;
      const { added, removed } = bucketMetrics(candidate, metric);
      if (added > 0 || removed > 0 || candidate.commitCount > 0) {
        return candidate;
      }
    }
    return buckets.at(-1) ?? null;
  }, [buckets, selectedBucketKey, metric]);

  const tableBuckets = useMemo(() => {
    if (groupBy === "commit" || showQuietDays || buckets.length <= 7) {
      return buckets;
    }
    const active = buckets.filter(
      (b) =>
        b.commitCount > 0 ||
        b.wordsAdded > 0 ||
        b.wordsRemoved > 0 ||
        b.charsAdded > 0 ||
        b.charsRemoved > 0,
    );
    return active;
  }, [buckets, groupBy, showQuietDays]);

  const hiddenQuietDayCount =
    groupBy === "day" && buckets.length > 7
      ? buckets.length -
        buckets.filter(
          (b) =>
            b.commitCount > 0 ||
            b.wordsAdded > 0 ||
            b.wordsRemoved > 0 ||
            b.charsAdded > 0 ||
            b.charsRemoved > 0,
        ).length
      : 0;

  const filteredItems = useMemo(() => {
    const items = report?.byItem ?? [];
    if (itemFilter === "all") return items;
    return items.filter((item) => item.kind === itemFilter);
  }, [report?.byItem, itemFilter]);

  function applyPreset(nextPreset: Exclude<RangePreset, "custom">) {
    setPreset(nextPreset);
    const range = presetDateRange(nextPreset, today);
    setFromDate(range.from);
    setToDate(range.to);
  }

  function selectScope(key: Key | null) {
    if (key === null) return;
    const next = String(key);
    setScopeId(next);
    if (next === WORKSPACE_SCOPE) {
      setDeletedScopeTitle(null);
    }
    setSelectedBucketKey(null);
  }

  function drillIntoItem(item: ItemStats) {
    setScopeId(item.itemId);
    setDeletedScopeTitle(item.deleted ? item.title : null);
    setSelectedBucketKey(null);
  }

  function handleBarKeyDown(index: number, key: string) {
    let nextIndex: number | null = null;
    if (key === "ArrowRight")
      nextIndex = Math.min(buckets.length - 1, index + 1);
    else if (key === "ArrowLeft") nextIndex = Math.max(0, index - 1);
    else if (key === "Home") nextIndex = 0;
    else if (key === "End") nextIndex = buckets.length - 1;
    if (nextIndex === null || nextIndex === index) return;
    const target = buckets[nextIndex];
    if (!target) return;
    setSelectedBucketKey(target.key);
    barRefs.current.get(target.key)?.focus();
  }

  const unitLabel = metric === "words" ? "words" : "characters";
  const totalsAdded = report
    ? metric === "words"
      ? report.totals.wordsAdded
      : report.totals.charsAdded
    : 0;
  const totalsRemoved = report
    ? metric === "words"
      ? report.totals.wordsRemoved
      : report.totals.charsRemoved
    : 0;
  const totalsNet = report
    ? metric === "words"
      ? report.totals.netWords
      : report.totals.netChars
    : 0;
  const totalsEnd = report
    ? metric === "words"
      ? report.totals.totalWords
      : report.totals.totalChars
    : 0;

  return (
    <section
      ref={containerRef}
      className={styles.view}
      aria-label="Writing progress"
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
          <h2 className={styles.heading}>Writing progress</h2>
        </div>
        <div className={styles.headerRight}>
          {openDocumentId && scopeId !== openDocumentId ? (
            <Button
              className={styles.secondaryButton}
              onPress={() => {
                setScopeId(openDocumentId);
                setDeletedScopeTitle(null);
              }}
            >
              Current document
            </Button>
          ) : null}
          {scopeId !== WORKSPACE_SCOPE ? (
            <Button
              className={styles.secondaryButton}
              onPress={() => {
                setScopeId(WORKSPACE_SCOPE);
                setDeletedScopeTitle(null);
              }}
            >
              Whole workspace
            </Button>
          ) : null}
          {onOpenHistory ? (
            <Button className={styles.secondaryButton} onPress={onOpenHistory}>
              <History size={16} aria-hidden="true" />
              <span>History</span>
            </Button>
          ) : null}
        </div>
      </div>

      <div className={styles.controls}>
        <Select
          className={styles.selectField}
          selectedKey={scopeId}
          onSelectionChange={selectScope}
        >
          <Label className={styles.controlLabel}>Scope</Label>
          <Button className={styles.selectButton}>
            <SelectValue className={styles.selectValue} />
            <ChevronDown size={15} aria-hidden="true" />
          </Button>
          <Popover className={styles.popover}>
            <ListBox className={styles.listBox} items={scopeOptions}>
              {(option) => (
                <ListBoxItem
                  id={option.id}
                  textValue={option.label}
                  className={styles.listBoxItem}
                >
                  {option.label}
                </ListBoxItem>
              )}
            </ListBox>
          </Popover>
        </Select>

        <div className={styles.controlGroup}>
          <span className={styles.controlLabel} id="progress-range-label">
            Range
          </span>
          <fieldset
            className={styles.toggleGroup}
            aria-labelledby="progress-range-label"
          >
            {(
              [
                ["7d", "7 days"],
                ["30d", "30 days"],
                ["90d", "90 days"],
                ["365d", "1 year"],
              ] as const
            ).map(([key, label]) => (
              <ToggleButton
                key={key}
                className={styles.toggleButton}
                isSelected={preset === key}
                onChange={(selected) => {
                  if (selected) applyPreset(key);
                }}
              >
                {label}
              </ToggleButton>
            ))}
            <ToggleButton
              className={styles.toggleButton}
              isSelected={preset === "custom"}
              onChange={(selected) => {
                if (selected) setPreset("custom");
              }}
            >
              Custom
            </ToggleButton>
          </fieldset>
        </div>

        {preset === "custom" ? (
          <div className={styles.dateInputs}>
            <label className={styles.controlGroup}>
              <span className={styles.controlLabel}>From</span>
              <input
                type="date"
                className={styles.dateInput}
                value={fromDate}
                max={toDate}
                onChange={(event) => {
                  if (event.target.value) setFromDate(event.target.value);
                }}
              />
            </label>
            <label className={styles.controlGroup}>
              <span className={styles.controlLabel}>To</span>
              <input
                type="date"
                className={styles.dateInput}
                value={toDate}
                min={fromDate}
                onChange={(event) => {
                  if (event.target.value) setToDate(event.target.value);
                }}
              />
            </label>
          </div>
        ) : null}

        <div className={styles.controlGroup}>
          <span className={styles.controlLabel} id="progress-groupby-label">
            Group by
          </span>
          <fieldset
            className={styles.toggleGroup}
            aria-labelledby="progress-groupby-label"
          >
            <ToggleButton
              className={styles.toggleButton}
              isSelected={groupBy === "day"}
              onChange={(selected) => {
                if (selected) {
                  setGroupBy("day");
                  setSelectedBucketKey(null);
                }
              }}
            >
              By day
            </ToggleButton>
            <ToggleButton
              className={styles.toggleButton}
              isSelected={groupBy === "commit"}
              onChange={(selected) => {
                if (selected) {
                  setGroupBy("commit");
                  setSelectedBucketKey(null);
                }
              }}
            >
              By commit
            </ToggleButton>
          </fieldset>
        </div>

        <div className={styles.controlGroup}>
          <span className={styles.controlLabel} id="progress-metric-label">
            Measure
          </span>
          <fieldset
            className={styles.toggleGroup}
            aria-labelledby="progress-metric-label"
          >
            <ToggleButton
              className={styles.toggleButton}
              isSelected={metric === "words"}
              onChange={(selected) => {
                if (selected) setMetric("words");
              }}
            >
              Words
            </ToggleButton>
            <ToggleButton
              className={styles.toggleButton}
              isSelected={metric === "chars"}
              onChange={(selected) => {
                if (selected) setMetric("chars");
              }}
            >
              Characters
            </ToggleButton>
          </fieldset>
        </div>
      </div>

      {progressQuery.isError ? (
        <div role="alert" className={styles.bannerAlert}>
          <span>{progressErrorMessage(progressQuery.error)}</span>
          <Button
            className={styles.secondaryButton}
            onPress={() => void progressQuery.refetch()}
          >
            <RefreshCw size={15} aria-hidden="true" />
            <span>Retry</span>
          </Button>
        </div>
      ) : null}

      {progressQuery.isPending ? (
        <p className={styles.muted} aria-busy="true">
          Loading writing progress…
        </p>
      ) : report ? (
        <>
          <section className={styles.summaryGrid} aria-label="Progress summary">
            <div className={styles.summaryCard}>
              <span className={styles.summaryLabel}>
                {metric === "words" ? "Words added" : "Characters added"}
              </span>
              <span className={`${styles.summaryValue} ${styles.summaryAdded}`}>
                +{formatCount(totalsAdded)}
              </span>
              <span className={styles.summarySub}>Drafted and revised</span>
            </div>
            <div className={styles.summaryCard}>
              <span className={styles.summaryLabel}>
                {metric === "words" ? "Words removed" : "Characters removed"}
              </span>
              <span
                className={`${styles.summaryValue} ${styles.summaryRemoved}`}
              >
                -{formatCount(totalsRemoved)}
              </span>
              <span className={styles.summarySub}>Cut or replaced</span>
            </div>
            <div className={styles.summaryCard}>
              <span className={styles.summaryLabel}>Net change</span>
              <span className={styles.summaryValue}>
                {formatSigned(totalsNet)}
              </span>
              <span className={styles.summarySub}>
                {report.totals.commitCount === 1
                  ? "1 commit in range"
                  : `${formatCount(report.totals.commitCount)} commits in range`}
              </span>
            </div>
            <div className={styles.summaryCard}>
              <span className={styles.summaryLabel}>
                {metric === "words" ? "Total words" : "Total characters"}
              </span>
              <span className={styles.summaryValue}>
                {formatCount(totalsEnd)}
              </span>
              <span className={styles.summarySub}>
                {activeScopeOption?.label.trim() ?? "Whole workspace"}
              </span>
            </div>
          </section>

          <section className={styles.panel} aria-label="Progress over time">
            <div className={styles.panelHeader}>
              <h3 className={styles.sectionTitle}>
                {groupBy === "day" ? "Daily activity" : "Activity by commit"}
              </h3>
              <div className={styles.legend}>
                <span className={styles.legendItem}>
                  <span className={styles.swatchAdded} aria-hidden="true" />
                  <span>Added</span>
                </span>
                <span className={styles.legendItem}>
                  <span className={styles.swatchRemoved} aria-hidden="true" />
                  <span>Removed</span>
                </span>
              </div>
            </div>

            {buckets.length === 0 ? (
              <p className={styles.muted}>
                No commits recorded in this range yet.
              </p>
            ) : (
              <>
                <div className={styles.chartWrap}>
                  <ul
                    className={styles.chartList}
                    aria-label={
                      groupBy === "day"
                        ? "Daily writing chart"
                        : "Commit writing chart"
                    }
                  >
                    {buckets.map((bucket, index) => {
                      const { added, removed, total } = bucketMetrics(
                        bucket,
                        metric,
                      );
                      const addedPct =
                        maxActivity > 0 && added > 0
                          ? Math.max(4, Math.round((added / maxActivity) * 100))
                          : 0;
                      const removedPct =
                        maxActivity > 0 && removed > 0
                          ? Math.max(
                              4,
                              Math.round((removed / maxActivity) * 100),
                            )
                          : 0;
                      const isSelected = activeBucket?.key === bucket.key;
                      const shortLabel =
                        groupBy === "day"
                          ? formatShortDate(bucket.date)
                          : `#${index + 1}`;
                      const namePrefix =
                        groupBy === "day"
                          ? bucketHeading(bucket)
                          : `${shortLabel} ${bucketHeading(bucket)}`;
                      const ariaLabel = `${namePrefix}: +${formatCount(added)} ${unitLabel} added, -${formatCount(removed)} ${unitLabel} removed, ${formatCount(total)} total ${unitLabel}`;
                      return (
                        <li key={bucket.key} className={styles.chartItem}>
                          <Button
                            ref={(el) => {
                              if (el) barRefs.current.set(bucket.key, el);
                              else barRefs.current.delete(bucket.key);
                            }}
                            className={styles.barButton}
                            aria-label={ariaLabel}
                            aria-pressed={isSelected}
                            onPress={() => setSelectedBucketKey(bucket.key)}
                            onKeyDown={(event) => {
                              if (
                                event.key === "ArrowLeft" ||
                                event.key === "ArrowRight" ||
                                event.key === "Home" ||
                                event.key === "End"
                              ) {
                                event.preventDefault();
                                handleBarKeyDown(index, event.key);
                              }
                            }}
                          >
                            <span className={styles.barPair} aria-hidden="true">
                              <span
                                className={styles.barAdded}
                                style={{ blockSize: `${addedPct}%` }}
                              />
                              <span
                                className={styles.barRemoved}
                                style={{ blockSize: `${removedPct}%` }}
                              />
                            </span>
                            <span
                              className={styles.barLabel}
                              aria-hidden="true"
                            >
                              {shortLabel}
                            </span>
                          </Button>
                        </li>
                      );
                    })}
                  </ul>
                </div>

                {activeBucket ? (
                  <output aria-live="polite" className={styles.readout}>
                    <div>
                      <span className={styles.readoutTitle}>
                        {bucketHeading(activeBucket)}
                      </span>{" "}
                      <span className={styles.muted}>
                        ({bucketSubtitle(activeBucket)})
                      </span>
                    </div>
                    <div className={styles.readoutStats}>
                      <span className={styles.addedCell}>
                        +
                        {formatCount(bucketMetrics(activeBucket, metric).added)}
                      </span>
                      <span className={styles.removedCell}>
                        -
                        {formatCount(
                          bucketMetrics(activeBucket, metric).removed,
                        )}
                      </span>
                      <span>
                        Net{" "}
                        {formatSigned(bucketMetrics(activeBucket, metric).net)}
                      </span>
                      <span>
                        Total{" "}
                        {formatCount(bucketMetrics(activeBucket, metric).total)}{" "}
                        {unitLabel}
                      </span>
                    </div>
                  </output>
                ) : null}

                <div className={styles.panelHeader}>
                  <h4 className={styles.sectionTitle}>
                    {groupBy === "day" ? "Daily breakdown" : "Commit breakdown"}
                  </h4>
                  {hiddenQuietDayCount > 0 ? (
                    <ToggleButton
                      className={styles.toggleButton}
                      isSelected={showQuietDays}
                      onChange={setShowQuietDays}
                    >
                      {showQuietDays
                        ? "Hide quiet days"
                        : `Show ${hiddenQuietDayCount} quiet days`}
                    </ToggleButton>
                  ) : null}
                </div>

                {tableBuckets.length === 0 ? (
                  <p className={styles.muted}>
                    No writing activity recorded in this date range.
                  </p>
                ) : (
                  <div className={styles.tableWrap}>
                    <table className={styles.table}>
                      <thead>
                        <tr>
                          <th scope="col">
                            {groupBy === "day" ? "Date" : "Commit"}
                          </th>
                          <th scope="col" className={styles.num}>
                            Added
                          </th>
                          <th scope="col" className={styles.num}>
                            Removed
                          </th>
                          <th scope="col" className={styles.num}>
                            Net
                          </th>
                          <th scope="col" className={styles.num}>
                            Total
                          </th>
                          {groupBy === "day" ? (
                            <th scope="col" className={styles.num}>
                              Commits
                            </th>
                          ) : null}
                        </tr>
                      </thead>
                      <tbody>
                        {tableBuckets.map((bucket) => {
                          const { added, removed, net, total } = bucketMetrics(
                            bucket,
                            metric,
                          );
                          return (
                            <tr key={bucket.key}>
                              <th scope="row">
                                {bucketHeading(bucket)}
                                {bucket.commitId !== null ? (
                                  <>
                                    {" "}
                                    <span className={styles.muted}>
                                      ({bucket.date})
                                    </span>
                                  </>
                                ) : null}
                              </th>
                              <td
                                className={`${styles.num} ${styles.addedCell}`}
                              >
                                +{formatCount(added)}
                              </td>
                              <td
                                className={`${styles.num} ${styles.removedCell}`}
                              >
                                -{formatCount(removed)}
                              </td>
                              <td className={styles.num}>
                                {formatSigned(net)}
                              </td>
                              <td className={styles.num}>
                                {formatCount(total)}
                              </td>
                              {groupBy === "day" ? (
                                <td className={styles.num}>
                                  {formatCount(bucket.commitCount)}
                                </td>
                              ) : null}
                            </tr>
                          );
                        })}
                      </tbody>
                    </table>
                  </div>
                )}
              </>
            )}
          </section>

          <section className={styles.panel} aria-label="Documents and folders">
            <div className={styles.panelHeader}>
              <h3 className={styles.sectionTitle}>Documents and folders</h3>
              {activeScopeOption?.kind !== "document" ? (
                <fieldset className={styles.toggleGroup}>
                  <legend className={styles.srOnly}>Filter items</legend>
                  {(
                    [
                      ["all", "All"],
                      ["document", "Documents"],
                      ["folder", "Folders"],
                    ] as const
                  ).map(([kind, label]) => (
                    <ToggleButton
                      key={kind}
                      className={styles.toggleButton}
                      isSelected={itemFilter === kind}
                      onChange={(selected) => {
                        if (selected) setItemFilter(kind);
                      }}
                    >
                      {label}
                    </ToggleButton>
                  ))}
                </fieldset>
              ) : null}
            </div>

            {filteredItems.length === 0 ? (
              <p className={styles.muted}>
                No document or folder changes were recorded in this range.
              </p>
            ) : (
              <div className={styles.tableWrap}>
                <table className={styles.table}>
                  <thead>
                    <tr>
                      <th scope="col">Item</th>
                      <th scope="col" className={styles.num}>
                        Added
                      </th>
                      <th scope="col" className={styles.num}>
                        Removed
                      </th>
                      <th scope="col" className={styles.num}>
                        Net
                      </th>
                      <th scope="col" className={styles.num}>
                        Total
                      </th>
                      <th scope="col" className={styles.num}>
                        Commits
                      </th>
                    </tr>
                  </thead>
                  <tbody>
                    {filteredItems.map((item) => {
                      const added =
                        metric === "words" ? item.wordsAdded : item.charsAdded;
                      const removed =
                        metric === "words"
                          ? item.wordsRemoved
                          : item.charsRemoved;
                      const net =
                        metric === "words" ? item.netWords : item.netChars;
                      const total =
                        metric === "words" ? item.wordCount : item.charCount;
                      return (
                        <tr key={item.itemId}>
                          <th scope="row">
                            <Button
                              className={styles.itemButton}
                              onPress={() => drillIntoItem(item)}
                            >
                              {item.kind === "folder" ? (
                                <Folder size={15} aria-hidden="true" />
                              ) : (
                                <FileText size={15} aria-hidden="true" />
                              )}
                              <span>{item.title}</span>
                              {item.kind === "folder" ? (
                                <span className={styles.kindBadge}>Folder</span>
                              ) : null}
                              {item.deleted ? (
                                <span className={styles.deletedBadge}>
                                  Deleted
                                </span>
                              ) : null}
                            </Button>
                          </th>
                          <td className={`${styles.num} ${styles.addedCell}`}>
                            +{formatCount(added)}
                          </td>
                          <td className={`${styles.num} ${styles.removedCell}`}>
                            -{formatCount(removed)}
                          </td>
                          <td className={styles.num}>{formatSigned(net)}</td>
                          <td className={styles.num}>{formatCount(total)}</td>
                          <td className={styles.num}>
                            {formatCount(item.commitCount)}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            )}
          </section>
        </>
      ) : null}
    </section>
  );
}
