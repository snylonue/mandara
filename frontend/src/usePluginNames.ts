import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import type { PluginInstance } from "./types";

// Number duplicates in registration order, before filtering by capability.
// These labels are for display only and never become part of a request.
export function usePluginNames(instances: PluginInstance[]) {
  const { t } = useTranslation();
  return useMemo(() => {
    const counts = new Map<string, number>();
    for (const { name } of instances) counts.set(name, (counts.get(name) ?? 0) + 1);
    const seen = new Map<string, number>();
    const labels = new Map<string, string>();
    for (const { id, name } of instances) {
      const index = (seen.get(name) ?? 0) + 1;
      seen.set(name, index);
      labels.set(id, counts.get(name)! > 1 ? t("plugin.duplicateName", { name, index }) : name);
    }
    return labels;
  }, [instances, t]);
}
