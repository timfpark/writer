import { Maximize2, Pencil, RotateCcw, Trash2 } from "lucide-react";
import { useMemo, useState, useSyncExternalStore } from "react";
import {
  Button,
  Input,
  Label,
  TextArea,
  TextField,
  ToggleButton,
} from "react-aria-components";
import type { ArtifactEntry, ArtifactProvenance } from "../api/client";
import type { ArtifactsStore, ReferenceSection } from "./artifacts";
import styles from "./ReferenceTab.module.css";

interface ReferenceTabProps {
  store: ArtifactsStore;
  bookRootId?: string | null;
  scopeTitle: string;
  documentTitles: ReadonlyMap<string, string>;
  onJumpToCitation: (documentId: string, quote: string) => void;
  onRevealWriting?: () => void;
}

const PROVENANCE_LABELS: Record<ArtifactProvenance, string> = {
  extracted: "Extracted",
  editedByYou: "Edited by you",
  conflict: "Conflict",
};

const SECTIONS: readonly { id: ReferenceSection; label: string }[] = [
  { id: "storyNotes", label: "Story notes" },
  { id: "timeline", label: "Timeline" },
];

function primaryFieldKey(entry: ArtifactEntry): string {
  if (entry.artifactKind === "timeline") {
    return "event";
  }
  return "fact";
}

function primaryFieldValue(entry: ArtifactEntry): string {
  const key = primaryFieldKey(entry);
  return entry.fields[key] ?? Object.values(entry.fields).join("\n");
}

