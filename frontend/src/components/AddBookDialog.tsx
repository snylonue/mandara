import { useState } from "react";
import { useTranslation } from "react-i18next";
import { importBook } from "../acquisition";
import type { PluginInstance } from "../types";
import { AddDialog, useSubmission } from "./AddDialog";
import { attachmentsFor, ContentEditor, fileEdition, type ContentDraft } from "./ContentEditor";
import { BookMetadataPicker, manualFields, type BookMetadata } from "./MetadataPicker";
import { useToast } from "./toast";

export function AddBookDialog({ instances, onClose, onAdded }: {
  instances: PluginInstance[];
  onClose: () => void;
  onAdded: () => void;
}) {
  const { t } = useTranslation();
  const toast = useToast();
  const [metadata, setMetadata] = useState<BookMetadata>({ kind: "file" });
  const [draft, setDraft] = useState<ContentDraft>({ selectedSuggestions: [], additionalContents: [] });
  const { selectedSuggestions, additionalContents } = draft;
  const count = selectedSuggestions.length + additionalContents.length;
  const ready = metadata.kind === "manual" ? metadata.title.trim() : metadata.kind === "file" ? metadata.file : metadata.pick;

  function create() {
    switch (metadata.kind) {
      case "manual":
        if (!metadata.title.trim()) throw new Error(t("library.manualNeedsTitle"));
        return importBook({ metadata: { kind: "manual", ...manualFields(metadata) } });
      case "file": {
        if (!metadata.file) throw new Error(t("library.pickMetadataFile"));
        const [selected] = selectedSuggestions;
        return importBook({
          metadata: { kind: "file" },
          edition: selected ? { label: selected.label.trim() || undefined } : undefined,
        }, metadata.file);
      }
      case "plugin": {
        if (!metadata.pick) throw new Error(t("library.pickMetaFromPlugin"));
        const { instance, item } = metadata.pick;
        return importBook({
          metadata: { kind: "plugin", source: instance.id, book_id: item.id },
          selected_contents: selectedSuggestions.flatMap(({ content, label }) => content.kind === "plugin"
            ? [{ content_id: content.id, label: label.trim() || undefined }] : []),
        });
      }
    }
  }

  const submission = useSubmission(async () => {
    const { book } = await create();
    return { result: book, attachments: attachmentsFor(book.id, draft) };
  }, (book) => {
    toast.push("success", t(count ? "library.addedBatch" : "library.added", { title: book.title, count }));
    onClose();
    onAdded();
  });

  function changeMetadata(next: BookMetadata) {
    setMetadata(next);
    submission.clearError();
    const file = next.kind === "file" && next.file;
    const alreadyAdded = additionalContents.some(({ content }) => content.kind === "file" && content.file === file);
    setDraft({ additionalContents, selectedSuggestions: file && !alreadyAdded ? [fileEdition(file)] : [] });
  }

  return (
    <AddDialog title={t("library.addBook")} submission={submission}
      onClose={() => { onClose(); if (submission.started) onAdded(); }}
      submitLabel={count > 1 ? t("library.addContents", { count }) : t(count ? "library.addBook" : "library.addMetadataOnly")}
      partialError={(failed) => t("library.bookContentPartial", { failed })}>
      <BookMetadataPicker instances={instances} disabled={submission.locked} value={metadata} onChange={changeMetadata} />
      <section className="modal-section">
        <h3>{t("library.sectionAcquire")}</h3>
        <ContentEditor instances={instances} draft={draft} submission={submission}
          suggestion={metadata.kind === "file" ? metadata.file : metadata.kind === "plugin" ? metadata.pick : undefined}
          onChange={(next) => { setDraft(next); submission.clearError(); }} />
      </section>
      <div className="add-summary" role="status">
        <p>{t(submission.started ? "library.metadataSaved" : !ready ? "library.metadataMissing"
          : metadata.kind === "file" ? "library.metadataFromFile" : "library.metadataReady")}</p>
        {count === 0 && <p className="hint">{t("library.tabMetaOnlyHint")}</p>}
      </div>
    </AddDialog>
  );
}
