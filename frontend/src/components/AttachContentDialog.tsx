import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { PluginInstance } from "../types";
import { AddDialog, useSubmission } from "./AddDialog";
import { attachmentsFor, ContentEditor, type ContentDraft } from "./ContentEditor";
import { useToast } from "./toast";

export function AttachContentDialog({ bookId, instances, onClose, onChanged }: {
  bookId: string;
  instances: PluginInstance[];
  onClose: () => void;
  onChanged: () => void;
}) {
  const { t } = useTranslation();
  const toast = useToast();
  const [draft, setDraft] = useState<ContentDraft>({ selectedSuggestions: [], additionalContents: [] });
  const count = draft.additionalContents.length;
  const submission = useSubmission(async () => ({
    result: count, attachments: attachmentsFor(bookId, draft),
  }), (added) => {
    toast.push("success", t("book.attached", { count: added }));
    onClose();
    onChanged();
  });
  return (
    <AddDialog title={t("book.attachTitle")} submission={submission} canSubmit={count > 0}
      onClose={() => { onClose(); if (submission.completedIds.length) onChanged(); }}
      partialError={(failed) => t("book.attachPartial", { failed })}
      submitLabel={count > 1 ? t("library.addContents", { count }) : t("book.attachConfirm")}>
      <ContentEditor instances={instances} draft={draft} submission={submission} onChange={setDraft} />
    </AddDialog>
  );
}
