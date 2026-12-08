import { useQuery } from "@tanstack/react-query";
import {
  Outlet,
  useNavigate,
  useParams,
  useRouterState,
} from "@tanstack/react-router";
import {
  lazy,
  Suspense,
  useEffect,
  useMemo,
  useState,
  useSyncExternalStore,
} from "react";
import { documentQueryOptions, healthQueryOptions } from "../api/queries";
import { useQueryFailure } from "../api/useQueryFailure";
import { useWorkspaceTree } from "../api/workspaceChanges";
import { resolveBookRootId } from "../api/workspaceTree";
import type { ActivityTracker } from "../workspace/activity";
import type { ArtifactsStore } from "../workspace/artifacts";
import type { AssistantTab } from "../workspace/AssistantPane";
import type { AssistantRuntime } from "../workspace/assistantRuntime";
import type { ConversationStore } from "../workspace/conversation";
import { EditorBridge, EditorBridgeContext } from "../workspace/editorBridge";
import type { FindingsStore } from "../workspace/findings";
import { Navigator } from "../workspace/Navigator";
import { SaveNotices } from "../workspace/SaveNotices";
import { ServiceUnavailable } from "../workspace/ServiceUnavailable";
import { Header } from "./Header";
import { Pane } from "./Pane";
import {
  focusRegion,
  nextRegion,
  regionElement,
  regionOf,
  type Region,
} from "./regions";
import {
  findingStep,
  isHistoryShortcut,
  isPauseShortcut,
  isReferenceShortcut,
  paneForShortcut,
  regionStep,
} from "./shortcuts";
import { usePane } from "./usePane";
import styles from "./WorkspaceShell.module.css";

const loadAssistantRuntime = () => import("../workspace/assistantRuntime");
const AssistantPane = lazy(() =>
  loadAssistantRuntime().then((module) => ({
    default: module.AssistantPane,
  })),
);

const ReadOnlySourceView = lazy(() =>
  import("../workspace/ReadOnlySourceView").then((module) => ({
    default: module.ReadOnlySourceView,
  })),
);

const ExpandedReferenceView = lazy(() =>
  import("../workspace/ExpandedReferenceView").then((module) => ({
    default: module.ExpandedReferenceView,
  })),
);

const loadHistoryRuntime = () => import("../workspace/historyRuntime");

const HistoryView = lazy(() =>
  loadHistoryRuntime().then((module) => ({
    default: module.HistoryView,
  })),
);

const ProgressView = lazy(() =>
  loadHistoryRuntime().then((module) => ({
    default: module.ProgressView,
  })),
);

const ShortcutsDialog = lazy(() =>
  import("./ShortcutsDialog").then((module) => ({
    default: module.ShortcutsDialog,
  })),
);

const ModelSettingsDialog = lazy(() =>
  loadAssistantRuntime().then((module) => ({
    default: module.ModelSettingsDialog,
  })),
);

// Announces finished pair-writer replies, finding count changes, deleted
// passages, pause changes, and F8 findings politely without moving focus or
// re-rendering the workspace shell on every streamed token.
function AssistantAnnouncer({
  store,
  findingsStore,
  artifactsStore,
}: {
  store: ConversationStore;
  findingsStore: FindingsStore;
  artifactsStore: ArtifactsStore;
}) {
  const chatAnnouncement = useSyncExternalStore(
    store.subscribe,
    () => store.getSnapshot().announcement,
  );
  const findingsAnnouncement = useSyncExternalStore(
    findingsStore.subscribe,
    () => findingsStore.getSnapshot().announcement,
  );
  const artifactsAnnouncement = useSyncExternalStore(
    artifactsStore.subscribe,
    () => artifactsStore.getSnapshot().announcement,
  );
  return (
    <>
      <output className={styles.srOnly} aria-live="polite" aria-atomic="true">
        {chatAnnouncement?.text ?? ""}
      </output>
      <output className={styles.srOnly} aria-live="polite" aria-atomic="true">
        {findingsAnnouncement?.text ?? ""}
      </output>
      <output className={styles.srOnly} aria-live="polite" aria-atomic="true">
        {artifactsAnnouncement?.text ?? ""}
      </output>
    </>
  );
}

const noopSubscribe = () => () => {};
const nullSource = () => null;
const falseBool = () => false;

