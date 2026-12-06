import { FileText, MessageSquare, X } from "lucide-react";
import {
  Fragment,
  useEffect,
  useMemo,
  useRef,
  useSyncExternalStore,
} from "react";
import { Button, ToggleButton } from "react-aria-components";
import type {
  AbTrialMode,
  BlindReviewFinding,
  ReadSource,
  TriggerKind,
} from "../api/client";
import {
  FINDING_FILTERS,
  type FindingsStore,
  type TrackedFinding,
} from "./findings";
import styles from "./FindingsTab.module.css";
import { parseReplyInline } from "./reading";

interface FindingsTabProps {
  store: FindingsStore;
  openDocumentId: string | null;
  documentTitles?: ReadonlyMap<string, string>;
  setupNotice: React.ReactNode;
  onDiscussFinding: (finding: TrackedFinding) => void;
  onOpenSnapshotSource: (source: ReadSource, finding: TrackedFinding) => void;
  onJumpToPassage?: (documentId: string, quote: string) => void;
  onRevealWriting?: () => void;
}

const TRIGGER_LABELS: Record<TriggerKind, string> = {
  typingPause: "Short typing pause",
  chapterSettled: "Chapter settled",
  artifactEdited: "Artifact edited",
  sessionIdle: "Session idle",
  writerMessage: "Writer message",
  findingHandoff: "Finding handoff",
};

function renderFormattedNote(note: string) {
  const segments = parseReplyInline(note);
  return segments.map((seg, idx) => {
    if (seg.kind === "italic") {
      return <em key={idx}>{seg.text}</em>;
    }
    if (seg.kind === "quote") {
      return <Fragment key={idx}>{`“${seg.text}”`}</Fragment>;
    }
    return <Fragment key={idx}>{seg.text}</Fragment>;
  });
}

const AB_MODE_LABELS: Record<AbTrialMode, string> = {
  conversation: "Conversation",
  pauseReview: "Short-pause review",
  review: "Chapter review",
};

