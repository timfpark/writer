import { useQuery } from "@tanstack/react-query";
import { useParams } from "@tanstack/react-router";
import {
  BarChart3,
  History,
  Keyboard,
  PanelLeft,
  PanelRight,
  type LucideIcon,
} from "lucide-react";
import {
  lazy,
  Suspense,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type KeyboardEvent,
} from "react";
import {
  Button,
  ToggleButton,
  Tooltip,
  TooltipTrigger,
} from "react-aria-components";
import { defaultLanguage } from "../api/languages";
import { documentQueryOptions, workspaceQueryOptions } from "../api/queries";
import { useWorkspaceChange, useWorkspaceTree } from "../api/workspaceChanges";
import { useHasUnsettledSaves, useSaveStatus } from "../saving/saveManager";
import type { ActivityTracker } from "../workspace/activity";
import type {
  AssistantSignal,
  ConversationStore,
} from "../workspace/conversation";
import type { FindingsStore } from "../workspace/findings";
import controls from "./controls.module.css";
import styles from "./Header.module.css";
import { LanguagePicker } from "./LanguagePicker";
import { paneId } from "./Pane";
import { ProfileMenu } from "./ProfileMenu";
import { SaveIndicator } from "./SaveIndicator";
import {
  ariaKeys,
  historyKeys,
  keyLabel,
  paneKeys,
  referenceKeys,
} from "./shortcuts";
import type { PaneState } from "./usePane";

interface HeaderProps {
  navigator: PaneState;
  assistant: PaneState;
  conversation: ConversationStore | null;
  findings: FindingsStore | null;
  activity: ActivityTracker | null;
  showingHistory: boolean;
  onToggleHistory: () => void;
  showingProgress: boolean;
  onToggleProgress: () => void;
  onShowShortcuts: () => void;
  onShowModelSettings: () => void;
}

// Lays out over the same columns as the region below, so the title centers
// over the writing column whichever side panes are docked open.
export function Header({
  navigator,
  assistant,
  conversation,
  findings,
  activity,
  showingHistory,
  onToggleHistory,
  showingProgress,
  onToggleProgress,
  onShowShortcuts,
  onShowModelSettings,
}: HeaderProps) {
  return (
    <header
      className={styles.header}
      data-navigator={navigator.docked && navigator.open ? "docked" : undefined}
      data-assistant={assistant.docked && assistant.open ? "docked" : undefined}
    >
      <div className={styles.start}>
        <img
          className={styles.logo}
          src="/writer.svg"
          alt=""
          draggable={false}
        />
        <PaneToggle pane={navigator} label="Navigator" icon={PanelLeft} />
      </div>
      <div className={styles.columns}>
        <div className={styles.startPane} />
        <DocumentTitle activity={activity} />
        <div className={styles.endPane} />
      </div>
      <div className={styles.end}>
        <ProgressToggle showing={showingProgress} onToggle={onToggleProgress} />
        <HistoryToggle showing={showingHistory} onToggle={onToggleHistory} />
        <TooltipTrigger delay={600}>
          <Button
            className={controls.iconButton}
            aria-label="Keyboard shortcuts"
            aria-keyshortcuts={ariaKeys(referenceKeys)}
            onPress={onShowShortcuts}
          >
            <Keyboard aria-hidden size={18} />
          </Button>
          <Tooltip className={controls.tooltip} offset={6}>
            {`Keyboard shortcuts (${keyLabel(referenceKeys)})`}
          </Tooltip>
        </TooltipTrigger>
        <AssistantToggle
          pane={assistant}
          conversation={conversation}
          findings={findings}
        />
        <ProfileMenu onOpenModelSettings={onShowModelSettings} />
      </div>
    </header>
  );
}

function ProgressToggle({
  showing,
  onToggle,
}: {
  showing: boolean;
  onToggle: () => void;
}) {
  return (
    <TooltipTrigger delay={600}>
      <ToggleButton
        className={`${controls.iconButton} ${styles.toggle}`}
        aria-label="Writing progress"
        isSelected={showing}
        onChange={onToggle}
      >
        <BarChart3 aria-hidden size={18} />
      </ToggleButton>
      <Tooltip className={controls.tooltip} offset={6}>
        {showing ? "Hide writing progress" : "Show writing progress"}
      </Tooltip>
    </TooltipTrigger>
  );
}

