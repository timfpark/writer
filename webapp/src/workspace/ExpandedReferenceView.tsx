import { ArrowLeft, Pencil, RotateCcw, Trash2 } from "lucide-react";
import {
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { Button, Input, TextArea, ToggleButton } from "react-aria-components";
import type { ArtifactEntry, ArtifactProvenance } from "../api/client";
import type { ArtifactsStore, ReferenceSection } from "./artifacts";
import styles from "./ExpandedReferenceView.module.css";

interface ExpandedReferenceViewProps {
  store: ArtifactsStore;
  bookRootId?: string | null;
  scopeTitle: string;
  documentTitles: ReadonlyMap<string, string>;
  onClose: () => void;
  onJumpToCitation: (documentId: string, quote: string) => void;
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

function detailValue(entry: ArtifactEntry): string {
  if (entry.artifactKind === "timeline") {
    return entry.fields["event"] ?? Object.values(entry.fields).join("\n");
  }
  return entry.fields["fact"] ?? Object.values(entry.fields).join("\n");
}

// ADR 0011 full-width Reference view in the center writing region, keeping the
// live document editor mounted underneath so unsaved edits and undo survive.
// `Back to document` and `Escape` return straight to the open document.
export function ExpandedReferenceView({
  store,
  bookRootId,
  scopeTitle,
  documentTitles,
  onClose,
  onJumpToCitation,
}: ExpandedReferenceViewProps) {
  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draftTitle, setDraftTitle] = useState("");
  const [draftDetail, setDraftDetail] = useState("");
  const containerRef = useRef<HTMLElement>(null);
  const backButtonRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    backButtonRef.current?.focus({ preventScroll: true });
    // On narrow viewports, opening Expand also closes the overlaid Assistant
    // modal, whose React Aria focus restoration runs on the next animation
    // frame. Re-assert focus on the back button if it moved outside this view.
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
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (
        document.activeElement?.closest("[role='dialog'], [role='alertdialog']")
      ) {
        return;
      }
      if (editingId) {
        event.preventDefault();
        setEditingId(null);
        return;
      }
      event.preventDefault();
      onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [editingId, onClose]);

  const scopeMatches =
    bookRootId === undefined ||
    (bookRootId !== null && snapshot.bookRootId === bookRootId);
  const scopedEntries = useMemo(
    () => (scopeMatches ? snapshot.entries : []),
    [scopeMatches, snapshot.entries],
  );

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
    setDraftDetail(detailValue(entry));
  }

  async function commitEdit(entry: ArtifactEntry) {
    if (!draftTitle.trim() || !draftDetail.trim()) return;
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
    if (ok) setEditingId(null);
  }

  return (
    <section
      ref={containerRef}
      className={styles.view}
      aria-label={
        snapshot.activeSection === "timeline"
          ? "Expanded timeline"
          : "Expanded story notes"
      }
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
            <span>Back to document</span>
          </Button>
          <div>
            <h1 className={styles.heading}>
              {snapshot.activeSection === "timeline"
                ? "Timeline"
                : "Story notes"}
            </h1>
            <p className={styles.scope}>{scopeTitle}</p>
          </div>
        </div>

        <fieldset className={styles.sections}>
          <legend className={styles.srOnly}>Reference section</legend>
          {SECTIONS.map((section) => (
            <ToggleButton
              key={section.id}
              className={styles.sectionButton}
              isSelected={snapshot.activeSection === section.id}
              onChange={() => {
                setEditingId(null);
                store.setActiveSection(section.id);
              }}
            >
              {section.label}
            </ToggleButton>
          ))}
        </fieldset>
      </div>

      {snapshot.error ? (
        <p className={styles.errorNote} role="alert">
          {snapshot.error}
        </p>
      ) : null}

      {visibleEntries.length === 0 ? (
        <p className={styles.emptyHint}>
          {snapshot.loading
            ? "Loading reference notes…"
            : snapshot.activeSection === "timeline"
              ? "No timeline entries yet for this scope."
              : "No story notes yet for this scope."}
        </p>
      ) : (
        <div className={styles.tableWrap}>
          <table className={styles.table}>
            <thead>
              <tr>
                {snapshot.activeSection === "storyNotes" ? (
                  <th scope="col">Category</th>
                ) : null}
                <th scope="col">
                  {snapshot.activeSection === "timeline" ? "When" : "Entry"}
                </th>
                <th scope="col">
                  {snapshot.activeSection === "timeline" ? "Event" : "Details"}
                </th>
                <th scope="col">Status</th>
                <th scope="col">Sources</th>
                <th scope="col">Actions</th>
              </tr>
            </thead>
            <tbody>
              {visibleEntries.map((entry) => {
                const isEditing = editingId === entry.entryId;
                const badgeClass =
                  entry.provenance === "editedByYou"
                    ? `${styles.badge} ${styles.badgeEdited}`
                    : entry.provenance === "conflict"
                      ? `${styles.badge} ${styles.badgeConflict}`
                      : styles.badge;
                return (
                  <tr key={entry.entryId}>
                    {snapshot.activeSection === "storyNotes" ? (
                      <td>{entry.category}</td>
                    ) : null}
                    <td>
                      {isEditing ? (
                        <Input
                          className={styles.textInput}
                          aria-label={
                            snapshot.activeSection === "timeline"
                              ? "When"
                              : "Entity"
                          }
                          value={draftTitle}
                          onChange={(e) => setDraftTitle(e.target.value)}
                        />
                      ) : (
                        entry.title
                      )}
                    </td>
                    <td className={styles.detailsCell}>
                      {isEditing ? (
                        <TextArea
                          className={styles.textArea}
                          aria-label={
                            snapshot.activeSection === "timeline"
                              ? "Event"
                              : "Details"
                          }
                          rows={3}
                          value={draftDetail}
                          onChange={(e) => setDraftDetail(e.target.value)}
                        />
                      ) : (
                        detailValue(entry)
                      )}
                    </td>
                    <td>
                      <span className={badgeClass}>
                        {PROVENANCE_LABELS[entry.provenance]}
                      </span>
                      {entry.stale ? (
                        <span className={styles.badge}>Stale</span>
                      ) : null}
                    </td>
                    <td>
                      <ul className={styles.citationList}>
                        {entry.citations.map((cite, idx) => (
                          <li key={`${cite.documentId}:${idx}`}>
                            <Button
                              className={styles.citationLink}
                              onPress={() => {
                                onJumpToCitation(cite.documentId, cite.quote);
                              }}
                            >
                              {`${documentTitles.get(cite.documentId) ?? "Chapter"}: “${cite.quote}”`}
                            </Button>
                          </li>
                        ))}
                      </ul>
                    </td>
                    <td>
                      <div className={styles.actions}>
                        {isEditing ? (
                          <>
                            <Button
                              className={`${styles.actionButton} ${styles.saveButton}`}
                              onPress={() => void commitEdit(entry)}
                            >
                              Save
                            </Button>
                            <Button
                              className={styles.actionButton}
                              onPress={() => setEditingId(null)}
                            >
                              Cancel
                            </Button>
                          </>
                        ) : (
                          <>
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
                              onPress={() =>
                                void store.deleteEntry(entry.entryId)
                              }
                            >
                              <Trash2 size={12} aria-hidden="true" />
                              <span>Delete</span>
                            </Button>
                          </>
                        )}
                      </div>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </section>
  );
}