// Renders the read-only source view or expanded full-width Reference view over
// the writing region while keeping the live document editor mounted so unsaved
// edits and undo history stay intact.
function WritingRegionBody({
  store,
  artifactsStore,
  editorBridge,
  showingHistory,
  onCloseHistory,
  onOpenProgress,
  showingProgress,
  onCloseProgress,
  onOpenHistory,
  failure,
  onRetry,
}: {
  store: ConversationStore | null;
  artifactsStore: ArtifactsStore | null;
  editorBridge: EditorBridge;
  showingHistory: boolean;
  onCloseHistory: () => void;
  onOpenProgress: () => void;
  showingProgress: boolean;
  onCloseProgress: () => void;
  onOpenHistory: () => void;
  failure: unknown;
  onRetry: () => void;
}) {
  const viewingSource = useSyncExternalStore(
    store?.subscribe ?? noopSubscribe,
    store ? () => store.getSnapshot().viewingSource : nullSource,
  );
  const referenceExpanded = useSyncExternalStore(
    artifactsStore?.subscribe ?? noopSubscribe,
    artifactsStore ? () => artifactsStore.getSnapshot().expanded : falseBool,
  );
  const { items } = useWorkspaceTree();
  const { documentId } = useParams({ strict: false });
  const navigate = useNavigate();

  const docTitles = useMemo(
    () =>
      new Map(
        (items ?? [])
          .filter((item) => item.kind === "document")
          .map((item) => [item.id, item.title]),
      ),
    [items],
  );
  const activeBookRootId = useMemo(
    () => resolveBookRootId(items, documentId ?? null),
    [items, documentId],
  );
  const scopeTitle = useMemo(() => {
    if (!activeBookRootId) {
      return documentId
        ? "Loading book…"
        : "Open a document to view reference notes";
    }
    const rootItem = items?.find((item) => item.id === activeBookRootId);
    return rootItem ? `Book: ${rootItem.title}` : "Active book";
  }, [items, activeBookRootId, documentId]);

  if (failure) {
    return <ServiceUnavailable error={failure} onRetry={onRetry} />;
  }

  const showOverlay =
    showingHistory ||
    showingProgress ||
    viewingSource !== null ||
    referenceExpanded;

  return (
    <>
      {showingHistory ? (
        <Suspense fallback={null}>
          <HistoryView
            openDocumentId={documentId ?? null}
            editorBridge={editorBridge}
            onClose={() => {
              onCloseHistory();
              requestAnimationFrame(() => focusRegion("writing"));
            }}
            onOpenProgress={onOpenProgress}
          />
        </Suspense>
      ) : showingProgress ? (
        <Suspense fallback={null}>
          <ProgressView
            openDocumentId={documentId ?? null}
            onClose={() => {
              onCloseProgress();
              requestAnimationFrame(() => focusRegion("writing"));
            }}
            onOpenHistory={onOpenHistory}
          />
        </Suspense>
      ) : viewingSource && store ? (
        <Suspense fallback={null}>
          <ReadOnlySourceView
            key={`${viewingSource.documentId}:${viewingSource.subtitle}`}
            source={viewingSource}
            onClose={() => {
              store.closeSource();
              requestAnimationFrame(() => focusRegion("writing"));
            }}
          />
        </Suspense>
      ) : referenceExpanded && artifactsStore ? (
        <Suspense fallback={null}>
          <ExpandedReferenceView
            store={artifactsStore}
            bookRootId={activeBookRootId}
            scopeTitle={scopeTitle}
            documentTitles={docTitles}
            onClose={() => {
              artifactsStore.setExpanded(false);
              requestAnimationFrame(() => focusRegion("writing"));
            }}
            onJumpToCitation={(targetDocId, quote) => {
              artifactsStore.setExpanded(false);
              editorBridge.highlightQuote(targetDocId, quote);
              if (targetDocId !== (documentId ?? null)) {
                void navigate({
                  to: "/documents/$documentId",
                  params: { documentId: targetDocId },
                });
              }
            }}
          />
        </Suspense>
      ) : null}
      <div className={styles.outletWrap} hidden={showOverlay}>
        <Outlet />
      </div>
    </>
  );
}