function HistoryToggle({
  showing,
  onToggle,
}: {
  showing: boolean;
  onToggle: () => void;
}) {
  const workspace = useQuery(workspaceQueryOptions);
  const hasUnsettled = useHasUnsettledSaves();
  const hasSnapshotError = workspace.data?.lastSnapshotError != null;
  const hasUncommitted =
    (workspace.data?.hasUncommittedChanges ?? false) || hasUnsettled;
  const detail = hasSnapshotError
    ? "snapshot issue"
    : hasUncommitted
      ? "uncommitted changes"
      : null;
  const accessibleName = detail ? `History (${detail})` : "History";
  const tooltipText = detail
    ? `${showing ? "Hide" : "Show"} history — ${detail} (${keyLabel(historyKeys)})`
    : `${showing ? "Hide" : "Show"} history (${keyLabel(historyKeys)})`;
  return (
    <TooltipTrigger delay={600}>
      <ToggleButton
        className={`${controls.iconButton} ${styles.toggle}`}
        aria-label={accessibleName}
        aria-keyshortcuts={ariaKeys(historyKeys)}
        isSelected={showing}
        onChange={onToggle}
      >
        <History aria-hidden size={18} />
        {hasSnapshotError || hasUncommitted ? (
          <span
            className={styles.signalDot}
            data-signal={hasSnapshotError ? "error" : "uncommitted"}
            aria-hidden="true"
          />
        ) : null}
      </ToggleButton>
      <Tooltip className={controls.tooltip} offset={6}>
        {tooltipText}
      </Tooltip>
    </TooltipTrigger>
  );
}

const WritingMeasures = lazy(() =>
  import("../workspace/assistantRuntime").then((module) => ({
    default: module.WritingMeasures,
  })),
);

// The id of the title, which names the writing surface.
export const titleId = "document-title";

// The title slot: the open document's title, edited in place, and its save
// status, or Writer's name when no document is open.
function DocumentTitle({ activity }: { activity: ActivityTracker | null }) {
  const { documentId } = useParams({ strict: false });
  const document = useQuery(documentQueryOptions(documentId ?? ""));
  const { items } = useWorkspaceTree();
  const item = items?.find((candidate) => candidate.id === documentId);
  const title = item?.title ?? document.data?.title;
  const language = item?.language ?? document.data?.language ?? defaultLanguage;
  if (!documentId || title === undefined) {
    return (
      <div className={styles.center}>
        <div className={styles.lead}>
          <h1 id={titleId} className={styles.title}>
            Writer
          </h1>
        </div>
      </div>
    );
  }
  return (
    <div className={styles.center}>
      <div className={styles.lead}>
        <div className={styles.titleRow}>
          <TitleField
            key={documentId}
            documentId={documentId}
            title={title}
            language={language}
          />
          <div className={styles.status}>
            <DocumentSaveIndicator documentId={documentId} />
          </div>
          <LanguagePicker documentId={documentId} language={language} />
        </div>
        {activity ? (
          <Suspense fallback={null}>
            <WritingMeasures documentId={documentId} tracker={activity} />
          </Suspense>
        ) : null}
      </div>
    </div>
  );
}

function DocumentSaveIndicator({ documentId }: { documentId: string }) {
  return <SaveIndicator status={useSaveStatus(documentId)} />;
}

// Shows the title as a button that turns into a field. Enter or leaving the
// field renames the document, and Escape cancels.
function TitleField({
  documentId,
  title,
  language,
}: {
  documentId: string;
  title: string;
  language: string;
}) {
  const [editing, setEditing] = useState(false);
  const change = useWorkspaceChange();
  const inputRef = useRef<HTMLInputElement>(null);
  const buttonRef = useRef<HTMLButtonElement>(null);
  const refocus = useRef(false);
  // Whether the field is open, so a blur as it closes changes nothing.
  const open = useRef(false);

  useEffect(() => {
    if (editing) {
      inputRef.current?.focus();
      inputRef.current?.select();
    } else if (refocus.current) {
      refocus.current = false;
      buttonRef.current?.focus();
    }
  }, [editing]);

  function start() {
    open.current = true;
    setEditing(true);
  }

  function finish(value: string | null, returnFocus: boolean) {
    if (!open.current) return;
    open.current = false;
    refocus.current = returnFocus;
    setEditing(false);
    const next = value?.trim();
    if (next && next !== title) {
      void change({
        type: "rename",
        kind: "document",
        id: documentId,
        title: next,
      });
    }
  }

  function onKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    if (event.key === "Enter" || event.key === "Escape") {
      event.preventDefault();
      finish(event.key === "Enter" ? event.currentTarget.value : null, true);
    }
  }

  return (
    <>
      <span id={`${titleId}-hint`} hidden>
        Rename
      </span>
      <h1
        id={titleId}
        lang={language}
        className={`${styles.title} ${styles.editable}`}
      >
        {editing ? (
          <input
            ref={inputRef}
            className={styles.titleInput}
            lang={language}
            defaultValue={title}
            aria-label="Document title"
            spellCheck={false}
            autoComplete="off"
            onKeyDown={onKeyDown}
            onBlur={(event) => finish(event.currentTarget.value, false)}
          />
        ) : (
          <TooltipTrigger delay={600}>
            <Button
              ref={buttonRef}
              className={styles.titleButton}
              aria-describedby={`${titleId}-hint`}
              onPress={start}
            >
              {title}
            </Button>
            <Tooltip className={controls.tooltip} offset={6}>
              Rename
            </Tooltip>
          </TooltipTrigger>
        )}
      </h1>
    </>
  );
}

