import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import type { LoadedPluginInstance, PluginContentOption, PluginInstance } from "../types";
import { ContentFilePicker } from "./ContentFilePicker";
import { PluginContentChoice } from "./PluginContentChoice";
import { usePreviewLoader, type ContentSelection } from "./pluginContent";
import type { SourcePick } from "./SourceSearch";

export function isContentSource(instance: PluginInstance): instance is LoadedPluginInstance {
  return instance.enabled && instance.metadata.status === "loaded"
    && (instance.metadata.capabilities.includes("content") || instance.metadata.capabilities.includes("book-file"));
}

type SourceProps = { instances: PluginInstance[]; disabled: boolean };
type BookProps = SourceProps & ContentSelection & { suggestion?: SourcePick };

/** Suggestions only enumerate the selected book. All other picks are independent. */
export function PluginContentPicker({ suggestion, ...props }: BookProps) {
  if (!suggestion) return <PluginContentBrowser {...props} />;
  const { instance, item } = suggestion;
  if (item.kind !== "book" || !isContentSource(instance) || !instance.metadata.capabilities.includes("content-list")) return null;
  return <ContentFilePicker key={instance.id + ":" + item.id} instance={instance} initialReference={item.id}
    selected={props.selected} disabled={props.disabled} onPick={props.onPick} />;
}

type BrowserProps = SourceProps & ((ContentSelection & { series?: false }) | {
  series: true;
  onClear: () => void;
  onLoadingChange: (loading: boolean) => void;
  onPick: (source: string, items: Pick<PluginContentOption, "id" | "title">[], reference?: string) => void;
});

/** Series picks are *candidates*: the matcher previews them before submission. */
export function PluginContentBrowser(props: BrowserProps) {
  const { t } = useTranslation();
  const [source, setSource] = useState("");
  const [direct, setDirect] = useState(false);
  const [input, setInput] = useState("");
  const preview = usePreviewLoader();
  const sources = props.instances.filter(isContentSource);
  const instance = sources.find((item) => item.id === source);
  const canList = instance?.metadata.capabilities.includes("content-list");

  function reset() {
    setInput("");
    if (props.series) {
      props.onClear();
      props.onLoadingChange(false);
    }
  }
  function changeSource(value: string) {
    reset(); setSource(value); setDirect(false);
  }
  useEffect(() => {
    if (source && !instance) changeSource("");
  });

  function fields(instance: LoadedPluginInstance) {
    if (canList && !direct) {
      return props.series
        ? <ContentFilePicker key={source} instance={instance} disabled={props.disabled} multiple
            onClear={props.onClear} onLoadingChange={props.onLoadingChange}
            onPick={(items, reference) => props.onPick(source, items, reference)} />
        : <ContentFilePicker key={source} instance={instance} disabled={props.disabled}
            selected={props.selected} onPick={props.onPick} />;
    }
    const id = input.trim();
    if (props.series) return <div className="field">
      <label>{t("library.contentId")}
        <textarea disabled={props.disabled} value={input}
          onChange={(event) => { props.onClear(); setInput(event.target.value); }} />
      </label>
      <p className="hint">{t("plugin.directSeriesContentHint")}</p>
      <button type="button" disabled={props.disabled || !id} onClick={() => {
        const ids = input.split("\n").map((line) => line.trim()).filter(Boolean);
        props.onPick(source, ids.map((id) => ({ id, title: id })));
      }}>{t("library.useAsSeriesContentSource")}</button>
    </div>;
    return <div className="field">
      <label>{t("library.contentId")}
        <input disabled={props.disabled} value={input} onChange={(event) => setInput(event.target.value)}
          onKeyDown={(event) => { if (event.key === "Enter") event.preventDefault(); }} />
      </label>
      {id && <PluginContentChoice key={source + ":" + id} source={source} id={id} disabled={props.disabled}
        selected={props.selected} onPick={props.onPick} load={preview} />}
    </div>;
  }

  return <div className="source-search">
    <div className="row">
      <select aria-label={t("plugin.chooseSource")} disabled={props.disabled} value={source}
        onChange={(event) => changeSource(event.target.value)}>
        <option value="">{t("plugin.chooseSource")}</option>
        {sources.map((item) => <option key={item.id} value={item.id}>{item.name}</option>)}
      </select>
      {canList && <button type="button" className="btn link" disabled={props.disabled}
        onClick={() => { reset(); setDirect(!direct); }}>
        {t(direct ? "plugin.contentBookReference" : "plugin.directContent")}
      </button>}
    </div>
    {instance && fields(instance)}
  </div>;
}
