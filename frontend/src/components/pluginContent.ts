import { useCallback, useRef } from "react";
import { api } from "../api";
import type { PluginContentPreview } from "../types";

export type ContentPick = { source: string; id: string; title: string };
export type ContentSelection = {
  selected: Pick<ContentPick, "source" | "id">[];
  onPick: (pick: ContentPick) => void;
};

/** Bound concurrent plugin calls and drop queued work after the draft changes. */
export function usePreviewLoader() {
  const lanes = useRef<Promise<void>[]>(Array.from({ length: 4 }, () => Promise.resolve()));
  const next = useRef(0);
  return useCallback((source: string, id: string, signal: AbortSignal) => {
    const lane = next.current++ % lanes.current.length;
    const request = lanes.current[lane].then(() => {
      signal.throwIfAborted();
      const params = new URLSearchParams({ q: id });
      return api<PluginContentPreview>("/plugins/" + encodeURIComponent(source) + "/content?" + params, { signal });
    });
    lanes.current[lane] = request.then(() => undefined, () => undefined);
    return request;
  }, []);
}
