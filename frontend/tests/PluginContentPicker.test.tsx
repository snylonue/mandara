import { beforeEach, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { api, ApiError } from "../src/api";
import { PluginContentPicker } from "../src/components/PluginContentPicker";
import { SeriesContentMatch } from "../src/components/SeriesContentMatch";
import type { LoadedPluginInstance } from "../src/types";

vi.mock("../src/api", async (original) => ({ ...await original<typeof import("../src/api")>(), api: vi.fn() }));
const direct: LoadedPluginInstance = { id: "direct", name: "仅正文", wasm_file: "test.wasm", enabled: true,
  metadata: { status: "loaded", name: "正文", capabilities: ["content"], source_info: { kind: "", id_kind: "" } } };
const listing: LoadedPluginInstance = { ...direct, id: "listing", name: "书目及正文",
  metadata: { ...direct.metadata, capabilities: ["lookup", "book-file", "content-list"] } };
const item = { kind: "book" as const, id: "book/甲", title: "书名", authors: [], book_id: null };
const option = { id: "content & 1", title: "正文.epub", available: true };
const preview = { id: "canonical", mode: "file", chapter_count: 0 };
const onPick = vi.fn();
const props = { instances: [listing, direct], disabled: false, selected: [], onPick };
const suggestion = { instance: listing, item };
const paths = () => vi.mocked(api).mock.calls.map(([path]) => path);
beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(api).mockImplementation(async (path) => {
    if (path.includes("/content-options?")) return [option];
    if (path.includes("/content?")) return preview;
    throw new Error("Unexpected API call: " + path);
  });
});

it("never probes a catalog ID or treats a series list as book suggestions", () => {
  const instance: LoadedPluginInstance = { ...direct, metadata: { ...direct.metadata, capabilities: ["lookup", "content"] } };
  const view = render(<PluginContentPicker {...props} suggestion={{ instance, item }} />);
  view.rerender(<PluginContentPicker {...props} suggestion={{ instance: listing, item: { ...item, kind: "series" } }} />);
  expect(api).not.toHaveBeenCalled();
  expect(view.container.childElementCount).toBe(0);
});

it("pins suggestions to a catalog book and checks aliases against canonical provider-scoped selections", async () => {
  const view = render(<PluginContentPicker {...props} suggestion={suggestion} selected={[{ source: direct.id, id: preview.id }]} />);
  fireEvent.click(await screen.findByRole("button", { name: "查看内容信息" }));
  const button = await screen.findByRole("button", { name: "选择此文件" });
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(paths()).toEqual(["/plugins/listing/content-options?q=book%2F%E7%94%B2", "/plugins/listing/content?q=content+%26+1"]);
  expect(onPick).not.toHaveBeenCalled();
  fireEvent.click(button);
  expect(onPick).toHaveBeenCalledWith({ source: listing.id, id: preview.id, title: option.title });
  view.rerender(<PluginContentPicker {...props} suggestion={suggestion} selected={[{ source: listing.id, id: preview.id }]} />);
  expect((screen.getByRole("button", { name: "已选择此内容" }) as HTMLButtonElement).disabled).toBe(true);
  expect(api).toHaveBeenCalledTimes(2);
});

it("retries failed suggestion discovery without falling back to the book ID", async () => {
  vi.mocked(api).mockRejectedValueOnce(new ApiError(502, "来源暂时不可用")).mockResolvedValueOnce([]);
  render(<PluginContentPicker {...props} suggestion={suggestion} />);
  await screen.findByText("来源暂时不可用");
  fireEvent.click(screen.getByRole("button", { name: "重试" }));
  await screen.findByText("这本书下还没有文件。");
  expect(paths()).toEqual(Array(2).fill("/plugins/listing/content-options?q=book%2F%E7%94%B2"));
  expect(onPick).not.toHaveBeenCalled();
});

it("cancels running and queued previews on a metadata change and ignores late responses", async () => {
  const pending: ((result: unknown) => void)[] = [];
  vi.mocked(api).mockResolvedValueOnce(Array.from({ length: 9 }, (_, i) => ({ ...option, id: "old" + i })))
    .mockImplementation(async (path) => {
      if (path.includes("/content-options?")) return [option];
      if (path.includes("?q=old")) return new Promise((resolve) => { pending.push(resolve); });
      return preview;
    });
  const view = render(<PluginContentPicker {...props} suggestion={suggestion} />);
  const choices = await screen.findAllByRole("button", { name: "查看内容信息" });
  expect(choices).toHaveLength(9);
  expect(api).toHaveBeenCalledOnce();
  for (const choice of choices) fireEvent.click(choice);
  await waitFor(() => expect(pending).toHaveLength(4));
  const signals = vi.mocked(api).mock.calls.slice(1).map(([, init]) => init?.signal);
  view.rerender(<PluginContentPicker {...props} suggestion={{ instance: listing, item: { ...item, id: "new" } }} />);
  expect(signals.every((signal) => signal?.aborted)).toBe(true);
  await act(async () => { for (const resolve of pending) resolve({ ...preview, id: "obsolete" }); });
  fireEvent.click(await screen.findByRole("button", { name: "查看内容信息" }));
  fireEvent.click(await screen.findByRole("button", { name: "选择此文件" }));
  expect(pending).toHaveLength(4);
  expect(onPick).toHaveBeenCalledWith({ source: listing.id, id: preview.id, title: option.title });
});