// Keeps ConversationStore, FindingsStore, and ArtifactsStore synced with the
// open document, pane visibility, active tab, and workspace document titles
// without subscribing WorkspaceShell (and Navigator) to query updates.
function ConversationSync({
  store,
  findingsStore,
  artifactsStore,
  activityTracker,
  assistantOpen,
  activeTab,
  overlayOpen,
}: {
  store: ConversationStore;
  findingsStore: FindingsStore;
  artifactsStore: ArtifactsStore;
  activityTracker: ActivityTracker;
  assistantOpen: boolean;
  activeTab: AssistantTab;
  overlayOpen: boolean;
}) {
  const { documentId } = useParams({ strict: false });
  const { items } = useWorkspaceTree();
  const openDocQuery = useQuery(documentQueryOptions(documentId ?? ""));
  const openDocTitle =
    items?.find((item) => item.id === documentId)?.title ??
    openDocQuery.data?.title ??
    "";
  const bookRootId = useMemo(
    () => resolveBookRootId(items, documentId ?? null),
    [items, documentId],
  );

  useEffect(() => {
    store.setOpenDocument(documentId ?? null, openDocTitle);
    findingsStore.setOpenDocument(documentId ?? null, openDocTitle);
    activityTracker.setOpenDocument(documentId ?? null);
  }, [store, findingsStore, activityTracker, documentId, openDocTitle]);

  useEffect(() => {
    if (documentId && openDocQuery.data) {
      activityTracker.syncDocumentServerSeconds(
        documentId,
        openDocQuery.data.activeWritingSeconds,
      );
    }
  }, [activityTracker, documentId, openDocQuery.data]);

  useEffect(() => {
    if (overlayOpen) {
      activityTracker.pause("switch");
    }
  }, [activityTracker, overlayOpen]);

  useEffect(() => {
    artifactsStore.setScope(documentId ?? null, bookRootId);
  }, [artifactsStore, documentId, bookRootId]);

  useEffect(() => {
    store.setAssistantOpen(assistantOpen);
  }, [store, assistantOpen]);

  useEffect(() => {
    store.setChatTabVisible(activeTab === "chat");
  }, [store, activeTab]);

  useEffect(() => {
    if (!items) return;
    const titles = new Map<string, string>();
    for (const item of items) {
      if (item.kind === "document") titles.set(item.id, item.title);
    }
    store.syncWorkspaceDocuments(titles);
  }, [store, items]);

  return null;
}

