import { useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { attachContent, type EditionSource } from "../acquisition";
import { Modal } from "./Modal";

export type Attachment = {
  key: string;
  bookId: string;
  content: EditionSource;
  label: string;
};

type Prepared<T> = { result: T; attachments: Attachment[] };

/** Freeze the local targets and editions only after a successful import.
 * A retry reuses this snapshot, never the live picker or the import request. */
export function useSubmission<T>(prepare: () => Promise<Prepared<T>>, complete: (result: T) => void) {
  const { t } = useTranslation();
  const [prepared, setPrepared] = useState<Prepared<T> | null>(null);
  const [completedIds, setCompletedIds] = useState<string[]>([]);
  const [failures, setFailures] = useState<Record<string, string>>({});
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const submitting = useRef(false);

  async function submit() {
    if (submitting.current) return;
    submitting.current = true;
    setBusy(true);
    setError(null);
    setFailures({});
    try {
      const batch = prepared ?? await prepare();
      setPrepared(batch);
      const failed = new Map<string, string>();
      for (const { key, bookId, content, label } of batch.attachments) {
        if (completedIds.includes(key)) continue;
        try {
          await attachContent(bookId, content, label);
          setCompletedIds((prev) => [...prev, key]);
        } catch (err) {
          failed.set(key, err instanceof Error ? err.message : t("library.uploadFailed"));
        }
      }
      if (failed.size) setFailures(Object.fromEntries(failed));
      else complete(batch.result);
    } catch (err) {
      setError(err instanceof Error ? err.message : t("library.uploadFailed"));
    } finally {
      submitting.current = false;
      setBusy(false);
    }
  }

  return {
    busy, started: Boolean(prepared), locked: busy || Boolean(prepared),
    completedIds, failures, total: prepared?.attachments.length ?? 0,
    error, clearError: () => setError(null), submit,
  };
}

export function AddDialog({ title, submission, onClose, submitLabel, canSubmit = true,
  partialError, children, closeLabel }: {
  title: string;
  submission: ReturnType<typeof useSubmission>;
  onClose: () => void;
  submitLabel: string;
  canSubmit?: boolean;
  partialError: (failed: number) => string;
  children: ReactNode;
  closeLabel?: string;
}) {
  const { t } = useTranslation();
  const { busy, started, locked, total, completedIds, failures, error, submit } = submission;
  const failed = Object.keys(failures).length;
  function close() { if (!busy) onClose(); }
  return (
    <Modal open onClose={close} title={title} wide>
      <p className="hint">{t("library.sharedHint")}</p>
      <fieldset className="add-form" disabled={locked}>{children}</fieldset>
      {error && <p className="error" role="alert">{error}</p>}
      {failed > 0 && <p className="error" role="alert">{partialError(failed)}</p>}
      <div className="modal-actions">
        <button disabled={busy} onClick={close}>{closeLabel ?? t(started ? "common.close" : "library.cancel")}</button>
        <button className="btn primary" disabled={busy || (!started && !canSubmit)} onClick={() => void submit()}>
          {busy ? total ? t("library.uploadingProgress", { done: completedIds.length, total }) : t("library.uploading")
            : started ? t("library.retryFailedContent") : submitLabel}
        </button>
      </div>
    </Modal>
  );
}
