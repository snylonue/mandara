// Match independent content candidates to explicitly selected metadata members.
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { EditionSource } from "../acquisition";
import type { BookMeta, PluginContentOption, PluginContentPreview, PluginInstance } from "../types";
import { PluginContentBrowser } from "./PluginContentPicker";
import { usePreviewLoader } from "./pluginContent";

export type SeriesContentTarget = Pick<BookMeta, "id" | "title">;

export type SeriesContentAssignment = {
  targetId: string;
  content: EditionSource | null;
  label: string;
};
export type SeriesContentPlan = { ready: boolean; assignments: SeriesContentAssignment[] };
type Candidate = {
  key: string;
  position: number;
  title: string;
  file?: File;
  source?: string;
  candidateId: string;
  contentOption?: boolean;
  revision?: number;
  preview: PluginContentPreview | null;
  loading: boolean;
  error: string | null;
};

/** Confirm declarations only; never acquire content while adjusting the draft. */
function CandidatePreview({ candidate, disabled, patch, load }: {
  candidate: Candidate;
  disabled: boolean;
  patch: (key: string, value: Partial<Candidate>, expected?: Candidate) => void;
  load: ReturnType<typeof usePreviewLoader>;
}) {
  const { t } = useTranslation();
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    const id = candidate.contentOption ? candidate.candidateId : candidate.candidateId.trim();
    patch(candidate.key, { preview: null, loading: Boolean(id), error: null }, candidate);
    if (!id) return () => controller.abort();
    const timer = window.setTimeout(() => {
      load(candidate.source!, id, controller.signal)
        .then((preview) => { if (!controller.signal.aborted) patch(candidate.key, { preview, loading: false }, candidate); })
        .catch((error) => {
          if (!controller.signal.aborted) patch(candidate.key, {
            loading: false,
            error: error instanceof Error && error.message ? error.message : t("common.failed"),
          }, candidate);
        });
    }, candidate.contentOption ? 0 : 250);
    return () => { window.clearTimeout(timer); controller.abort(); };
  }, [candidate.key, candidate.source, candidate.candidateId, candidate.contentOption, candidate.revision, retry, patch, load, t]);
  return (
    <li className="series-match-row">
      <span className="strong">{candidate.title}</span>
      {!candidate.contentOption && <label className="field">
        <span>{t("library.contentId")}</span>
        <input aria-label={t("library.seriesContentIdFor", { title: candidate.title })} disabled={disabled} value={candidate.candidateId}
          onChange={(event) => patch(candidate.key, { candidateId: event.target.value, preview: null, loading: true, error: null })} />
      </label>}
      <div role="status" className="hint">
        {candidate.loading ? t("library.checkingSourceContent") : candidate.error
          ?? (candidate.preview ? candidate.preview.mode === "file" ? t("library.sourceContentFile")
            : t("library.sourceContentChapters", { count: candidate.preview.chapter_count }) : t("library.seriesUnconfirmedContent"))}
      </div>
      {candidate.error && <button type="button" className="btn link" disabled={disabled} onClick={() => setRetry((value) => value + 1)}>{t("library.retryContent")}</button>}
    </li>
  );
}

