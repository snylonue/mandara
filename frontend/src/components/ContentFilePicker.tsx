// Enumerated files can be individual editions or candidates for series matching.
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { api } from "../api";
import type { PluginContentOption, LoadedPluginInstance } from "../types";
import { PluginContentChoice } from "./PluginContentChoice";
import { usePreviewLoader, type ContentPick } from "./pluginContent";

type Props = {
  instance: LoadedPluginInstance;
  disabled?: boolean;
  onClear?: () => void;
  onLoadingChange?: (loading: boolean) => void;
} & ({
  multiple?: false;
  initialReference?: string;
  selected?: Pick<ContentPick, "source" | "id">[];
  onPick: (pick: ContentPick) => void;
} | {
  multiple: true;
  onPick: (items: PluginContentOption[], reference: string) => void;
});

export function ContentFilePicker(props: Props) {
  const { instance, disabled = false, onClear, onLoadingChange } = props;
  const { t } = useTranslation();
  // A metadata suggestion is pinned to the selected catalog book. Editing its
  // reference would silently change the transaction group for unrelated content.
  const fixed = props.multiple ? undefined : props.initialReference;
  const [input, setInput] = useState("");
  const reference = fixed ?? input.trim();
  const [items, setItems] = useState<PluginContentOption[] | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const request = useRef<AbortController | null>(null);
  const preview = usePreviewLoader();
  useEffect(() => { onLoadingChange?.(loading); }, [loading, onLoadingChange]);
  useEffect(() => () => onLoadingChange?.(false), [onLoadingChange]);

  function clear() {
    request.current?.abort();
    setLoading(false); setItems(null); setError(null);
    onClear?.();
  }
  async function load() {
    clear();
    const controller = new AbortController();
    request.current = controller;
    setLoading(true);
    try {
      const params = new URLSearchParams({ q: reference });
      const options = await api<PluginContentOption[]>("/plugins/" + encodeURIComponent(instance.id) + "/content-options?" + params, { signal: controller.signal });
      if (!controller.signal.aborted) setItems([...new Map(options.map((option) => [option.id, option])).values()]);
    } catch (err) {
      if (!controller.signal.aborted) setError(err instanceof Error && err.message ? err.message : t("common.failed"));
    } finally {
      if (!controller.signal.aborted) setLoading(false);
    }
  }
  useEffect(() => {
    if (fixed) void load();
    return () => request.current?.abort();
    // Only a fixed book reference triggers an automatic request.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [instance.id, fixed]);

  const available = (items ?? []).filter((item) => item.available);
  return <div className="content-file-picker">
    {fixed !== undefined ? <p className="hint">{t("library.sourceContentHint")}</p> : <>
      <p className="hint">{instance.metadata.source_info.id_hint?.trim() || t("plugin.contentBookHint")}</p>
      <div className="row">
        <input aria-label={t("plugin.contentBookReference")} placeholder={t("plugin.contentBookReference")}
          value={input} disabled={disabled}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.nativeEvent.isComposing) {
              event.preventDefault();
              if (reference && !loading) void load();
            }
          }}
          onChange={(event) => { clear(); setInput(event.target.value); }} />
        <button type="button" disabled={disabled || loading || !reference} onClick={() => void load()}>{t("plugin.listContentFiles")}</button>
      </div>
    </>}
    {loading && <p role="status" className="hint">{t("common.loading")}</p>}
    {error && <div role="alert" className="error">
      {fixed === undefined && <p>{t("plugin.contentRequestFailed")}</p>}
      <p>{error}</p>
      <button type="button" disabled={disabled || loading} onClick={() => void load()}>{t("common.retry")}</button>
    </div>}
    {items?.length === 0 && <p className="hint">{t("plugin.noContentFiles")}</p>}
    {props.multiple && available.length > 0 && <button type="button" disabled={disabled}
      onClick={() => props.onPick(available, reference)}>{t("plugin.useContentFiles")}</button>}
    <ul className="source-results">
      {(items ?? []).map((item) => <li key={item.id} className="source-result">
        <div><span className="strong">{item.title}</span>
          {!item.available && <p className="hint">{t("plugin.contentFileUnavailable")}</p>}
        </div>
        {!props.multiple && (item.available
          ? <PluginContentChoice id={item.id} source={instance.id} title={item.title} disabled={disabled}
              selected={props.selected ?? []} onPick={props.onPick} load={preview} />
          : <button type="button" disabled>{t("plugin.chooseContentFile")}</button>)}
      </li>)}
    </ul>
  </div>;
}
