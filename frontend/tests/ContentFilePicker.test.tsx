import { beforeEach, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { api, ApiError } from "../src/api";
import { ContentFilePicker } from "../src/components/ContentFilePicker";
import { PluginContentPicker } from "../src/components/PluginContentPicker";
import { SeriesContentMatch } from "../src/components/SeriesContentMatch";
import type { PluginContentOption, LoadedPluginInstance } from "../src/types";

vi.mock("../src/api", async (original) => ({ ...await original<typeof import("../src/api")>(), api: vi.fn() }));
const source: LoadedPluginInstance = { id: "novelia", name: "Novelia", wasm_file: "novelia.wasm", enabled: true,
  metadata: { status: "loaded", name: "Novelia", capabilities: ["book-file", "content-list"],
    source_info: { kind: "", id_kind: "" } } };
const options: PluginContentOption[] = [
  { id: "wenku-volume:series:encoded-file", title: "第一卷 100%.epub", available: true },
  { id: "wenku-volume:series:other-file", title: "第二卷.txt", available: true },
  { id: "wenku-volume:series:untranslated", title: "第三卷.epub", available: false },
];
beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(api).mockImplementation(async (path) => {
    if (path.includes("/content-options?")) return options;
    if (path.includes("/content?")) {
      const id = new URLSearchParams(path.split("?")[1]).get("q");
      return { id: "canonical:" + id, mode: "file", chapter_count: 0 };
    }
    throw new Error("Unexpected API call: " + path);
  });
});

// A book-level reference lists uploads; the chosen row returns its provider ID rather than its label.
it("lists filenames without previewing anything until the user requests a specific option", async () => {
  const onPick = vi.fn();
  const user = userEvent.setup();
  render(<ContentFilePicker instance={source} onPick={onPick} />);
  await user.type(screen.getByLabelText("书籍 ID"), "https://n.novelia.cc/wenku/series");
  await user.click(screen.getByRole("button", { name: "列出文件" }));
  await screen.findByText(options[0].title);
  expect(screen.queryByText(options[0].id)).toBeNull();
  const rows = screen.getAllByRole("listitem");
  expect(rows).toHaveLength(3);
  expect((within(rows[2]).getByRole("button") as HTMLButtonElement).disabled).toBe(true);
  expect(api).toHaveBeenCalledOnce();
  await user.click(within(rows[1]).getByRole("button", { name: "查看内容信息" }));
  const choose = await within(rows[1]).findByRole("button", { name: "选择此文件" });
  expect(onPick).not.toHaveBeenCalled();
  await user.click(choose);
  expect(onPick).toHaveBeenCalledWith({ source: source.id, id: "canonical:" + options[1].id, title: options[1].title });
  expect(vi.mocked(api).mock.calls.map(([path]) => path)).toEqual([
    "/plugins/novelia/content-options?q=https%3A%2F%2Fn.novelia.cc%2Fwenku%2Fseries",
    "/plugins/novelia/content?q=" + encodeURIComponent(options[1].id),
  ]);
});

// Changing the query while a request is pending prevents the old file list from being selected.
it("ignores stale results after editing the book reference", async () => {
  let finish!: (value: PluginContentOption[]) => void;
  vi.mocked(api).mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  render(<ContentFilePicker instance={source} onPick={vi.fn()} />);
  const input = screen.getByLabelText("书籍 ID");
  fireEvent.change(input, { target: { value: "old" } });
  fireEvent.click(screen.getByRole("button", { name: "列出文件" }));
  fireEvent.change(input, { target: { value: "new" } });
  finish(options);
  await waitFor(() => expect(screen.queryByText(options[0].title)).toBeNull());
  expect((screen.getByRole("button", { name: "列出文件" }) as HTMLButtonElement).disabled).toBe(false);
});

// An empty result is not a transport error; only a failed lookup needs a retry path.
it("distinguishes an empty book from lookup failure and permits retry", async () => {
  vi.mocked(api).mockRejectedValueOnce(new ApiError(404, "missing")).mockResolvedValueOnce([]);
  const user = userEvent.setup();
  render(<ContentFilePicker instance={source} onPick={vi.fn()} />);
  await user.type(screen.getByLabelText("书籍 ID"), "series");
  await user.click(screen.getByRole("button", { name: "列出文件" }));
  await screen.findByRole("alert");
  await user.click(screen.getByRole("button", { name: "列出文件" }));
  await screen.findByText("这本书下还没有文件。");
  expect(screen.queryByRole("alert")).toBeNull();
});

// The content pane must ask for available files rather than treating a metadata hit as an edition.
it("uses content discovery instead of metadata lookup in the content pane", async () => {
  const user = userEvent.setup();
  const onPick = vi.fn();
  render(<PluginContentPicker instances={[source]} disabled={false} selected={[]} onPick={onPick} />);
  await user.selectOptions(screen.getByRole("combobox"), source.id);
  expect(api).not.toHaveBeenCalled();
  expect(screen.queryByLabelText("输入书籍 ID")).toBeNull();
  await user.type(screen.getByLabelText("书籍 ID"), "series");
  await user.click(screen.getByRole("button", { name: "列出文件" }));
  await screen.findByText(options[0].title);
  const row = within(screen.getAllByRole("listitem")[0]);
  await user.click(row.getByRole("button", { name: "查看内容信息" }));
  await user.click(await row.findByRole("button", { name: "选择此文件" }));
  expect(onPick).toHaveBeenCalledWith({ source: source.id, id: "canonical:" + options[0].id, title: options[0].title });
});

