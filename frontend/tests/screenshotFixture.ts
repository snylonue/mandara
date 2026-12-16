import type { ScreenshotSnapshot } from "../src/screenshotSelection";

/** Select the single body child in a standalone export fixture. */
export function bodySnapshot(document: string, width: number, height = 600): ScreenshotSnapshot {
  return {
    document,
    viewport: { width, height },
    capture: {
      root: [],
      start: { path: [1], offset: 0 },
      end: { path: [1], offset: 1 },
      scroll: [],
      windowScroll: { x: 0, y: 0 },
    },
  };
}