interface PaneToggleProps {
  pane: PaneState;
  label: string;
  icon: LucideIcon;
  signal?: AssistantSignal;
  findingsCount?: number;
  statusDetail?: string | null;
}

const noopSubscribe = () => () => {};
const idleSignal = (): AssistantSignal => "idle";
const EMPTY_FINDINGS_SIGNAL = { activeCount: 0, reviewing: false } as const;
const emptyFindingsSignal = () => EMPTY_FINDINGS_SIGNAL;

function AssistantToggle({
  pane,
  conversation,
  findings,
}: {
  pane: PaneState;
  conversation: ConversationStore | null;
  findings: FindingsStore | null;
}) {
  const chatSignal = useSyncExternalStore(
    conversation?.subscribe ?? noopSubscribe,
    conversation ? () => conversation.getSnapshot().signal : idleSignal,
  );
  const findingsSnap = useSyncExternalStore<{
    activeCount: number;
    reviewing: boolean;
  }>(
    findings?.subscribe ?? noopSubscribe,
    findings ? findings.getSnapshot : emptyFindingsSignal,
  );
  const activeCount = pane.open ? 0 : findingsSnap.activeCount;
  const combinedSignal: AssistantSignal = pane.open
    ? "idle"
    : chatSignal === "streaming" || findingsSnap.reviewing
      ? "streaming"
      : chatSignal;

  const countPart =
    activeCount > 0
      ? activeCount === 1
        ? "1 finding"
        : `${activeCount} findings`
      : null;
  const activityPart = pane.open
    ? null
    : chatSignal === "streaming"
      ? "replying"
      : findingsSnap.reviewing
        ? "reviewing"
        : chatSignal === "unread"
          ? "unread reply"
          : null;

  const statusDetail =
    countPart && activityPart
      ? `${countPart} (${activityPart})`
      : countPart
        ? countPart
        : activityPart
          ? `(${activityPart})`
          : null;

  return (
    <PaneToggle
      pane={pane}
      label="Assistant"
      icon={PanelRight}
      signal={combinedSignal}
      findingsCount={activeCount}
      statusDetail={statusDetail}
    />
  );
}

function PaneToggle({
  pane,
  label,
  icon: Icon,
  signal = "idle",
  findingsCount = 0,
  statusDetail = null,
}: PaneToggleProps) {
  const accessibleName = statusDetail
    ? statusDetail.startsWith("(")
      ? `${label} ${statusDetail}`
      : `${label}, ${statusDetail}`
    : label;
  const tooltipText = statusDetail
    ? `Show ${label.toLowerCase()} — ${statusDetail.replace(/^\(|\)$/g, "")} (${keyLabel(paneKeys[pane.name])})`
    : `${pane.open ? "Hide" : "Show"} ${label.toLowerCase()} (${keyLabel(paneKeys[pane.name])})`;
  return (
    <TooltipTrigger delay={600}>
      <ToggleButton
        className={`${controls.iconButton} ${styles.toggle}`}
        aria-label={accessibleName}
        aria-keyshortcuts={ariaKeys(paneKeys[pane.name])}
        {...(pane.docked ? { "aria-controls": paneId(pane) } : {})}
        isSelected={pane.open}
        onChange={pane.toggle}
      >
        <Icon aria-hidden size={18} />
        {signal !== "idle" ? (
          <span
            className={styles.signalDot}
            data-signal={signal}
            aria-hidden="true"
          />
        ) : null}
        {findingsCount > 0 ? (
          <span className={styles.countBadge} aria-hidden="true">
            {findingsCount}
          </span>
        ) : null}
      </ToggleButton>
      <Tooltip className={controls.tooltip} offset={6}>
        {tooltipText}
      </Tooltip>
    </TooltipTrigger>
  );
}
