import { useRef } from "react";
import { useTranslation } from "react-i18next";
import type { LoadedPluginInstance, PluginInstance } from "../types";
import { ExtMetaForm, type ExtRecord } from "./ExtMetaForm";
import { SourceSearchPane, type SeriesSourcePick, type SourcePick } from "./SourceSearch";

type ManualFields = { kind: "manual"; title: string; authors: string; description: string; ext: ExtRecord };
export type BookMetadata = ManualFields | { kind: "file"; file?: File } | { kind: "plugin"; pick?: SourcePick };
export type SeriesMetadata = ManualFields | { kind: "plugin"; pick?: SeriesSourcePick };

export function emptyManual(): ManualFields {
  return { kind: "manual", title: "", authors: "", description: "", ext: {} };
}

export function manualFields({ title, authors, description, ext }: ManualFields) {
  return {
    title: title.trim(),
    authors: authors.trim() ? authors.split(/[,，]/).map((s) => s.trim()).filter(Boolean) : undefined,
    description: description.trim() || undefined,
    ext: Object.keys(ext).length ? ext : undefined,
  };
}

function ManualMetadataFields({ kind, value, onChange }: {
  kind: "book" | "series";
  value: ManualFields;
  onChange: (next: ManualFields) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="field">
      <input required placeholder={t(kind === "book" ? "library.bookPlaceholder" : "book.seriesTitlePlaceholder")}
        value={value.title} onChange={(e) => onChange({ ...value, title: e.target.value })} />
      <input placeholder={t("library.authorsPlaceholder")} value={value.authors}
        onChange={(e) => onChange({ ...value, authors: e.target.value })} />
      <textarea placeholder={t("library.descriptionPlaceholder")} value={value.description}
        onChange={(e) => onChange({ ...value, description: e.target.value })} />
      <ExtMetaForm kind={kind} value={value.ext} onChange={(ext) => onChange({ ...value, ext })} />
      <p className="hint">{t(kind === "book" ? "library.modeManualHint" : "series.createHint")}</p>
    </div>
  );
}

function metadataSource(instance: LoadedPluginInstance) {
  return instance.enabled && instance.metadata.capabilities.includes("lookup");
}

type PickerProps<T> = {
  instances: PluginInstance[];
  disabled: boolean;
  value: T;
  onChange: (next: T) => void;
};

export function BookMetadataPicker({ instances, disabled, value, onChange }: PickerProps<BookMetadata>) {
  const { t } = useTranslation();
  const fileInput = useRef<HTMLInputElement>(null);
  return (
    <section className="modal-section">
      <h3>{t("library.sectionMeta")}</h3>
      <div className="row">
        <label className="radio">
          <input type="radio" checked={value.kind === "file"} onChange={() => onChange({ kind: "file" })} />
          {t("library.modeFile")}
        </label>
        <label className="radio">
          <input type="radio" checked={value.kind === "manual"} onChange={() => onChange(emptyManual())} />
          {t("library.modeManual")}
        </label>
        <label className="radio">
          <input type="radio" checked={value.kind === "plugin"} onChange={() => onChange({ kind: "plugin" })} />
          {t("library.modePlugin")}
        </label>
      </div>
      {value.kind === "manual" && <ManualMetadataFields kind="book" value={value} onChange={onChange} />}
      {value.kind === "file" && <div className="field">
        <button className="file-picker" onClick={() => fileInput.current?.click()}>
          {value.file?.name ?? t("library.pickFile")}
        </button>
        <input ref={fileInput} type="file" accept=".epub,.txt,.text" hidden aria-label={t("library.pickMetadataFile")}
          onChange={(event) => {
            const file = event.target.files?.[0];
            if (file) onChange({ kind: "file", file });
            event.target.value = "";
          }} />
        <p className="hint">{t("library.modeFileHint")}</p>
      </div>}
      {value.kind === "plugin" && <div className="field">
        {value.pick ? <div className="source-selection">
          <p className="strong">{t("library.selectedBook", { title: value.pick.item.title })}</p>
          <p className="hint">{value.pick.instance.name} · {value.pick.item.authors.join(" / ")}</p>
          <button className="btn link" autoFocus onClick={() => onChange({ kind: "plugin" })}>{t("library.changeMetadata")}</button>
        </div> : <SourceSearchPane instances={instances} filter={metadataSource} disabled={disabled}
          pickLabel={() => t("library.useAsMetadataSource")} onPick={(pick) => onChange({ kind: "plugin", pick })} />}
      </div>}
    </section>
  );
}

export function SeriesMetadataPicker({ instances, disabled, value, onChange }: PickerProps<SeriesMetadata>) {
  const { t } = useTranslation();
  return (
    <section className="modal-section">
      <h3>{t("library.sectionSeriesMeta")}</h3>
      <div className="row">
        <label className="radio">
          <input type="radio" checked={value.kind === "manual"} onChange={() => onChange(emptyManual())} />
          {t("library.modeManual")}
        </label>
        <label className="radio">
          <input type="radio" checked={value.kind === "plugin"} onChange={() => onChange({ kind: "plugin" })} />
          {t("library.modePlugin")}
        </label>
      </div>
      {value.kind === "manual" ? <ManualMetadataFields kind="series" value={value} onChange={onChange} /> : (
        <div className="field">
          <SourceSearchPane target="series" instances={instances} filter={metadataSource} disabled={disabled}
            pickLabel={() => t("library.useAsSeriesSource")} onPick={(pick) => onChange({ kind: "plugin", pick })}
            onClear={() => onChange({ kind: "plugin" })} />
          {value.pick && <>
            <p className="strong">{t("library.selectedSeries", { title: value.pick.item.title })}</p>
            <p className="hint">{value.pick.item.authors.join(" / ")}</p>
            {value.pick.item.description && <p className="hint">{value.pick.item.description}</p>}
          </>}
        </div>
      )}
    </section>
  );
}