// The root layout: a header above the navigator, the writing region, and the
// assistant. The writing region shows the route, or a message while the
// service cannot be reached.
export function WorkspaceShell() {
  const pathname = useRouterState({
    select: (state) => state.location.pathname,
  });
  const navigator = usePane("navigator", pathname);
  const assistant = usePane("assistant", pathname);
  const health = useQuery(healthQueryOptions);

  const [editorBridge] = useState(() => new EditorBridge());
  const [runtime, setRuntime] = useState<AssistantRuntime | null>(null);
  const [assistantTab, setAssistantTab] = useState<AssistantTab>("chat");

  // Load ConversationStore and FindingsStore alongside the lazy assistant chunk
  // so they stay owned by WorkspaceShell (surviving overlaid pane unmounts)
  // without adding to the eager shell bundle.
  useEffect(() => {
    let active = true;
    let created: AssistantRuntime | null = null;
    void loadAssistantRuntime().then((module) => {
      if (!active) return;
      created = module.createAssistantRuntime(editorBridge);
      setRuntime(created);
    });
    return () => {
      active = false;
      created?.dispose();
    };
  }, [editorBridge]);

  const conversation = runtime?.conversation ?? null;
  const findings = runtime?.findings ?? null;
  const artifacts = runtime?.artifacts ?? null;
  const activity = runtime?.activity ?? null;

  useEffect(() => {
    if (!conversation || !findings) return undefined;
    return conversation.onBusyChange((busy) => findings.setChatBusy(busy));
  }, [conversation, findings]);

  const showAssistant = assistant.show;
  useEffect(() => {
    if (!findings) return undefined;
    return editorBridge.onFindingClick((_documentId, findingId) => {
      setAssistantTab("findings");
      showAssistant();
      findings.selectFinding(findingId, { moveCaret: false });
    });
  }, [editorBridge, findings, showAssistant]);

  const [showingShortcuts, setShowingShortcuts] = useState(false);
  const [showingModelSettings, setShowingModelSettings] = useState(false);
  const [showingHistory, setShowingHistory] = useState(false);
  const [showingProgress, setShowingProgress] = useState(false);

  const toggleNavigator = navigator.toggle;
  const toggleAssistant = assistant.toggle;
  // F6 visits the writing region and the panes docked open beside it.
  const navigatorShown = navigator.docked && navigator.open;
  const assistantShown = assistant.docked && assistant.open;
  // A pane opened over the writing region, which holds focus while open.
  const overlaid =
    (!navigator.docked && navigator.open && navigator.name) ||
    (!assistant.docked && assistant.open && assistant.name) ||
    null;
  useEffect(() => {
    function onKeyDown(event: KeyboardEvent) {
      if (isReferenceShortcut(event)) {
        event.preventDefault();
        setShowingShortcuts((showing) => !showing);
        return;
      }
      if (isHistoryShortcut(event)) {
        event.preventDefault();
        setShowingProgress(false);
        setShowingHistory((showing) => !showing);
        return;
      }
      if (isPauseShortcut(event) && conversation && findings) {
        const readiness = conversation.getSnapshot().readiness;
        if (!readiness.checked || readiness.status?.ready !== false) {
          event.preventDefault();
          findings.togglePaused();
        }
        return;
      }
      const findingDirection = findingStep(event);
      if (findingDirection && findings) {
        const hidden = "[aria-hidden='true'], [inert]";
        if (regionElement("writing")?.closest(hidden)) return;
        event.preventDefault();
        const selected = findings.stepFinding(findingDirection);
        if (selected) {
          setAssistantTab("findings");
        }
        return;
      }
      const step = regionStep(event);
      if (step) {
        event.preventDefault();
        // Behind a menu, dialog, or overlaid pane, F6 moves focus only to
        // an overlaid pane's own control, such as the tree.
        const hidden = "[aria-hidden='true'], [inert]";
        if (regionElement("writing")?.closest(hidden)) {
          const pane = overlaid && regionElement(overlaid);
          if (overlaid && pane && !pane.closest(hidden)) focusRegion(overlaid);
          return;
        }
        const shown: Region[] = ["writing"];
        if (navigatorShown) shown.push("navigator");
        if (assistantShown) shown.push("assistant");
        const next = nextRegion(regionOf(document.activeElement), step, shown);
        if (next) focusRegion(next);
        return;
      }
      const pane = paneForShortcut(event);
      if (!pane) return;
      event.preventDefault();
      if (pane === "navigator") toggleNavigator();
      else toggleAssistant();
    }
    globalThis.addEventListener("keydown", onKeyDown);
    return () => {
      globalThis.removeEventListener("keydown", onKeyDown);
    };
  }, [
    conversation,
    findings,
    toggleNavigator,
    toggleAssistant,
    navigatorShown,
    assistantShown,
    overlaid,
  ]);

  // Shown from the first failed attempt, through retries, until one succeeds.
  const failure = useQueryFailure(health);

  return (
    <EditorBridgeContext.Provider value={editorBridge}>
      <div className={styles.shell}>
        <Header
          navigator={navigator}
          assistant={assistant}
          conversation={conversation}
          findings={findings}
          activity={activity}
          showingHistory={showingHistory}
          onToggleHistory={() => {
            setShowingProgress(false);
            setShowingHistory((showing) => !showing);
          }}
          showingProgress={showingProgress}
          onToggleProgress={() => {
            setShowingHistory(false);
            setShowingProgress((showing) => !showing);
          }}
          onShowShortcuts={() => setShowingShortcuts(true)}
          onShowModelSettings={() => setShowingModelSettings(true)}
        />
        <div className={styles.body}>
          <Pane pane={navigator} label="Navigator" landmark="nav">
            <Navigator />
          </Pane>
          <main className={styles.writing} data-region="writing" tabIndex={-1}>
            <SaveNotices />
            <WritingRegionBody
              store={conversation}
              artifactsStore={artifacts}
              editorBridge={editorBridge}
              showingHistory={showingHistory}
              onCloseHistory={() => setShowingHistory(false)}
              onOpenProgress={() => {
                setShowingHistory(false);
                setShowingProgress(true);
              }}
              showingProgress={showingProgress}
              onCloseProgress={() => setShowingProgress(false)}
              onOpenHistory={() => {
                setShowingProgress(false);
                setShowingHistory(true);
              }}
              failure={failure}
              onRetry={() => void health.refetch()}
            />
          </main>
          <Pane pane={assistant} label="Assistant" landmark="aside">
            {conversation && findings && artifacts ? (
              <Suspense fallback={null}>
                <AssistantPane
                  store={conversation}
                  findingsStore={findings}
                  artifactsStore={artifacts}
                  activeTab={assistantTab}
                  onTabChange={setAssistantTab}
                  onOpenModelSettings={() => setShowingModelSettings(true)}
                  onRevealWriting={() => {
                    if (!assistant.docked) assistant.close();
                  }}
                />
              </Suspense>
            ) : null}
          </Pane>
        </div>
        {conversation && findings && artifacts && activity ? (
          <>
            <ConversationSync
              store={conversation}
              findingsStore={findings}
              artifactsStore={artifacts}
              activityTracker={activity}
              assistantOpen={assistant.open}
              activeTab={assistantTab}
              overlayOpen={showingHistory || showingProgress}
            />
            <AssistantAnnouncer
              store={conversation}
              findingsStore={findings}
              artifactsStore={artifacts}
            />
          </>
        ) : null}
        {showingShortcuts ? (
          <Suspense fallback={null}>
            <ShortcutsDialog onClose={() => setShowingShortcuts(false)} />
          </Suspense>
        ) : null}
        {showingModelSettings ? (
          <Suspense fallback={null}>
            <ModelSettingsDialog
              onClose={() => setShowingModelSettings(false)}
              onModelsUpdated={() => {
                void conversation?.checkReadiness();
              }}
              onAbTrialUpdated={(active) => {
                conversation?.applyAbTrialChanged(active);
              }}
            />
          </Suspense>
        ) : null}
      </div>
    </EditorBridgeContext.Provider>
  );
}