export function SeriesContentMatch({ targets, selectedIds, instances, disabled, completedIds, failures, onChange, heading, skipLabel }: {
  targets: SeriesContentTarget[];
  heading?: string;
  skipLabel?: string;
  selectedIds: string[];
  instances: PluginInstance[];
  disabled: boolean;
  completedIds: string[];
  failures: Record<string, string>;
  onChange: (plan: SeriesContentPlan) => void;
}) {
  const { t } = useTranslation();
  const [mode, setMode] = useState<"plugin" | "file">("plugin");
  const [candidates, setCandidates] = useState<Candidate[]>([]);
  const [matches, setMatches] = useState<Record<string, string>>({});
  const [labels, setLabels] = useState<Record<string, string>>({});
  const [contentTitle, setContentTitle] = useState("");
  const nextFile = useRef(0);
  const nextPick = useRef(0);
  const [sourceLoading, setSourceLoading] = useState(false);
  const load = usePreviewLoader();
  const patch = useCallback((key: string, value: Partial<Candidate>, expected?: Candidate) => {
    setCandidates((prev) => prev.map((candidate) => candidate.key === key
      && (!expected || (candidate.candidateId === expected.candidateId && candidate.revision === expected.revision))
      ? { ...candidate, ...value } : candidate));
  }, []);
  function matchInOrder(items: Candidate[]) {
    // Unavailable volumes leave holes; later candidates must not shift up.
    const byPosition = new Map(items.map((item) => [item.position, item.key]));
    return Object.fromEntries(targets.map((book, index) => [book.id, byPosition.get(index) ?? ""]));
  }
  function chooseCandidates(items: Candidate[], title: string) {
    setCandidates(items);
    setMatches(matchInOrder(items));
    setContentTitle(title);
  }
  function clear() { chooseCandidates([], ""); }
  function choosePlugin(source: string, options: PluginContentOption[], reference?: string) {
    const revision = ++nextPick.current;
    const items = options.flatMap(({ id, title, available }, position) => available ? [{
      key: reference === undefined ? "direct:" + position : source + ":" + id,
      position, title, source, candidateId: id, contentOption: reference !== undefined,
      revision, preview: null, loading: true, error: null,
    }] : []);
    chooseCandidates(items, reference ?? "");
  }
  function changeMatch(targetId: string, key: string) {
    setMatches((prev) => {
      const next = { ...prev, [targetId]: key };
      // Swap instead of silently binding the same candidate to two selected volumes.
      const other = key && selectedIds.find((id) => id !== targetId && prev[id] === key);
      if (other) next[other] = prev[targetId] ?? "";
      return next;
    });
  }
  const selected = targets.filter((book) => selectedIds.includes(book.id));
  const signatures = new Set<string>();
  let ready = !sourceLoading;
  let duplicate = false;
  const assignments = selected.map((book): SeriesContentAssignment => {
    const candidate = candidates.find((item) => item.key === matches[book.id]);
    let content: SeriesContentAssignment["content"] = null;
    if (candidate) {
      if (candidate.file) content = { kind: "file", file: candidate.file };
      else if (candidate.preview && !candidate.loading && !candidate.error) content = { kind: "plugin", source: candidate.source!, id: candidate.preview.id };
      else ready = false;
      const signature = candidate.file ? candidate.key : candidate.source + ":" + candidate.preview?.id;
      if (content && signatures.has(signature)) { duplicate = true; ready = false; }
      if (content) signatures.add(signature);
    }
    return { targetId: book.id, content, label: labels[book.id] ?? "" };
  });
  // The parent owns submission; report the draft only when its inputs change.
  useLayoutEffect(() => {
    onChange({ ready, assignments });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [candidates, matches, labels, targets, selectedIds, sourceLoading, onChange]);
  return (
    <section className="modal-section">
      <h3>{heading ?? t("library.sectionSeriesContent")}</h3>
      <p className="hint">{t("library.seriesContentMatchHint")}</p>
      <fieldset className="add-form" disabled={disabled}>
        <div className="row">
          <label className="radio"><input type="radio" checked={mode === "plugin"} onChange={() => { setMode("plugin"); setSourceLoading(false); clear(); }} />{t("library.tabPlugin")}</label>
          <label className="radio"><input type="radio" checked={mode === "file"} onChange={() => { setMode("file"); setSourceLoading(false); clear(); }} />{t("library.tabUpload")}</label>
        </div>
        {mode === "plugin" ? <PluginContentBrowser series
          instances={instances} disabled={disabled} onLoadingChange={setSourceLoading}
          onPick={choosePlugin} onClear={clear}
        /> : <label className="file-picker">
          <span>{t("library.pickFile")}</span>
          <input type="file" accept=".epub,.txt,.text" multiple hidden aria-label={t("library.seriesContentFiles")}
            onChange={(event) => {
              const items = Array.from(event.target.files ?? []).map((file, position) => ({ position, key: "file:" + nextFile.current++, title: file.name,
                file, candidateId: "", preview: null, loading: false, error: null }));
              chooseCandidates(items, ""); event.target.value = "";
            }} />
        </label>}
        {contentTitle && <p className="strong">{t("library.seriesContentSelected", { title: contentTitle })}</p>}
        {contentTitle && candidates.length === 0 && <p className="hint">{t("library.seriesContentEmpty")}</p>}
        {candidates.length > 0 && <>
          <div className="row">
            <button type="button" onClick={() => setMatches(matchInOrder(candidates))}>{t("library.seriesMatchByOrder")}</button>
            <button type="button" className="btn link" onClick={clear}>{t("library.seriesClearContent")}</button>
          </div>
          {candidates.length !== targets.length && <p className="hint">{t("library.seriesContentCountMismatch", { metadata: targets.length, content: candidates.length })}</p>}
          <details className="additional-content">
            <summary>{t(candidates[0].file || candidates[0].contentOption
              ? "library.seriesListedCandidates" : "library.seriesContentCandidates", { count: candidates.length })}</summary>
            <ul className="source-results">
              {candidates.map((candidate) => candidate.file ? <li key={candidate.key} className="series-match-row">{candidate.title}</li>
                : <CandidatePreview key={candidate.key} candidate={candidate} disabled={disabled} patch={patch} load={load} />)}
            </ul>
          </details>
        </>}
        {selected.length > 0 && <ul className="source-results series-content-matches">
          {selected.map((book) => {
            const candidate = candidates.find((item) => item.key === matches[book.id]);
            return <li key={book.id} className="series-match-row">
              <label className="field">
                <span className="strong">{book.title}</span><span className="hint">{book.id}</span>
                <select aria-label={t("library.seriesMatchFor", { title: book.title })} value={matches[book.id] ?? ""} onChange={(event) => changeMatch(book.id, event.target.value)}>
                  <option value="">{skipLabel ?? t("library.seriesNoContent")}</option>
                  {candidates.map((item) => <option key={item.key} value={item.key}>{item.position + 1}. {item.title}</option>)}
                </select>
              </label>
              {candidate && <>
                <div className="hint">{candidate.file ? candidate.file.name : candidate.contentOption ? candidate.title : candidate.preview?.id ?? candidate.candidateId}</div>
                {!candidate.file && !candidate.preview && <p className="hint">{candidate.error ?? t(candidate.loading ? "library.checkingSourceContent" : "library.seriesUnconfirmedContent")}</p>}
                <div className="row item-settings">
                  <input aria-label={t("library.seriesLabelFor", { title: book.title })} placeholder={t("library.labelPlaceholder")} value={labels[book.id] ?? ""}
                    onChange={(event) => setLabels((prev) => ({ ...prev, [book.id]: event.target.value }))} />
                </div>
              </>}
              {completedIds.includes(book.id) && <p role="status" className="hint">{t("library.seriesContentDone")}</p>}
              {failures[book.id] && <p className="error">{failures[book.id]}</p>}
            </li>;
          })}
        </ul>}
        {duplicate && <p className="error">{t("library.seriesDuplicateContent")}</p>}
      </fieldset>
    </section>
  );
}