function renderBlindColumn(
  title: string,
  items: readonly BlindReviewFinding[],
) {
  return (
    <section className={styles.abColumn} aria-label={title}>
      <h4 className={styles.abColumnTitle}>{title}</h4>
      {items.length === 0 ? (
        <p className={styles.abEmpty}>No findings.</p>
      ) : (
        <ul className={styles.abFindingList}>
          {items.map((item, idx) => (
            <li key={idx} className={styles.abFindingItem}>
              <span className={styles.agentLabel}>{item.agentLabel}</span>
              {item.quote ? (
                <p className={styles.abQuote}>{`“${item.quote}”`}</p>
              ) : null}
              <p className={styles.note}>{renderFormattedNote(item.note)}</p>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

// ADR 0011 and ADR 0012's Findings tab: category filters, reading-order
// finding cards with collapsed `What it read` disclosures, `Passage changed`
// state, `Dismiss`, and `Discuss in Chat` / `Answer in Chat` handoffs.
export function FindingsTab({
  store,
  openDocumentId,
  documentTitles,
  setupNotice,
  onDiscussFinding,
  onOpenSnapshotSource,
  onJumpToPassage,
  onRevealWriting,
}: FindingsTabProps) {
  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const selectedCardRef = useRef<HTMLLIElement>(null);

  useEffect(() => {
    if (!snapshot.selectedFindingId) return;
    selectedCardRef.current?.scrollIntoView({
      block: "nearest",
    });
  }, [snapshot.selectedFindingId]);

  const countsByFilter = useMemo(() => {
    const counts = new Map<string, number>();
    counts.set("all", snapshot.findings.length);
    for (const f of snapshot.findings) {
      counts.set(f.category, (counts.get(f.category) ?? 0) + 1);
    }
    return counts;
  }, [snapshot.findings]);

  const visibleFindings = useMemo(
    () =>
      snapshot.filter === "all"
        ? snapshot.findings
        : snapshot.findings.filter((f) => f.category === snapshot.filter),
    [snapshot.findings, snapshot.filter],
  );

  const focusFindingId = useMemo(() => {
    if (
      snapshot.selectedFindingId &&
      visibleFindings.some((f) => f.findingId === snapshot.selectedFindingId)
    ) {
      return snapshot.selectedFindingId;
    }
    return visibleFindings[0]?.findingId ?? null;
  }, [snapshot.selectedFindingId, visibleFindings]);

  return (
    <div className={styles.panel}>
      {setupNotice}

      {!openDocumentId ? (
        <p className={styles.emptyHint} data-focus-target="" tabIndex={-1}>
          Open a document in the navigator to review its prose for findings.
        </p>
      ) : (
        <>
          <fieldset className={styles.filters}>
            <legend className={styles.srOnly}>Filter findings</legend>
            {FINDING_FILTERS.map((filter) => {
              const count = countsByFilter.get(filter.id) ?? 0;
              const selected = snapshot.filter === filter.id;
              return (
                <ToggleButton
                  key={filter.id}
                  className={styles.filterButton}
                  isSelected={selected}
                  onChange={() => store.setFilter(filter.id)}
                  data-focus-target={
                    focusFindingId === null && filter.id === "all"
                      ? ""
                      : undefined
                  }
                >
                  <span>{filter.label}</span>
                  {count > 0 ? (
                    <span className={styles.filterCount}>{count}</span>
                  ) : null}
                </ToggleButton>
              );
            })}
          </fieldset>

          <div className={styles.listWrap}>
            {snapshot.pendingComparison ? (
              <section
                className={styles.abCompare}
                aria-label="Blind review A/B comparison"
              >
                <div className={styles.abHeader}>
                  <h3 className={styles.abTitle}>
                    {`Blind ${AB_MODE_LABELS[snapshot.pendingComparison.mode]} comparison`}
                  </h3>
                  <p className={styles.abBanner}>
                    Choose the finding set to keep active in this document (Tie
                    keeps the baseline). Editor underlines stay clear until you
                    choose.
                  </p>
                </div>
                <div className={styles.abGrid}>
                  {renderBlindColumn(
                    "Option A",
                    snapshot.pendingComparison.findingsA,
                  )}
                  {renderBlindColumn(
                    "Option B",
                    snapshot.pendingComparison.findingsB,
                  )}
                </div>
                {snapshot.comparisonError ? (
                  <p className={styles.abError} role="alert">
                    {snapshot.comparisonError}
                  </p>
                ) : null}
                <div className={styles.abActions}>
                  <Button
                    className={styles.abChoiceButton}
                    isDisabled={snapshot.submittingComparisonChoice !== null}
                    onPress={() => void store.submitReviewAbChoice("a")}
                  >
                    {snapshot.submittingComparisonChoice === "a"
                      ? "Saving…"
                      : "Prefer A"}
                  </Button>
                  <Button
                    className={styles.abChoiceButton}
                    isDisabled={snapshot.submittingComparisonChoice !== null}
                    onPress={() => void store.submitReviewAbChoice("b")}
                  >
                    {snapshot.submittingComparisonChoice === "b"
                      ? "Saving…"
                      : "Prefer B"}
                  </Button>
                  <Button
                    className={styles.abChoiceButton}
                    isDisabled={snapshot.submittingComparisonChoice !== null}
                    onPress={() => void store.submitReviewAbChoice("tie")}
                  >
                    {snapshot.submittingComparisonChoice === "tie"
                      ? "Saving…"
                      : "Tie"}
                  </Button>
                </div>
              </section>
            ) : null}

            {visibleFindings.length === 0 && !snapshot.pendingComparison ? (
              <p className={styles.emptyHint}>
                {snapshot.findings.length > 0
                  ? "No findings in this category."
                  : snapshot.paused
                    ? "Background review is paused. Resume to check changed passages after you pause typing."
                    : snapshot.autoPausedLowBattery
                      ? "Background review auto-paused on low battery. Chat stays available, or choose Resume anyway to check changed passages."
                      : "No findings yet. Pause briefly while writing to check changed passages."}
              </p>
            ) : (
              <ol className={styles.list} aria-label="Findings">
                {visibleFindings.map((finding) => {
                  const isSelected =
                    snapshot.selectedFindingId === finding.findingId;
                  const isFocusTarget = focusFindingId === finding.findingId;
                  const isChanged = finding.status === "changed";
                  const handoffLabel =
                    finding.agent === "openQuestions"
                      ? "Answer in Chat"
                      : "Discuss in Chat";

                  return (
                    <li
                      key={finding.findingId}
                      ref={isSelected ? selectedCardRef : undefined}
                      className={styles.card}
                      data-selected={isSelected ? "true" : undefined}
                      data-status={finding.status}
                    >
                      <div className={styles.cardHeader}>
                        <span className={styles.agentLabel}>
                          <span
                            className={styles.agentRule}
                            data-style={finding.style}
                            aria-hidden="true"
                          />
                          <span>{finding.agentLabel}</span>
                        </span>
                        {isChanged ? (
                          <span className={styles.changedBadge}>
                            Passage changed
                          </span>
                        ) : null}
                      </div>

                      {isChanged ? (
                        <p className={styles.changedQuote}>
                          {`“${finding.quote}”`}
                        </p>
                      ) : (
                        <Button
                          className={styles.quoteButton}
                          onPress={() => {
                            store.selectFinding(finding.findingId, {
                              moveCaret: false,
                            });
                            onRevealWriting?.();
                          }}
                        >
                          {`“${finding.quote}”`}
                        </Button>
                      )}

                      <p className={styles.note}>
                        {renderFormattedNote(finding.note)}
                      </p>

                      {finding.passages.some(
                        (p) => p.documentId !== openDocumentId,
                      ) ? (
                        <ul
                          className={styles.compareList}
                          aria-label="Conflicting passages"
                        >
                          {finding.passages
                            .filter((p) => p.documentId !== openDocumentId)
                            .map((passage, pIdx) => {
                              const docName =
                                documentTitles?.get(passage.documentId) ??
                                "Another chapter";
                              return (
                                <li key={`${passage.documentId}:${pIdx}`}>
                                  <Button
                                    className={styles.compareLink}
                                    onPress={() => {
                                      onJumpToPassage?.(
                                        passage.documentId,
                                        passage.quote,
                                      );
                                      onRevealWriting?.();
                                    }}
                                  >
                                    {`Compare with ${docName}: “${passage.quote}”`}
                                  </Button>
                                </li>
                              );
                            })}
                        </ul>
                      ) : null}

                      <details className={styles.audit}>
                        <summary className={styles.auditSummary}>
                          What it read
                        </summary>
                        <div className={styles.auditBody}>
                          <ul className={styles.sourceList}>
                            {finding.whatItRead.sources.map((source, idx) => {
                              const canOpen =
                                (source.kind === "document" ||
                                  source.kind === "contextDocument") &&
                                source.snapshotId !== null;
                              return (
                                <li key={idx} className={styles.sourceItem}>
                                  {canOpen ? (
                                    <Button
                                      className={styles.sourceLink}
                                      onPress={() =>
                                        onOpenSnapshotSource(source, finding)
                                      }
                                    >
                                      <FileText aria-hidden size={13} />
                                      <span>{source.label}</span>
                                    </Button>
                                  ) : (
                                    <span>{source.label}</span>
                                  )}
                                </li>
                              );
                            })}
                          </ul>
                          <p className={styles.auditFact}>
                            {`Trigger: ${TRIGGER_LABELS[finding.whatItRead.trigger]}`}
                          </p>
                          <p className={styles.auditFact}>
                            {`Why it ran: ${finding.whatItRead.reason}`}
                          </p>
                          <p className={styles.auditFact}>
                            {`Model: ${finding.whatItRead.model}`}
                          </p>
                          {finding.whatItRead.promptVersion ? (
                            <p className={styles.auditFact}>
                              {`Prompt: ${finding.whatItRead.promptVersion}`}
                            </p>
                          ) : null}
                        </div>
                      </details>

                      <div className={styles.actions}>
                        {!isChanged ? (
                          <Button
                            className={styles.actionButton}
                            data-focus-target={isFocusTarget ? "" : undefined}
                            onPress={() => onDiscussFinding(finding)}
                          >
                            <MessageSquare aria-hidden size={13} />
                            <span>{handoffLabel}</span>
                          </Button>
                        ) : null}
                        <Button
                          className={styles.dismissButton}
                          data-focus-target={
                            isChanged && isFocusTarget ? "" : undefined
                          }
                          onPress={() =>
                            store.dismissFinding(finding.findingId)
                          }
                        >
                          <X aria-hidden size={13} />
                          <span>Dismiss</span>
                        </Button>
                      </div>
                    </li>
                  );
                })}
              </ol>
            )}
          </div>
        </>
      )}
    </div>
  );
}
