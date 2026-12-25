// A listed or explicitly entered content ID must resolve before it can be picked.
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import type { PluginContentPreview } from "../types";
import type { ContentSelection, usePreviewLoader } from "./pluginContent";

type Props = ContentSelection & {
  source: string;
  id: string;
  title?: string;
  disabled: boolean;
  load: ReturnType<typeof usePreviewLoader>;
};

/** Key this component by candidate so that a new ID never displays an old preview. */
export function PluginContentChoice({ source, id, title, disabled, selected, onPick, load }: Props) {
  const { t } = useTranslation();
  const [preview, setPreview] = useState<PluginContentPreview | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Direct input already expresses intent. Listed rows wait for an explicit
  // preview so a long series does not trigger one request per volume.
  const [requested, setRequested] = useState(title === undefined);
  const [retry, setRetry] = useState(0);

  useEffect(() => {
    if (!requested) return;
    const controller = new AbortController();
    const { signal } = controller;
    setError(null);
    const timer = window.setTimeout(() => {
      load(source, id, signal)
        .then((value) => { if (!signal.aborted) setPreview(value); })
        .catch((err) => {
          if (!signal.aborted) setError(err instanceof Error && err.message ? err.message : t("common.failed"));
        });
    }, title === undefined ? 250 : 0);
    return () => { window.clearTimeout(timer); controller.abort(); };
  }, [source, id, title, load, requested, retry, t]);

  const added = selected.some((item) => item.source === source && item.id === id);
  if (!requested) return <button type="button" disabled={disabled || added} onClick={() => setRequested(true)}>
    {t(added ? "library.sourceContentSelected" : "plugin.previewContent")}
  </button>;

  return <div className="field">
    <div role="status" className="hint">
      {error ? <>{error} <button type="button" className="btn link" disabled={disabled}
        onClick={() => setRetry((value) => value + 1)}>{t("library.retryContent")}</button></>
        : !preview ? t("library.checkingSourceContent")
        : preview.mode === "file" ? t("library.sourceContentFile")
        : t("library.sourceContentChapters", { count: preview.chapter_count })}
    </div>
    {preview && <button type="button" disabled={disabled || added}
      onClick={() => onPick({ source, id, title: title || id })}>
      {t(added ? "library.sourceContentSelected" : title === undefined ? "library.addSourceContent" : "plugin.chooseContentFile")}
    </button>}
  </div>;
}
