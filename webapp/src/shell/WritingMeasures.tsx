import { useSyncExternalStore } from "react";
import { Button, Tooltip, TooltipTrigger } from "react-aria-components";
import type { ActivityTracker } from "../workspace/activity";
import {
  documentMeasuresDescription,
  formatCompactDuration,
  formatWordCount,
  todayMeasuresDescription,
} from "../workspace/activityFormatting";
import controls from "./controls.module.css";
import styles from "./WritingMeasures.module.css";

export function WritingMeasures({
  documentId,
  tracker,
}: {
  documentId: string;
  tracker: ActivityTracker;
}) {
  const snapshot = useSyncExternalStore(tracker.subscribe, tracker.getSnapshot);
  const docWords =
    snapshot.openDocumentId === documentId && snapshot.documentWords !== null
      ? snapshot.documentWords
      : 0;
  const docSeconds =
    snapshot.openDocumentId === documentId ? snapshot.documentActiveSeconds : 0;
  const todayWords = snapshot.todayWords;
  const todaySeconds = snapshot.todayActiveSeconds;

  const docDesc = documentMeasuresDescription(docWords, docSeconds);
  const todayDesc = todayMeasuresDescription(todayWords, todaySeconds);
  const syncMessage =
    snapshot.syncStatus === "retrying"
      ? "Writing activity couldn't be saved to the service and is kept in this browser for retry."
      : snapshot.syncStatus === "failed"
        ? "The service rejected a writing activity update. Totals remain in this browser."
        : "";

  return (
    <div className={styles.measuresRow} data-writing-measures="">
      <span
        className={styles.measureGroup}
        title={docDesc}
        data-measure="document"
      >
        <span aria-hidden="true">
          <span className={styles.measureLabel}>Document:</span>{" "}
          <span className={styles.measureValue}>
            {formatWordCount(docWords)} / {formatCompactDuration(docSeconds)}
          </span>
        </span>
        <span className={styles.visuallyHidden}>{docDesc}</span>
      </span>
      <span
        className={styles.measureGroup}
        title={todayDesc}
        data-measure="today"
      >
        <span aria-hidden="true">
          <span className={styles.measureLabel}>Today:</span>{" "}
          <span className={styles.measureValue}>
            {formatWordCount(todayWords)} /{" "}
            {formatCompactDuration(todaySeconds)}
          </span>
        </span>
        <span className={styles.visuallyHidden}>{todayDesc}</span>
      </span>
      {snapshot.syncStatus !== "ok" ? (
        <TooltipTrigger delay={400}>
          <Button
            className={styles.activityError}
            data-activity-sync={snapshot.syncStatus}
            onPress={() => tracker.retrySync()}
          >
            {snapshot.syncStatus === "retrying"
              ? "Retrying activity…"
              : "Activity not saved"}
          </Button>
          <Tooltip className={controls.tooltip} offset={6}>
            {`${syncMessage} Activate to retry now.`}
          </Tooltip>
        </TooltipTrigger>
      ) : null}
      <output className={styles.visuallyHidden}>{syncMessage}</output>
    </div>
  );
}
