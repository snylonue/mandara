import test from "node:test";
import assert from "node:assert/strict";
import { parseThreadStat, diffThreadSnapshots, partitionCpuIntervals, normalizeTraceEvents, measurementKey } from "./paint-metrics.mjs";
const event = (name, tts, tdur, ts = tts, dur = tdur) => ({ ph: "X", pid: 1, tid: 2, name, tts, tdur, ts, dur });

// Single-segment runs must remain comparable with previously recorded idle measurements.
test("ordinary measurement keys retain the existing grouping", () => {
  assert.equal(measurementKey({ version: "after", format: "txt", variant: "default", scenario: "idle", idleSegment: 1 }, { idleSegments: 1 }), "after/txt/default/idle");
});

// Include the segment number when one idle run yields multiple independent samples.
test("segmented idle keys do not mix warm-up tails with steady intervals", () => {
  const row = { version: "after", format: "epub", variant: "default", scenario: "idle", idleSegment: 3 };
  assert.equal(measurementKey(row, { idleSegments: 4 }), "after/epub/default/idle/segment-3");
});

// Parentheses inside a task name must not shift the user, system or start-time fields.
test("Linux task stat handles spaces and parentheses in task names", () => {
  const fields = Array(20).fill("0"); fields[0] = "R"; fields[11] = "120"; fields[12] = "30"; fields[19] = "500";
  assert.deepEqual(parseThreadStat("42 (worker (odd) name) " + fields.join(" ")), { tid: 42, name: "worker (odd) name", ticks: 150, startTicks: 500 });
});

// At 250 Hz, three ticks cost 12 ms even when the main thread uses the generic process name.
test("task counters use the measured clock rate for either renderer name", () => {
  for (const name of ["CrRendererMain", "chromium"]) {
    const row = { pid: 1, tid: 1, type: "renderer", name, startTicks: 50, ticks: 20 };
    const before = { bootTicks: 100, rows: [row], errors: [], readMs: 1 };
    const result = diffThreadSnapshots(before, { ...before, rows: [{ ...row, ticks: 23 }] }, 250);
    assert.equal(result.totalCpuMs, 12);
    assert.equal(result.groups["renderer-main"], 12);
    assert.equal(result.valid, true);
  }
});

// A missing final counter cannot be interpreted as a thread that consumed no CPU.
test("exited threads make the OS CPU budget incomplete", () => {
  const before = { bootTicks: 100, rows: [{ pid: 1, tid: 2, startTicks: 50, ticks: 10 }], errors: [], readMs: 1 };
  assert.equal(diffThreadSnapshots(before, { ...before, rows: [] }, 100).valid, false);
});

// Subtract child style work from the parent script budget while preserving total thread time.
test("nested trace scopes are not double-counted", () => {
  const result = partitionCpuIntervals([event("FunctionCall", 100, 80, 0, 200), event("UpdateLayoutTree", 120, 20, 30, 40)]);
  assert.equal(result.coveredCpuMs, 0.08);
  assert.equal(result.threads[0].stages.javascript, 0.06);
  assert.equal(result.threads[0].stages.style, 0.02);
});

// Repeated paint events contribute only the part of their interval not already accounted for.
test("partially overlapping or identical scopes still partition the CPU union", () => {
  const result = partitionCpuIntervals([event("Paint", 0, 10, 0, 15), event("Paint", 5, 10, 8, 15), event("Paint", 5, 10, 8, 15)]);
  assert.equal(result.coveredCpuMs, 0.015);
  assert.equal(result.threads[0].stages["paint-recording"], 0.015);
});

// A long event with no thread clock must be counted as missing, not charged as CPU usage.
test("wall time is never substituted for missing thread CPU", () => {
  const noCpu = { ph: "X", name: "Paint", pid: 1, tid: 2, ts: 0, dur: 5000000 };
  const result = partitionCpuIntervals([noCpu, event("Paint", 10, 10, 1, 10)]);
  assert.equal(result.coveredCpuMs, 0.01); assert.equal(result.missingCpuEvents, 1);
});

// Simultaneous work on different threads contributes to both budgets even at identical timestamps.
test("CPU clocks of different threads are independent", () => {
  const result = partitionCpuIntervals([event("Paint", 0, 10), { ...event("Paint", 0, 10), tid: 3 }]);
  assert.equal(result.coveredCpuMs, 0.02);
});

// Pair begin and end records using separate wall and thread clocks, retaining final raster counters.
test("synchronous begin/end scopes preserve CPU clocks and end arguments", () => {
  const result = normalizeTraceEvents([{ ph: "B", name: "Paint", pid: 1, tid: 2, ts: 10, tts: 5, args: { total_op_count: 4 } }, { ph: "E", pid: 1, tid: 2, ts: 30, tts: 15, args: { rastered_op_count: 2 } }]);
  assert.equal(result.unpaired, 0); assert.equal(result.events[0].tdur, 10); assert.equal(result.events[0].dur, 20);
  assert.equal(result.events[0].args.rastered_op_count, 2);
  assert.equal(partitionCpuIntervals(result.events).coveredCpuMs, 0.01);
});

// An unmatched end followed by an open begin represents two gaps, not a completed scope.
test("unpaired synchronous events are reported", () => {
  const result = normalizeTraceEvents([{ ph: "E", pid: 1, tid: 2, ts: 10 }, { ph: "B", pid: 1, tid: 2, ts: 20 }]);
  assert.equal(result.unpaired, 2);
});

// A changed start tick identifies a new task even if the numeric thread ID is unchanged.
test("reused task ids invalidate counters even when the replacement is new", () => {
  const row = { pid: 1, tid: 2, type: "renderer", name: "worker", startTicks: 50, ticks: 20 };
  const before = { bootTicks: 100, rows: [row], errors: [], readMs: 1 };
  assert.equal(diffThreadSnapshots(before, { ...before, rows: [{ ...row, ticks: 3, startTicks: 101 }] }, 100).valid, false);
});

// Report straddling work as an upper bound and charge only fully contained scopes to the sample.
test("boundary-crossing scopes are flagged instead of proportionally inventing CPU", () => {
  const result = partitionCpuIntervals([event("Paint", 0, 10, 0, 20), event("Paint", 20, 5, 6, 5)], { start: 5, end: 15 });
  assert.equal(result.coveredCpuMs, 0.005); assert.equal(result.boundaryCpuUpperMs, 0.01);
});
