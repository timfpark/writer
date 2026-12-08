import { WritingMeasures } from "../shell/WritingMeasures";
import { ActivityTracker } from "./activity";
import { ArtifactsStore } from "./artifacts";
import { AssistantPane } from "./AssistantPane";
import {
  ConversationStore,
  serviceAssistant,
  type Assistant,
} from "./conversation";
import type { EditorBridge } from "./editorBridge";
import { FindingsStore } from "./findings";
import { ModelSettingsDialog } from "./ModelSettingsDialog";

export interface AssistantRuntime {
  conversation: ConversationStore;
  findings: FindingsStore;
  artifacts: ArtifactsStore;
  activity: ActivityTracker;
  dispose: () => void;
}

const RECONNECT_DELAYS_MS = [1_000, 2_000, 5_000, 10_000] as const;

export function createAssistantRuntime(
  bridge: EditorBridge,
  assistant: Assistant = serviceAssistant,
): AssistantRuntime {
  const conversation = new ConversationStore(assistant, bridge);
  const artifacts = new ArtifactsStore(assistant);
  const activity = new ActivityTracker();
  const unsubActivity = bridge.onActivity((report) => {
    activity.recordEditorActivity(
      report.documentId,
      report.totalDocumentWords,
      report.isUserEdit,
      report.eligibleWordsAdded,
    );
  });
  let disposed = false;
  let initialStatusPromise: Promise<
    Awaited<ReturnType<ConversationStore["checkReadiness"]>>
  > | null = null;

  const ensureInitialStatus = () => {
    if (!initialStatusPromise) {
      initialStatusPromise = conversation.checkReadiness();
    }
    return initialStatusPromise;
  };

  const findings = new FindingsStore(assistant, bridge, {
    onUnavailable: () => void conversation.checkReadiness(),
    ensureStatusLoaded: ensureInitialStatus,
    onPauseSynced: (server) => {
      conversation.applyPauseChanged({
        paused: server.paused,
        resumeAnyway: server.resumeAnyway,
      });
      conversation.applyPowerChanged({ power: server.power });
    },
  });

  const unsubStatus = conversation.onStatusChange((status) => {
    findings.applyPairWriterStatus(status);
  });

  // Load initial readiness, global Pause, and OS power/battery policy at
  // startup even while the assistant pane is closed so background reviews
  // always honor Pause and low-battery auto-pause before any request leaves.
  void ensureInitialStatus();

  // Subscribe to ADR 0013's workspace SSE stream (`GET /api/v1/pair-writer/events`)
  // and resync authoritative REST state on every reconnect.
  const eventsController = new AbortController();
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  let reconnectAttempt = 0;
  let hasConnectedOnce = false;

  const scheduleReconnect = () => {
    if (disposed || eventsController.signal.aborted) return;
    const delay =
      RECONNECT_DELAYS_MS[
        Math.min(reconnectAttempt, RECONNECT_DELAYS_MS.length - 1)
      ] ?? 10_000;
    reconnectAttempt += 1;
    reconnectTimer = setTimeout(() => {
      reconnectTimer = null;
      void runEventStream(true);
    }, delay);
  };

  const runEventStream = async (isReconnect: boolean) => {
    if (disposed || eventsController.signal.aborted) return;
    if (isReconnect) {
      void conversation.checkReadiness();
      conversation.resyncAfterReconnect();
      findings.resyncAfterReconnect();
      artifacts.resyncAfterReconnect();
    }
    try {
      await assistant.subscribePairWriterEvents(
        {
          onFindingsUpdated: (ev) => {
            reconnectAttempt = 0;
            hasConnectedOnce = true;
            findings.handleFindingsUpdated(ev);
          },
          onReviewAbReady: (ev) => {
            reconnectAttempt = 0;
            hasConnectedOnce = true;
            findings.handleReviewAbReady(ev);
          },
          onArtifactsUpdated: (ev) => {
            reconnectAttempt = 0;
            hasConnectedOnce = true;
            artifacts.handleArtifactsUpdated(ev);
          },
          onPauseChanged: (ev) => {
            reconnectAttempt = 0;
            hasConnectedOnce = true;
            findings.applyPauseChanged(ev);
            conversation.applyPauseChanged(ev);
          },
          onPowerChanged: (ev) => {
            reconnectAttempt = 0;
            hasConnectedOnce = true;
            findings.applyPowerChanged(ev);
            conversation.applyPowerChanged(ev);
          },
          onThreadActivity: (ev) => {
            reconnectAttempt = 0;
            hasConnectedOnce = true;
            conversation.handleThreadActivity(ev);
          },
          onModelsChanged: () => {
            reconnectAttempt = 0;
            hasConnectedOnce = true;
            void conversation.checkReadiness();
          },
          onAbTrialChanged: (ev) => {
            reconnectAttempt = 0;
            hasConnectedOnce = true;
            conversation.applyAbTrialChanged(ev.active);
          },
        },
        eventsController.signal,
      );
      if (!disposed && !eventsController.signal.aborted) {
        if (hasConnectedOnce) reconnectAttempt = 0;
        scheduleReconnect();
      }
    } catch {
      if (!disposed && !eventsController.signal.aborted) {
        scheduleReconnect();
      }
    }
  };

  void runEventStream(false);

  const dispose = () => {
    if (disposed) return;
    disposed = true;
    unsubStatus();
    unsubActivity();
    eventsController.abort();
    if (reconnectTimer !== null) {
      clearTimeout(reconnectTimer);
      reconnectTimer = null;
    }
    conversation.dispose();
    findings.dispose();
    artifacts.dispose();
    activity.dispose();
  };

  return { conversation, findings, artifacts, activity, dispose };
}

export { AssistantPane, ModelSettingsDialog, WritingMeasures };