it("accepts direct IDs without lookup, retries previews and clears old results on edit", async () => {
  const user = userEvent.setup();
  vi.mocked(api).mockRejectedValueOnce(new ApiError(404, "正文暂不可用"));
  render(<PluginContentPicker {...props} instances={[direct, { ...direct, enabled: false, id: "off", name: "已停用" },
    { ...listing, id: "catalog", name: "仅书目", metadata: { ...listing.metadata, capabilities: ["lookup"] } }]} />);
  expect(screen.queryByRole("option", { name: /已停用|仅书目/ })).toBeNull();
  await user.selectOptions(screen.getByRole("combobox"), direct.id);
  const input = screen.getByLabelText("内容 ID");
  await user.type(input, " alias ");
  await user.click(await screen.findByRole("button", { name: "重新确认" }));
  await user.click(await screen.findByRole("button", { name: "添加此来源的内容" }));
  expect(onPick).toHaveBeenCalledWith({ source: direct.id, id: preview.id, title: preview.id });
  await user.clear(input);
  expect(screen.queryByRole("button", { name: "添加此来源的内容" })).toBeNull();
  expect(paths()).toEqual(Array(2).fill("/plugins/direct/content?q=alias"));
});

it("lets list providers accept direct IDs and aborts verification on a source change", async () => {
  const user = userEvent.setup();
  let resolve!: (value: unknown) => void;
  vi.mocked(api).mockReturnValueOnce(new Promise((done) => { resolve = done; }));
  render(<PluginContentPicker {...props} />);
  const source = screen.getByRole("combobox");
  await user.selectOptions(source, listing.id);
  await user.click(screen.getByRole("button", { name: "直接输入内容 ID" }));
  await user.type(screen.getByLabelText("内容 ID"), "old");
  await waitFor(() => expect(paths()).toEqual(["/plugins/listing/content?q=old"]));
  await user.selectOptions(source, direct.id);
  expect(vi.mocked(api).mock.calls[0][1]?.signal?.aborted).toBe(true);
  expect((screen.getByLabelText("内容 ID") as HTMLInputElement).value).toBe("");
  await act(async () => { resolve(preview); });
  expect(screen.queryByRole("button", { name: "添加此来源的内容" })).toBeNull();
});

it("matches direct IDs in order, allows swaps, and rejects canonical duplicates", async () => {
  const user = userEvent.setup();
  const onChange = vi.fn();
  vi.mocked(api).mockImplementation(async (path) => ({ ...preview, id: path.endsWith("=b") ? "second" : "first" }));
  render(<SeriesContentMatch targets={[{ id: "one", title: "第一卷" }, { id: "two", title: "第二卷" }]}
    selectedIds={["one", "two"]} instances={[direct]} disabled={false} completedIds={[]} failures={{}} onChange={onChange} />);
  await user.selectOptions(screen.getAllByRole("combobox")[0], direct.id);
  fireEvent.change(screen.getByLabelText("内容 ID"), { target: { value: "a\nb" } });
  expect(api).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "作为内容来源" }));
  await waitFor(() => expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ ready: true,
    assignments: [expect.objectContaining({ content: { kind: "plugin", source: direct.id, id: "first" } }),
      expect.objectContaining({ content: { kind: "plugin", source: direct.id, id: "second" } })] })));
  expect(paths()).toEqual(["/plugins/direct/content?q=a", "/plugins/direct/content?q=b"]);
  await user.selectOptions(screen.getByLabelText("第一卷对应的内容"), "2. b");
  expect(onChange.mock.lastCall![0].assignments.map(({ content }: { content: { id: string } }) => content.id)).toEqual(["second", "first"]);
  await user.click(screen.getByText("查看内容卷并修改内容 ID（2 卷）"));
  fireEvent.change(screen.getByLabelText("b的内容 ID"), { target: { value: "alias" } });
  await screen.findByText("同一内容 ID 不能重复匹配多卷，请调整对应关系。");
  expect(onChange).toHaveBeenLastCalledWith(expect.objectContaining({ ready: false }));
});
