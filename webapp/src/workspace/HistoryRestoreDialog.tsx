import {
  Button,
  Dialog,
  Heading,
  Modal,
  ModalOverlay,
} from "react-aria-components";
import styles from "./dialog.module.css";

export type RestoreTarget =
  | {
      kind: "workspace";
      commitId: string;
      commitLabel: string;
    }
  | {
      kind: "document";
      commitId: string;
      commitLabel: string;
      itemId: string;
      title: string;
      deleted: boolean;
    }
  | {
      kind: "folder";
      commitId: string;
      commitLabel: string;
      itemId: string;
      title: string;
      descendants: number;
    };

interface HistoryRestoreDialogProps {
  target: RestoreTarget;
  restoring: boolean;
  onConfirm: () => void;
  onClose: () => void;
}

function dialogHeading(target: RestoreTarget): string {
  if (target.kind === "workspace") {
    return `Restore workspace to “${target.commitLabel}”?`;
  }
  if (target.kind === "document") {
    return target.deleted
      ? `Recover “${target.title}”?`
      : `Restore “${target.title}”?`;
  }
  return `Recover folder “${target.title}”?`;
}

function dialogBody(target: RestoreTarget): string {
  const safetyNote =
    "Writer saves an automatic safety snapshot of any uncommitted working changes first, so you can always switch back.";
  if (target.kind === "workspace") {
    return `This replaces every folder and document in your working workspace with its state at “${target.commitLabel}”. Items created after this commit are removed from the working tree, and deleted items reappear. ${safetyNote}`;
  }
  if (target.kind === "document") {
    if (target.deleted) {
      return `This recovers “${target.title}” from “${target.commitLabel}” into its original folder (or the top level if that folder was removed). ${safetyNote}`;
    }
    return `This replaces the text and language of “${target.title}” with its version from “${target.commitLabel}”, keeping its current title and location. ${safetyNote}`;
  }
  const items =
    target.descendants === 0
      ? "the empty folder"
      : target.descendants === 1
        ? "the folder and 1 deleted item inside it"
        : `the folder and up to ${target.descendants} deleted items inside it`;
  return `This recovers ${items} from “${target.commitLabel}”. ${safetyNote}`;
}

function confirmLabel(target: RestoreTarget): string {
  if (target.kind === "workspace") return "Restore workspace";
  if (target.kind === "document") {
    return target.deleted ? "Recover document" : "Restore document";
  }
  return "Recover folder";
}

// Asks for confirmation before restoring the workspace, a document, or a
// deleted folder from history, per ADR 0015.
export function HistoryRestoreDialog({
  target,
  restoring,
  onConfirm,
  onClose,
}: HistoryRestoreDialogProps) {
  return (
    <ModalOverlay
      className={styles.overlay}
      isOpen
      isDismissable={!restoring}
      onOpenChange={(isOpen) => {
        if (!isOpen && !restoring) onClose();
      }}
    >
      <Modal className={styles.modal}>
        <Dialog role="alertdialog" className={styles.dialog}>
          <Heading slot="title" className={styles.title}>
            {dialogHeading(target)}
          </Heading>
          <p className={styles.body}>{dialogBody(target)}</p>
          <div className={styles.buttons}>
            <Button
              slot="close"
              className={styles.button}
              isDisabled={restoring}
            >
              Cancel
            </Button>
            <Button
              className={`${styles.button} ${styles.confirm}`}
              isDisabled={restoring}
              onPress={onConfirm}
            >
              {restoring ? "Restoring…" : confirmLabel(target)}
            </Button>
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
