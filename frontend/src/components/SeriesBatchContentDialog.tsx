// Attach matched editions to existing books; never import or replace their metadata.
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import type { BookEntry, SeriesBrief } from "../types";
import { AddDialog, useSubmission } from "./AddDialog";
import { SeriesContentMatch, type SeriesContentPlan } from "./SeriesContentMatch";
import { usePluginInstances } from "./SourceSearch";
import { matchedEditions, VolumeSelector } from "./VolumeSelector";
import { useToast } from "./toast";

/** Mounted once per draft, using a snapshot of the saved series order. */
export function SeriesBatchContentDialog({ series, books, onClose, onChanged }: {
  series: SeriesBrief;
  books: BookEntry[];
  onClose: () => void;
  onChanged: () => Promise<void>;
}) {
  const { t } = useTranslation();
  const toast = useToast();
  const instances = usePluginInstances();
  const [selected, setSelected] = useState(() => books.filter((entry) => !entry.files.length).map((entry) => entry.book.id));
  const targets = useMemo(() => books.map((entry, index) => {
    const volume = t("series.volumeLabel", { volume: entry.book.volume_no || index + 1 });
    return { id: entry.book.id, title: entry.book.title === series.title ? volume : volume + " · " + entry.book.title };
  }), [books, series.title, t]);
  const [plan, setPlan] = useState<SeriesContentPlan>({ ready: true, assignments: [] });
  const editions = matchedEditions(plan, selected);

  function finish(changed: boolean) {
    onClose();
    if (changed) void onChanged().catch((err) => toast.push("error", err instanceof Error ? err.message : t("common.failed")));
  }
  const submission = useSubmission(async () => ({
    result: editions.length,
    attachments: editions.map((entry) => ({ ...entry, bookId: entry.key })),
  }), (count) => {
    toast.push("success", t("series.batchContentAdded", { count }));
    finish(true);
  });

  return (
    <AddDialog title={t("series.batchContentTitle")} submission={submission} canSubmit={plan.ready && editions.length > 0}
      onClose={() => finish(submission.started)} closeLabel={t("common.close")}
      submitLabel={t("series.batchAddContent", { count: editions.length })}
      partialError={(failed) => t("series.batchContentPartial", { failed })}>
      <p className="hint">{t("series.batchContentHint")}</p>
      <VolumeSelector targets={targets} selected={selected} onChange={setSelected} fileCounts={books.map(({ files }) => files.length)} />
      <SeriesContentMatch targets={targets} selectedIds={selected} instances={instances} disabled={submission.locked}
        completedIds={submission.completedIds} failures={submission.failures} onChange={setPlan}
        heading={t("series.batchContentSource")} skipLabel={t("series.batchSkipContent")} />
    </AddDialog>
  );
}
