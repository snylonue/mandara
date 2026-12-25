// Browse catalog metadata. Content discovery is independent of this picker.
//
// Interaction abstraction: a source is presented according to its
// *interaction kind* (`sourceInteraction`, derived from the plugin's
// `source-info` declaration and its capabilities). Kinds:
//   - "search"    — the catalog is browsed with a query box
//     (`search-books`, paginated results + pick buttons);
//   - "manual-id" — no search (wenku8-style login-walled sources); users
//     enter a book id directly (`lookup`), with a per-source hint from
//     `source_info.id_hint`;
// The declared kind wins only when it matches this frontend's
// capabilities-derived reality; unsupported future kinds degrade to the
// capability default, so one new plugin cannot break the picker.

import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { api } from "../api";
import type { LoadedPluginInstance, PluginInstance, PluginSearchItem, PluginSearchResponse, PluginSeriesLookupResponse } from "../types";

export const SEARCH_PAGE_SIZE = 10;

export type SeriesSourcePick = {
  instance: LoadedPluginInstance;
  item: PluginSeriesLookupResponse["series"];
  books: PluginSeriesLookupResponse["books"];
};

export type SourcePick = {
  instance: LoadedPluginInstance;
  item: PluginSearchItem;
};

/**
 * The acquisition affordances of a source. Search and manual-id entry
 * are independent: a source with both `search` and `lookup` capabilities
 * offers ID entry first and search as an explicit alternative,
 * while a `lookup`-only source shows just the manual entry
 * (wenku8-style).
 */
export type SourceInteraction = {
  /** The primary interaction (kept for callers that render one mode). */
  kind: "search" | "manual-id" | "none";
  /** The catalog is browsable with a query box (`search` capability). */
  canSearch: boolean;
  /** A book id can be entered directly (`lookup` capability). */
  canManualId: boolean;
};

/**
 * Resolve a source's acquisition affordances. The plugin's `source-info`
 * declaration wins when it matches what this frontend can actually do
 * with the source's capabilities; otherwise the affordances are derived
 * from capabilities (so a stale/unknown declared kind degrades
 * gracefully). Search and manual-id are independent booleans.
 */
export function sourceInteraction(inst: LoadedPluginInstance): SourceInteraction {
  const { capabilities, source_info } = inst.metadata;
  const declared = source_info.kind;
  const canSearch = capabilities.includes("search");
  const canManualId = capabilities.includes("lookup");
  if (declared === "manual-id") {
    return {
      kind: canManualId ? "manual-id" : canSearch ? "search" : "none",
      canSearch,
      canManualId,
    };
  }
  if (canSearch) {
    return { kind: "search", canSearch, canManualId };
  }
  if (canManualId) {
    return { kind: "manual-id", canSearch, canManualId };
  }
  return { kind: "none", canSearch, canManualId };
}

/** The search-box placeholder of a source (its declared hint, else the
 * locale fallback). */
export function searchPlaceholder(inst: LoadedPluginInstance, fallback: string): string {
  return inst.metadata.source_info.search_hint?.trim() || fallback;
}

/** The manual-id entry hint of a source (its declared hint, else the
 * locale fallback). */
export function idHint(inst: LoadedPluginInstance, fallback: string): string {
  return inst.metadata.source_info.id_hint?.trim() || fallback;
}

/** Fetch one search page of an instance's catalog. */
export async function searchSource(
  instanceId: string,
  q: string,
  offset: number,
  signal?: AbortSignal,
): Promise<PluginSearchResponse> {
  const params = new URLSearchParams({
    q,
    offset: String(offset),
    limit: String(SEARCH_PAGE_SIZE),
  });
  return api<PluginSearchResponse>(`/plugins/${instanceId}/search?${params}`, { signal });
}

type SourceSearchProps = {
  instances: PluginInstance[];
  filter: (i: LoadedPluginInstance) => boolean;
  pickLabel?: (item: PluginSearchItem) => string;
  disabled?: boolean;
} & ({
  target?: "book";
  onPick: (pick: SourcePick) => void;
  onClear?: () => void;
} | {
  target: "series";
  onPick: (pick: SeriesSourcePick) => void;
  onClear: () => void;
});