// ADR 0011 and ADR 0014's Reference tab inside the Assistant pane: shows
// book-scoped Story notes and Timeline with passage citations, provenance
// badges (`Extracted`, `Edited by you`, `Conflict`), inline `Save`,
// `Revert to extracted`, `Delete`, and `Expand` for full-width tables.
export function ReferenceTab({
  store,
  bookRootId,
  scopeTitle,
  documentTitles,
  onJumpToCitation,
  onRevealWriting,
}: ReferenceTabProps) {
  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draftTitle, setDraftTitle] = useState("");
  const [draftDetail, setDraftDetail] = useState("");
  const [savingId, setSavingId] = useState<string | null>(null);

  const scopeMatches =
    bookRootId === undefined ||
    (bookRootId !== null && snapshot.bookRootId === bookRootId);
  const scopedEntries = useMemo(
    () => (scopeMatches ? snapshot.entries : []),
    [scopeMatches, snapshot.entries],
  );

  const counts = useMemo(() => {
    let storyNotes = 0;
    let timeline = 0;
    for (const entry of scopedEntries) {
      if (entry.artifactKind === "storyNotes") storyNotes += 1;
      else if (entry.artifactKind === "timeline") timeline += 1;
    }
    return { storyNotes, timeline };
  }, [scopedEntries]);

  const visibleEntries = useMemo(
    () =>
      scopedEntries.filter(
        (entry) => entry.artifactKind === snapshot.activeSection,
      ),
    [scopedEntries, snapshot.activeSection],
  );

  function startEdit(entry: ArtifactEntry) {
    setEditingId(entry.entryId);
    setDraftTitle(entry.title);
    setDraftDetail(primaryFieldValue(entry));
  }

  async function commitEdit(entry: ArtifactEntry) {
    if (!draftTitle.trim() || !draftDetail.trim()) return;
    setSavingId(entry.entryId);
    const nextFields: Record<string, string> = { ...entry.fields };
    if (entry.artifactKind === "timeline") {
      nextFields["when"] = draftTitle.trim();
      nextFields["event"] = draftDetail.trim();
    } else {
      nextFields["fact"] = draftDetail.trim();
    }
    const ok = await store.saveOverride(
      entry.entryId,
      draftTitle.trim(),
      nextFields,
    );
    setSavingId(null);
    if (ok) {
      setEditingId(null);
    }
  }

  return (
    <div className={styles.panel}>
      <div className={styles.toolbar}>
        <fieldset className={styles.sections}>
          <legend className={styles.srOnly}>Reference section</legend>
          {SECTIONS.map((section, idx) => (
            <ToggleButton
              key={section.id}
              className={styles.sectionButton}
              isSelected={snapshot.activeSection === section.id}
              onChange={() => {
                setEditingId(null);
                store.setActiveSection(section.id);
              }}
              data-focus-target={idx === 0 ? "" : undefined}
            >
              <span>{section.label}</span>
              {counts[section.id] > 0 ? (
                <span className={styles.sectionCount}>
                  {counts[section.id]}
                </span>
              ) : null}
            </ToggleButton>
          ))}
        </fieldset>

        <Button
          className={styles.expandButton}
          onPress={() => {
            store.setExpanded(true);
            onRevealWriting?.();
          }}
        >
          <Maximize2 size={14} aria-hidden="true" />
          <span>Expand</span>
        </Button>
      </div>

      <p className={styles.scopeLabel}>{scopeTitle}</p>

      {snapshot.error ? (
        <p className={styles.errorNote} role="alert">
          {snapshot.error}
        </p>
      ) : null}

      <div className={styles.listWrap}>
        {visibleEntries.length === 0 ? (
          <p className={styles.emptyHint}>
            {snapshot.loading
              ? "Loading reference notes…"
              : snapshot.activeSection === "timeline"
                ? "No timeline entries yet. Timeline entries appear automatically after a chapter settles."
                : "No story notes yet. Characters, places, and objects appear automatically after a chapter settles."}
          </p>
        ) : (
          <ol
            className={styles.list}
            aria-label={
              snapshot.activeSection === "timeline" ? "Timeline" : "Story notes"
            }
          >
            {visibleEntries.map((entry) => {
              const isEditing = editingId === entry.entryId;
              const isBusy = savingId === entry.entryId;
              const badgeClass =
                entry.provenance === "editedByYou"
                  ? `${styles.badge} ${styles.badgeEdited}`
                  : entry.provenance === "conflict"
                    ? `${styles.badge} ${styles.badgeConflict}`
                    : styles.badge;

              return (
                <li key={entry.entryId} className={styles.card}>
                  <div className={styles.cardHeader}>
                    <div className={styles.titleGroup}>
                      {entry.artifactKind === "storyNotes" ? (
                        <span className={styles.category}>
                          {entry.category}
                        </span>
                      ) : null}
                      <h3 className={styles.entryTitle}>{entry.title}</h3>
                    </div>
                    <div className={styles.badges}>
                      <span className={badgeClass}>
                        {PROVENANCE_LABELS[entry.provenance]}
                      </span>
                      {entry.stale ? (
                        <span className={styles.badge}>Stale</span>
                      ) : null}
                    </div>
                  </div>

                  {isEditing ? (
                    <div className={styles.editForm}>
                      <TextField
                        className={styles.fieldLabel}
                        value={draftTitle}
                        onChange={setDraftTitle}
                      >
                        <Label>
                          {entry.artifactKind === "timeline"
                            ? "When"
                            : "Entity"}
                        </Label>
                        <Input className={styles.textInput} />
                      </TextField>
                      <TextField
                        className={styles.fieldLabel}
                        value={draftDetail}
                        onChange={setDraftDetail}
                      >
                        <Label>
                          {entry.artifactKind === "timeline" ? "Event" : "Fact"}
                        </Label>
                        <TextArea className={styles.textArea} rows={3} />
                      </TextField>
                      <div className={styles.actions}>
                        <Button
                          className={`${styles.actionButton} ${styles.saveButton}`}
                          isDisabled={
                            isBusy || !draftTitle.trim() || !draftDetail.trim()
                          }
                          onPress={() => void commitEdit(entry)}
                        >
                          Save
                        </Button>
                        <Button
                          className={styles.actionButton}
                          isDisabled={isBusy}
                          onPress={() => setEditingId(null)}
                        >
                          Cancel
                        </Button>
                      </div>
                    </div>
                  ) : (
                    <>
                      <p className={styles.fieldText}>
                        {primaryFieldValue(entry)}
                      </p>

                      {entry.citations.length > 0 ? (
                        <ul
                          className={styles.citations}
                          aria-label="Source passages"
                        >
                          {entry.citations.map((cite, cIdx) => {
                            const docTitle =
                              documentTitles.get(cite.documentId) ??
                              "Source chapter";
                            return (
                              <li key={`${cite.documentId}:${cIdx}`}>
                                <Button
                                  className={styles.citationLink}
                                  onPress={() => {
                                    onJumpToCitation(
                                      cite.documentId,
                                      cite.quote,
                                    );
                                    onRevealWriting?.();
                                  }}
                                >
                                  {`${docTitle}: “${cite.quote}”`}
                                </Button>
                              </li>
                            );
                          })}
                        </ul>
                      ) : null}

                      <div className={styles.actions}>
                        <Button
                          className={styles.actionButton}
                          onPress={() => startEdit(entry)}
                        >
                          <Pencil size={12} aria-hidden="true" />
                          <span>Edit</span>
                        </Button>
                        {entry.provenance === "editedByYou" ? (
                          <Button
                            className={styles.actionButton}
                            onPress={() =>
                              void store.revertOverride(entry.entryId)
                            }
                          >
                            <RotateCcw size={12} aria-hidden="true" />
                            <span>Revert to extracted</span>
                          </Button>
                        ) : null}
                        <Button
                          className={styles.actionButton}
                          onPress={() => void store.deleteEntry(entry.entryId)}
                        >
                          <Trash2 size={12} aria-hidden="true" />
                          <span>Delete</span>
                        </Button>
                      </div>
                    </>
                  )}
                </li>
              );
            })}
          </ol>
        )}
      </div>
    </div>
  );
}