// Removing an in-flight provider must release the parent's busy state without awaiting the response.
it("clears its busy state when a pending source is unmounted", async () => {
  vi.mocked(api).mockReturnValue(new Promise(() => {}));
  const onLoadingChange = vi.fn();
  const view = render(<ContentFilePicker instance={source} initialReference="series" onPick={vi.fn()} onLoadingChange={onLoadingChange} />);
  await waitFor(() => expect(onLoadingChange).toHaveBeenLastCalledWith(true));
  view.unmount();
  expect(onLoadingChange).toHaveBeenLastCalledWith(false);
});

// Match by the displayed filenames while keeping provider identifiers out of the volume labels.
it("matches listed files to local volumes without exposing internal IDs", async () => {
  const onChange = vi.fn();
  const user = userEvent.setup();
  render(<SeriesContentMatch targets={[{ id: "local-1", title: "本地第一卷" }, { id: "local-2", title: "本地第二卷" }]}
    selectedIds={["local-1", "local-2"]} instances={[source]} disabled={false} completedIds={[]} failures={{}} onChange={onChange} />);
  await user.selectOptions(screen.getAllByRole("combobox")[0], source.id);
  await user.type(screen.getByLabelText("书籍 ID"), "series");
  await user.click(screen.getByRole("button", { name: "列出文件" }));
  await user.click(await screen.findByRole("button", { name: "使用这些文件并匹配卷册" }));
  await waitFor(() => expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ ready: true, assignments: [
    expect.objectContaining({ targetId: "local-1", content: { kind: "plugin", source: "novelia", id: "canonical:" + options[0].id } }),
    expect.objectContaining({ targetId: "local-2", content: { kind: "plugin", source: "novelia", id: "canonical:" + options[1].id } }),
  ] })));
  expect(screen.queryByText(options[0].id)).toBeNull();
  expect(screen.queryByText("内容 ID")).toBeNull();
});

it("skips unavailable volumes without shifting later matches or previewing skipped IDs", async () => {
  const user = userEvent.setup();
  const onChange = vi.fn();
  vi.mocked(api).mockResolvedValueOnce([{ ...options[0], available: false }, options[1]]);
  render(<SeriesContentMatch targets={[{ id: "one", title: "第一卷" }, { id: "two", title: "第二卷" }]}
    selectedIds={["one", "two"]} instances={[source]} disabled={false} completedIds={[]} failures={{}} onChange={onChange} />);
  await user.selectOptions(screen.getAllByRole("combobox")[0], source.id);
  await user.type(screen.getByLabelText("书籍 ID"), "series{Enter}");
  await user.click(await screen.findByRole("button", { name: "使用这些文件并匹配卷册" }));
  await waitFor(() => expect(onChange).toHaveBeenLastCalledWith({ ready: true, assignments: [
    expect.objectContaining({ targetId: "one", content: null }),
    expect.objectContaining({ targetId: "two", content: expect.objectContaining({ id: "canonical:" + options[1].id }) }),
  ] }));
  expect(api).toHaveBeenCalledTimes(2);
});

// For missing, forbidden and upstream failures, show the server message and repeat the original query.
it.each([404, 403, 502])("preserves API details for HTTP %s and retries the same reference", async (status) => {
  const message = "插件返回的具体错误";
  vi.mocked(api).mockRejectedValueOnce(new ApiError(status, message)).mockResolvedValueOnce(options);
  const user = userEvent.setup();
  render(<ContentFilePicker instance={source} multiple onPick={vi.fn()} />);
  await user.type(screen.getByLabelText("书籍 ID"), "series{Enter}");
  const alert = await screen.findByRole("alert");
  expect(within(alert).getByText(message)).toBeTruthy();
  await user.click(within(alert).getByRole("button", { name: "重试" }));
  await screen.findByText(options[0].title);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(vi.mocked(api).mock.calls.map(([path]) => path)).toEqual([
    "/plugins/novelia/content-options?q=series", "/plugins/novelia/content-options?q=series",
  ]);
});

// Only the selected provider can advertise special link formats beyond a plain book identifier.
it("uses provider hints without promising universal link or web-ID support", () => {
  const view = render(<ContentFilePicker instance={source} onPick={vi.fn()} />);
  expect(screen.queryByText(/web:来源:书号/)).toBeNull();
  const hint = "此来源支持书籍 ID 和本站书籍链接";
  view.rerender(<ContentFilePicker instance={{ ...source, metadata: { ...source.metadata, source_info: { kind: "manual-id", id_kind: "", id_hint: hint } } }} onPick={vi.fn()} />);
  expect(screen.getByText(hint)).toBeTruthy();
});
