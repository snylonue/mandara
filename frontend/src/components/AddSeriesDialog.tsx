import { useState } from "react";
import { useTranslation } from "react-i18next";
import { importPluginSeries } from "../acquisition";
import { api } from "../api";
import type { PluginInstance, SeriesBrief } from "../types";
import { AddDialog, useSubmission } from "./AddDialog";
import { emptyManual, manualFields, SeriesMetadataPicker, type SeriesMetadata } from "./MetadataPicker";
import { SeriesContentMatch, type SeriesContentPlan } from "./SeriesContentMatch";
import { matchedEditions, VolumeSelector } from "./VolumeSelector";
import { useToast } from "./toast";

export function AddSeriesDialog({ instances, onClose, onAdded, onSeriesCreated }: {
  instances: PluginInstance[];
  onClose: () => void;
  onAdded: () => void;
  onSeriesCreated: (series: SeriesBrief) => void;
}) {
  const { t } = useTranslation();
  const toast = useToast();
  const [metadata, setMetadata] = useState<SeriesMetadata>(emptyManual);
  const [selected, setSelected] = useState<string[]>([]);
  const [plan, setPlan] = useState<SeriesContentPlan>({ ready: true, assignments: [] });
  const pick = metadata.kind === "plugin" ? metadata.pick : undefined;
  const editions = matchedEditions(plan, selected);
  const submission = useSubmission(async () => {
    if (metadata.kind === "manual") {
      if (!metadata.title.trim()) throw new Error(t("library.seriesNeedsTitle"));
      const result = await api<SeriesBrief>("/series", { method: "POST", body: JSON.stringify(manualFields(metadata)) });
      return { result, attachments: [] };
    }
    if (!pick) throw new Error(t("library.pickMetaFromSeries"));
    const { series, members } = await importPluginSeries(pick.instance.id, pick.item.id, selected);
    const localIds = new Map(members.map(({ external_id, book_id }) => [external_id, book_id]));
    const attachments = editions.map((entry) => {
      const bookId = localIds.get(entry.key);
      if (!bookId) throw new Error(t("library.invalidResponse"));
      return { ...entry, bookId };
    });
    return { result: series, attachments };
  }, (series) => {
    toast.push("success", t("series.created", { title: series.title }));
    onClose();
    onAdded();
    onSeriesCreated(series);
  });

  function changeMetadata(next: SeriesMetadata) {
    setMetadata(next);
    setSelected(next.kind === "plugin" && next.pick ? next.pick.books.map(({ id }) => id) : []);
    setPlan({ ready: true, assignments: [] });
    submission.clearError();
  }

  return (
    <AddDialog title={t("series.create")} submission={submission}
      canSubmit={metadata.kind === "manual" || Boolean(pick && plan.ready)}
      onClose={() => { onClose(); if (submission.started) onAdded(); }}
      submitLabel={t(editions.length ? "library.seriesCreateWithContent" : "series.create")}
      partialError={(failed) => t("library.seriesContentPartial", { failed })}>
      <SeriesMetadataPicker instances={instances} disabled={submission.locked} value={metadata} onChange={changeMetadata} />
      {pick && <>
        <VolumeSelector targets={pick.books} selected={selected} onChange={setSelected} />
        <SeriesContentMatch key={JSON.stringify([pick.instance.id, pick.item.id])}
          targets={pick.books} selectedIds={selected} instances={instances} disabled={submission.locked}
          completedIds={submission.completedIds} failures={submission.failures} onChange={setPlan} />
      </>}
    </AddDialog>
  );
}
