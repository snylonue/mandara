import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { EditionSource } from "../acquisition";
import type { PluginInstance } from "../types";
import type { Attachment, useSubmission } from "./AddDialog";
import { isContentSource, PluginContentPicker } from "./PluginContentPicker";
import type { ContentPick } from "./pluginContent";
import type { SourcePick } from "./SourceSearch";

type Edition = { content: EditionSource; title: string; label: string };
export type ContentDraft = { selectedSuggestions: Edition[]; additionalContents: Edition[] };

export function fileEdition(file: File): Edition {
  return { content: { kind: "file", file }, title: file.name, label: "" };
}

// Indices are stable in the locked draft, including when two files have the same name.
export function attachmentsFor(bookId: string, { additionalContents }: ContentDraft): Attachment[] {
  return additionalContents.map(({ content, label }, index) => ({ key: String(index), bookId, content, label }));
}

export function ContentEditor({ instances, suggestion, draft, onChange, submission }: {
  instances: PluginInstance[];
  suggestion?: SourcePick | File;
  draft: ContentDraft;
  onChange: (draft: ContentDraft) => void;
  submission: ReturnType<typeof useSubmission>;
}) {
  const { t } = useTranslation();
  const uploadInput = useRef<HTMLInputElement>(null);
  const [showPlugins, setShowPlugins] = useState(false);
  const { selectedSuggestions, additionalContents } = draft;
  const { locked, started, completedIds, failures } = submission;
  const editions = [...selectedSuggestions, ...additionalContents];
  const selected = editions.flatMap(({ content }) => content.kind === "plugin" ? [content] : []);
  const files = editions.flatMap(({ content }) => content.kind === "file" ? [content.file] : []);

  function addPlugin(group: keyof ContentDraft, { source, id, title }: ContentPick) {
    if (selected.some((entry) => entry.source === source && entry.id === id)) return;
    const entry: Edition = { content: { kind: "plugin", source, id }, title: title || id, label: "" };
    onChange({ ...draft, [group]: [...draft[group], entry] });
  }

  function rows(group: keyof ContentDraft) {
    const suggested = group === "selectedSuggestions";
    return draft[group].map(({ title, content, label }, index) => {
      const done = suggested ? started : completedIds.includes(String(index));
      const failure = !suggested && failures[index];
      const provider = content.kind === "plugin" && instances.find((i) => i.id === content.source);
      return (
        <li key={group + index}>
          <div className="file-item-head">
            <span className="strong">{title}</span>
            {provider && <span className="hint">{provider.name}</span>}
            {suggested && <span className="hint">{t("library.importTogether")}</span>}
            {!started && <button className="btn link danger" onClick={() =>
              onChange({ ...draft, [group]: draft[group].filter((_, i) => i !== index) })}>
              {t("library.removeFile")}
            </button>}
          </div>
          <div className="row item-settings">
            <input placeholder={t("library.labelPlaceholder")} aria-label={t("library.seriesLabelFor", { title })}
              value={label} onChange={(event) => onChange({ ...draft, [group]: draft[group].map((entry, i) =>
                i === index ? { ...entry, label: event.target.value } : entry) })} />
          </div>
          {done && <p role="status" className="hint">{t("library.contentDone")}</p>}
          {failure && <p className="error">{failure}</p>}
        </li>
      );
    });
  }

  return (
    <div className="content-inputs">
      {!started && suggestion && (suggestion instanceof File ? (
        <label className="radio">
          <input type="checkbox" checked={selectedSuggestions.length > 0}
            disabled={additionalContents.some(({ content }) => content.kind === "file" && content.file === suggestion)}
            onChange={(event) => onChange({ ...draft, selectedSuggestions: event.target.checked ? [fileEdition(suggestion)] : [] })} />
          {t("library.includeMetadataFile")}
        </label>
      ) : isContentSource(suggestion.instance) ? (
        <PluginContentPicker key={JSON.stringify([suggestion.instance.id, suggestion.item.id])}
          instances={instances} disabled={locked} selected={selected} suggestion={suggestion}
          onPick={(pick) => addPlugin("selectedSuggestions", pick)} />
      ) : <p className="hint">{t("library.sourceMetadataOnly")}</p>)}
      <p role="status" className="strong">{t(editions.length ? "library.contentReady" : "library.contentMissing", { count: editions.length })}</p>
      {editions.length > 0 && <ul className="picker-list file-list">
        {rows("selectedSuggestions")}
        {rows("additionalContents")}
      </ul>}
      {!started && <>
        <div className="row">
          <button className="btn" onClick={() => uploadInput.current?.click()}>{t("library.tabUpload")}</button>
          <input ref={uploadInput} type="file" accept=".epub,.txt,.text" multiple hidden aria-label={t("library.tabUpload")}
            onChange={(event) => {
              const picked = Array.from(new Set(event.target.files ?? [])).filter((file) => !files.includes(file));
              onChange({ ...draft, additionalContents: [...additionalContents, ...picked.map(fileEdition)] });
              event.target.value = "";
            }} />
          <button className="btn" aria-expanded={showPlugins} aria-label={t("library.tabPlugin")}
            onClick={() => setShowPlugins(!showPlugins)}>{t("library.tabPlugin")}</button>
        </div>
        {showPlugins && <PluginContentPicker instances={instances} disabled={locked} selected={selected}
          onPick={(pick) => addPlugin("additionalContents", pick)} />}
        <p className="hint">{t("library.contentBothHint")}</p>
      </>}
    </div>
  );
}