export function SourceSearchPane(props: SourceSearchProps) {
  const { instances, filter, pickLabel } = props;
  const { t } = useTranslation();
  const options = instances
    .filter((instance): instance is LoadedPluginInstance => instance.metadata.status === "loaded")
    .filter(filter);
  const [sel, setSel] = useState("");
  const [q, setQ] = useState("");
  const [result, setResult] = useState<PluginSearchResponse | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [manual, setManual] = useState("");
  const [searchMode, setSearchMode] = useState(false);
  const [nextOffset, setNextOffset] = useState(0);
  const request = useRef<AbortController | null>(null);
  function beginRequest() {
    request.current?.abort();
    request.current = new AbortController();
    return request.current.signal;
  }
  useEffect(() => () => request.current?.abort(), []);

  const selected = options.find((i) => i.id === sel);
  const interaction = selected ? sourceInteraction(selected) : null;
  // ID lookup is primary; search is an explicit alternative when supported.
  const canSearch = interaction?.canSearch ?? false;
  const canManualId = interaction?.canManualId ?? false;
  const showSearch = canSearch && (searchMode || !canManualId);
  const showManualId = canManualId && !showSearch;

  // Keep the selection valid when the instance list changes (e.g. after
  // registration in the admin page).
  useEffect(() => {
    if (sel && !options.some((i) => i.id === sel)) setSel("");
  }, [options, sel]);

  async function load(instanceId: string, query: string, offset: number) {
    const signal = beginRequest();
    setLoading(true);
    setError(null);
    try {
      const r = await searchSource(instanceId, query, offset, signal);
      if (!signal.aborted) { setResult(r); setNextOffset(offset + r.items.length); }
    } catch (e) {
      if (signal.aborted) return;
      setError(e instanceof Error ? e.message : t("common.failed"));
      setResult(null);
    } finally {
      if (!signal.aborted) setLoading(false);
    }
  }

  // Re-search when the instance or the query changes. Only searchable
  // sources are searched; others pick books by id. A query change also
  // clears the stale result page (old pagination does not survive a new
  // search term).
  useEffect(() => {
    request.current?.abort();
    props.onClear?.();
    setNextOffset(0);
    if (!sel || !showSearch || !q.trim()) {
      setLoading(false);
      setResult(null);
      setError(null);
      return;
    }
    setResult(null); // drop the previous page while the new search loads
    setLoading(true);
    const timer = window.setTimeout(() => void load(sel, q.trim(), 0), 300);
    return () => window.clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sel, q, showSearch, props.target]);

  const total = result?.total ?? 0;
  const items = (result?.items ?? []).filter((item) => props.target !== "series" || item.kind === "series");

  async function lookup(key: string) {
    if (!selected || props.disabled) return;
    const signal = beginRequest();
    props.onClear?.();
    setLoading(true);
    setError(null);
    try {
      const params = new URLSearchParams({ q: key });
      if (props.target === "series") {
        const r = await api<PluginSeriesLookupResponse>(`/plugins/${selected.id}/series?${params}`, { signal });
        if (!signal.aborted) {
          setResult({ total: 1, items: [r.series] });
          setNextOffset(1);
          props.onPick({ instance: selected, item: r.series, books: r.books });
        }
      } else {
        const r = await api<PluginSearchResponse>(`/plugins/${selected.id}/lookup?${params}`, { signal });
        if (!signal.aborted) { setResult(r); setNextOffset(r.total); }
      }
    } catch (e) {
      if (!signal.aborted) {
        setResult(null);
        setError(e instanceof Error ? e.message : t("common.failed"));
      }
    } finally {
      if (!signal.aborted) setLoading(false);
    }
  }

  function pick(item: PluginSearchItem) {
    if (!selected || props.disabled) return;
    if (item.kind === "series") void lookup(item.id);
    else if (props.target !== "series") props.onPick({ instance: selected, item });
  }

  return (
    <div className="source-search">
      <div className="row">
        <select aria-label={t("plugin.chooseSource")} disabled={props.disabled} value={sel} onChange={(e) => {
          request.current?.abort(); setSel(e.target.value); setManual(""); setQ(""); setSearchMode(false);
        }}>
          <option value="">{t("plugin.chooseSource")}</option>
          {options.map((i) => (
            <option key={i.id} value={i.id}>
              {i.name}
            </option>
          ))}
        </select>
      </div>
      {canSearch && canManualId && <div className="row" role="group" aria-label={t("plugin.lookupMethod")}>
        <button type="button" disabled={props.disabled} aria-pressed={!showSearch} onClick={() => setSearchMode(false)}>{t("plugin.byId")}</button>
        <button type="button" className="btn link" disabled={props.disabled} aria-pressed={showSearch} onClick={() => setSearchMode(true)}>{t("plugin.bySearch")}</button>
      </div>}
      {showSearch && selected && <label className="field">
        <span>{t("plugin.bySearch")}</span>
        <input className="search" disabled={props.disabled}
          placeholder={props.target === "series" ? t("plugin.seriesSearchPlaceholder") : searchPlaceholder(selected, t("plugin.searchPlaceholder"))}
          value={q} onChange={(e) => setQ(e.target.value)} />
      </label>}

      {error && <div role="alert" className="error">{error}</div>}
      {loading && <p className="hint">{t("common.loading")}</p>}
      {!loading && !error && sel && result && items.length === 0 && (
        <p className="hint">{t(props.target === "series" ? "plugin.noSeriesResults" : "plugin.noResults")}</p>
      )}
      {showManualId && sel && selected && (
        <div className="field">
          <p className="hint">{props.target === "series" ? t("plugin.manualSeriesIdAlso") : idHint(selected, t("plugin.manualIdAlso"))}</p>
          <div className="row">
            <input
              disabled={props.disabled}
              onKeyDown={(event) => { if (event.key === "Enter" && !event.nativeEvent.isComposing && manual.trim() && !loading) { event.preventDefault(); void lookup(manual.trim()); } }}
              placeholder={props.target === "series" ? t("plugin.seriesIdPlaceholder") : idHint(selected, t("plugin.manualIdPlaceholder"))}
              value={manual}
              onChange={(e) => {
                setManual(e.target.value); setError(null);
                request.current?.abort(); props.onClear?.(); setResult(null); setLoading(false);
              }}
              aria-label={t(props.target === "series" ? "plugin.seriesIdPlaceholder" : "plugin.manualIdPlaceholder")}
            />
            <button type="button"
                disabled={props.disabled || loading || !manual.trim()}
                onClick={() => void lookup(manual.trim())}
              >
                {t("plugin.useManualId")}
              </button>
          </div>
        </div>
      )}
      {!loading && !error && interaction?.kind === "none" && sel && (
        <p className="hint">{t("plugin.sourcePickerUnavailable")}</p>
      )}
      <ul className="source-results">
        {items.map((item) => (
          <li key={item.id} className="source-result">
            <div>
              <span className="strong">{item.title}</span>
              <span className="tag">{item.id}</span>
              {item.book_id && <span className="tag">{t("plugin.inLibrary")}</span>}
              <div className="hint">
                {item.authors.join(" / ") || t("common.anonymous")}
              </div>
              {item.description && <details className="source-description"><summary>{t("plugin.viewDescription")}</summary><p className="hint">{item.description}</p></details>}
            </div>
            <button type="button"
              className="btn link"
              disabled={props.disabled || loading}
              onClick={() => pick(item)}
            >
              {item.kind === "series" && props.target !== "series" ? t("plugin.browseSeries") : pickLabel?.(item) ?? t("plugin.addToShelf")}
            </button>
          </li>
        ))}
      </ul>
      {!loading && total > nextOffset && (
        <div className="row">
          <button type="button"
            className="btn link"
            disabled={props.disabled || sel === "" || loading}
            onClick={() => void load(sel, q, nextOffset)}
          >
            {t("plugin.more", { total: String(total - nextOffset) })}
          </button>
        </div>
      )}
    </div>
  );
}

/** Load the plugin instance list once (shared by pickers). */
export function usePluginInstances() {
  const [instances, setInstances] = useState<PluginInstance[]>([]);
  useEffect(() => {
    api<PluginInstance[]>("/plugins")
      .then(setInstances)
      .catch(() => setInstances([]));
  }, []);
  return instances;
}
