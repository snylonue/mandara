import { useTranslation } from "react-i18next";
import type { SeriesContentPlan, SeriesContentTarget } from "./SeriesContentMatch";

export function matchedEditions(plan: SeriesContentPlan, selected: string[]) {
  return plan.assignments.flatMap(({ targetId, content, label }) => content && selected.includes(targetId)
    ? [{ key: targetId, content, label }] : []);
}

export function VolumeSelector({ targets, selected, onChange, fileCounts }: {
  targets: SeriesContentTarget[];
  selected: string[];
  onChange: (ids: string[]) => void;
  fileCounts?: number[];
}) {
  const { t } = useTranslation();
  return (
    <div className="field">
      {!fileCounts && <>
        <h3>{t("library.seriesMemberSelection", { count: selected.length })}</h3>
        <p className="hint">{t("library.seriesMetadataOnlyHint")}</p>
      </>}
      {targets.length > 0 && <div className="row">
        {fileCounts && <button onClick={() => onChange(targets.filter((_, i) => !fileCounts[i]).map(({ id }) => id))}>
          {t("series.batchSelectMissing")}
        </button>}
        <button onClick={() => onChange(targets.map(({ id }) => id))}>{t("library.selectAllVolumes")}</button>
        <button onClick={() => onChange([])}>{t("library.clearVolumes")}</button>
      </div>}
      <ul className="source-results">
        {targets.map((target, index) => <li key={target.id} className="source-result">
          <label className="radio">
            <input type="checkbox" checked={selected.includes(target.id)}
              onChange={(e) => onChange(e.target.checked ? [...selected, target.id] : selected.filter((id) => id !== target.id))} />
            <span>{target.title}</span>
          </label>
          {fileCounts && <span className="hint">{t("series.batchExistingFiles", { count: fileCounts[index] })}</span>}
        </li>)}
      </ul>
    </div>
  );
}
