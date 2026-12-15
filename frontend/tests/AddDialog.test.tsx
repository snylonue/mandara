import { beforeEach, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { api, ApiError } from "../src/api";
import { AddDialog } from "../src/components/AddDialog";
import { PluginContentChoice } from "../src/components/PluginContentChoice";
import type { LoadedPluginInstance, PluginSearchItem } from "../src/types";

vi.mock("../src/api", async (importOriginal) => ({
  ...await importOriginal<typeof import("../src/api")>(), api: vi.fn(),
}));

const source: LoadedPluginInstance = {
  id: "wenku8", name: "轻小说文库", wasm_file: "wenku8.wasm", enabled: true,
  metadata: { status: "loaded", name: "轻小说文库", capabilities: ["lookup", "content"], source_info: { kind: "manual-id", id_kind: "opaque" } },
};
const metadataOnly: LoadedPluginInstance = { ...source, id: "bangumi", name: "Bangumi", metadata: { ...source.metadata, name: "Bangumi", capabilities: ["lookup"] } };
const item: PluginSearchItem = { kind: "book", id: "3617:v1", title: "示例小说 第一卷", authors: ["作者"], book_id: null };
let submitted: FormData[];
const onAdded = vi.fn();

beforeEach(() => {
  submitted = [];
  vi.clearAllMocks();
  vi.mocked(api).mockImplementation(async (path, init) => {
    if (path.includes("/lookup?")) return { total: 1, items: [item] };
    if (path.includes("/content?")) return { id: "3617:content1", mode: "chapters", chapter_count: 12 };
    if (path === "/books") {
      submitted.push(init!.body as FormData);
      return { series: null, books: [{ book: { id: "book-1", title: item.title }, files: [] }] };
    }
    throw new Error("Unexpected API call: " + path);
  });
});

function dialog() {
  return render(<AddDialog open onClose={vi.fn()} instances={[source, metadataOnly]} onAdded={onAdded} />);
}

async function pickMetadata(instance = source) {
  const user = userEvent.setup();
  await user.click(screen.getByLabelText("从插件源选择"));
  const pane = document.querySelector(".source-search")! as HTMLElement;
  await user.selectOptions(within(pane).getByRole("combobox"), instance.id);
  await user.type(within(pane).getByLabelText("输入书籍 ID"), "3617");
  await user.click(within(pane).getByRole("button", { name: "查找" }));
  await user.click(await within(pane).findByRole("button", { name: "使用此书目信息" }));
  return user;
}

// Reuse the confirmed source selection on submit and keep each edition's settings with that edition.
it("adds confirmed source content without searching a second time and keeps per-version settings", async () => {
  dialog();
  const user = await pickMetadata();
  const add = await screen.findByRole("button", { name: "添加此来源的内容" });
  await waitFor(() => expect((add as HTMLButtonElement).disabled).toBe(false));
  await user.click(add);
  const note = screen.getByPlaceholderText("备注（如：epub 精校版）");
  await user.type(note, "精校版");
  expect(document.activeElement).toBe(note);
  expect(screen.queryByLabelText("可见性")).toBeNull();
  expect(screen.getByText(/所有登录用户都能阅读/)).toBeTruthy();
  expect((screen.getByRole("button", { name: "已选择此内容" }) as HTMLButtonElement).disabled).toBe(true);
  await user.click(screen.getByRole("button", { name: "添加书籍" }));
  await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
  expect(submitted).toHaveLength(1);
  expect(submitted[0].get("meta_plugin_book_id")).toBe(item.id);
  expect(submitted[0].get("plugin_book_id")).toBe("3617:content1");
  expect(submitted[0].get("meta_plugin_source")).toBe(source.id);
  expect(submitted[0].get("plugin_source")).toBe(source.id);
  expect(submitted[0].has("visibility")).toBe(false);
  expect(submitted[0].get("label")).toBe("精校版");
  expect(vi.mocked(api).mock.calls.filter(([path]) => path.includes("/lookup?"))).toHaveLength(1);
});

// Removing an optional edition must leave the metadata selection usable for another choice.
it("keeps source content optional and allows removing and reselecting it", async () => {
  dialog();
  const user = await pickMetadata();
  const add = screen.getByRole("button", { name: "添加此来源的内容" });
  await waitFor(() => expect((add as HTMLButtonElement).disabled).toBe(false));
  await user.click(add);
  await user.click(screen.getByRole("button", { name: "移除" }));
  expect((screen.getByRole("button", { name: "添加此来源的内容" }) as HTMLButtonElement).disabled).toBe(false);
  await user.click(screen.getByRole("button", { name: "仅添加书目" }));
  await waitFor(() => expect(submitted).toHaveLength(1));
  expect(submitted[0].get("metadata_only")).toBe("true");
  expect(submitted[0].has("plugin_source")).toBe(false);
});

// A metadata-only provider must not trigger content discovery or block a metadata-only submission.
it("does not offer content from metadata-only sources", async () => {
  dialog();
  const user = await pickMetadata(metadataOnly);
  expect(screen.queryByRole("button", { name: "添加此来源的内容" })).toBeNull();
  expect(vi.mocked(api).mock.calls.some(([path]) => path.includes("/content?"))).toBe(false);
  await user.click(screen.getByRole("button", { name: "仅添加书目" }));
  await waitFor(() => expect(submitted).toHaveLength(1));
  expect(submitted[0].get("meta_plugin_source")).toBe(metadataOnly.id);
});

// One upload supplies the book and its edition without sending manual or plugin metadata fields.
it("uses a local file as both metadata and content without manual entry", async () => {
  dialog();
  const file = new File(["第一章\n正文"], "示例小说.txt", { type: "text/plain" });
  fireEvent.change(screen.getByLabelText("请选择用于读取书目信息的本地文件"), { target: { files: [file] } });
  await userEvent.click(screen.getByRole("button", { name: "添加书籍" }));
  await waitFor(() => expect(submitted).toHaveLength(1));
  expect(submitted[0].get("file")).toBe(file);
  expect(submitted[0].has("title")).toBe(false);
  expect(submitted[0].has("meta_plugin_source")).toBe(false);
  expect(submitted[0].has("visibility")).toBe(false);
});

// Changing the metadata file must not leave the automatically paired edition pointing at the old file.
it("replaces automatically selected local content when choosing a different local source", async () => {
  dialog();
  const original = new File(["原正文"], "原书.txt");
  const replacement = new File(["新正文"], "新书.txt");
  const picker = screen.getByLabelText("请选择用于读取书目信息的本地文件");
  fireEvent.change(picker, { target: { files: [original] } });
  fireEvent.change(picker, { target: { files: [replacement] } });
  expect(screen.queryByText("原书.txt")).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "添加书籍" }));
  await waitFor(() => expect(submitted).toHaveLength(1));
  expect(submitted[0].get("file")).toBe(replacement);
});

// An earlier edition selection must not override the file chosen to supply metadata.
it("creates from the selected metadata file even when another version was picked earlier", async () => {
  dialog();
  const user = await pickMetadata();
  const add = screen.getByRole("button", { name: "添加此来源的内容" });
  await waitFor(() => expect((add as HTMLButtonElement).disabled).toBe(false));
  await user.click(add);
  await user.click(screen.getByLabelText("本地文件"));
  const file = new File(["正文"], "本地版.txt");
  fireEvent.change(screen.getByLabelText("请选择用于读取书目信息的本地文件"), { target: { files: [file] } });
  await user.click(screen.getByRole("button", { name: "添加 2 项内容" }));
  await waitFor(() => expect(submitted).toHaveLength(2));
  expect(submitted[0].get("file")).toBe(file);
  expect(submitted[0].has("meta_plugin_source")).toBe(false);
  expect(submitted[1].get("book_id")).toBe("book-1");
  expect(submitted[1].get("plugin_book_id")).toBe("3617:content1");
});

// Switching plugins invalidates the prior selection even if the next provider accepts similar IDs.
it("invalidates the selected metadata when switching plugin sources", async () => {
  dialog();
  const user = await pickMetadata();
  await user.click(screen.getByRole("button", { name: "更换书目信息" }));
  const pane = document.querySelector(".source-search")! as HTMLElement;
  await user.selectOptions(within(pane).getByRole("combobox"), metadataOnly.id);
  expect(screen.queryByText("已选书目：《示例小说 第一卷》")).toBeNull();
  await user.click(screen.getByRole("button", { name: "仅添加书目" }));
  expect(await screen.findByText("请先从插件源获取并选择书目信息")).toBeTruthy();
  expect(submitted).toHaveLength(0);
});

// A failed content lookup must not prevent the user from saving just the confirmed book entry.
it("allows metadata-only submission when a content candidate is unavailable", async () => {
  const implementation = vi.mocked(api).getMockImplementation()!;
  vi.mocked(api).mockImplementation((path, init) => path.includes("/content?")
    ? Promise.reject(new ApiError(404, "not found")) : implementation(path, init));
  dialog();
  const user = await pickMetadata();
  await screen.findByText("not found");
  expect((screen.getByRole("button", { name: "添加此来源的内容" }) as HTMLButtonElement).disabled).toBe(true);
  await user.click(screen.getByRole("button", { name: "仅添加书目" }));
  await waitFor(() => expect(submitted).toHaveLength(1));
  expect(submitted[0].get("metadata_only")).toBe("true");
});

// A failed preview can be retried with a corrected content identity without starting over.
it("can select a different content ID and retry after a transient error", async () => {
  const implementation = vi.mocked(api).getMockImplementation()!;
  let fail = true;
  vi.mocked(api).mockImplementation((path, init) => {
    if (path.includes("/content?") && fail) { fail = false; return Promise.reject(new ApiError(502, "来源暂时不可用")); }
    return implementation(path, init);
  });
  dialog();
  const user = await pickMetadata();
  await screen.findByText("来源暂时不可用");
  await user.click(screen.getByRole("button", { name: "重新确认" }));
  await screen.findByText("来源提供 12 章正文，添加后在后台获取。");
  await user.click(screen.getByText("书籍内容使用不同 ID？"));
  const input = screen.getByLabelText("内容 ID");
  await user.clear(input);
  await user.type(input, "independent-id");
  await waitFor(() => expect(vi.mocked(api).mock.calls.some(([path]) => path.includes("q=independent-id"))).toBe(true));
  const button = screen.getByRole("button", { name: "添加此来源的内容" });
  await waitFor(() => expect((button as HTMLButtonElement).disabled).toBe(false));
  await user.click(button);
  await user.click(screen.getByRole("button", { name: "添加书籍" }));
  await waitFor(() => expect(submitted).toHaveLength(1));
  expect(submitted[0].get("meta_plugin_book_id")).toBe(item.id);
  expect(submitted[0].get("plugin_book_id")).toBe("3617:content1");
});

// The metadata provider stays fixed when the user adds both uploaded and remote editions.
it("attaches local and source content to the same selected plugin metadata", async () => {
  dialog();
  const user = await pickMetadata();
  const add = screen.getByRole("button", { name: "添加此来源的内容" });
  await waitFor(() => expect((add as HTMLButtonElement).disabled).toBe(false));
  await user.click(add);
  const file = new File(["正文"], "另一版本.txt");
  fireEvent.change(screen.getByLabelText("上传文件"), { target: { files: [file] } });
  await user.click(screen.getByRole("button", { name: "添加 2 项内容" }));
  await waitFor(() => expect(submitted).toHaveLength(2));
  expect(submitted[0].get("meta_plugin_book_id")).toBe(item.id);
  expect(submitted[0].get("plugin_book_id")).toBe("3617:content1");
  expect(submitted[1].get("book_id")).toBe("book-1");
  expect(submitted[1].get("file")).toBe(file);
  expect(submitted[1].has("meta_plugin_book_id")).toBe(false);
});

// A manual entry needs no edition, but the draft still needs its local metadata source.
it("allows manual metadata-only creation and rejects removal of the local metadata source", async () => {
  dialog();
  const user = userEvent.setup();
  const file = new File(["正文"], "本地.txt");
  fireEvent.change(screen.getByLabelText("请选择用于读取书目信息的本地文件"), { target: { files: [file] } });
  await user.click(screen.getByRole("button", { name: "移除" }));
  await user.click(screen.getByRole("button", { name: "添加书籍" }));
  expect(screen.getByText("请选择用于读取书目信息的本地文件")).toBeTruthy();
  expect(submitted).toHaveLength(0);
  await user.click(screen.getByLabelText("手动填写"));
  await user.type(screen.getByPlaceholderText("书名"), "手填书目");
  await user.click(screen.getByRole("button", { name: "仅添加书目" }));
  await waitFor(() => expect(submitted).toHaveLength(1));
  expect(submitted[0].get("title")).toBe("手填书目");
  expect(submitted[0].get("metadata_only")).toBe("true");
});

// A listed Novelia upload carries the identity required for submission without manual ID construction.
it("acquires a listed Novelia file without asking for a constructed content ID", async () => {
  const novelia: LoadedPluginInstance = { ...source, id: "novelia", metadata: { ...source.metadata, name: "Novelia", capabilities: ["lookup", "content", "book-file", "content-list"] } };
  const selectedId = "wenku-volume:series:opaque-upload-filename";
  vi.mocked(api).mockImplementation(async (path, init) => {
    if (path.includes("/content-options?")) return [{ id: selectedId, title: "第一卷.epub", available: true }];
    if (path === "/books") { submitted.push(init!.body as FormData); return { series: null, books: [{ book: { id: "book-1" }, files: [] }] }; }
    throw new Error("Unexpected API call: " + path);
  });
  render(<AddDialog open onClose={vi.fn()} instances={[novelia]} onAdded={onAdded} />);
  const user = userEvent.setup();
  await user.click(screen.getByLabelText("手动填写"));
  await user.type(screen.getByPlaceholderText("书名"), "本地书目");
  await user.selectOptions(screen.getByRole("combobox"), "novelia");
  await user.type(screen.getByLabelText("书籍 ID"), "series");
  await user.click(screen.getByRole("button", { name: "列出文件" }));
  await user.click(await screen.findByRole("button", { name: "选择此文件" }));
  expect(screen.queryByText(selectedId)).toBeNull();
  await user.click(screen.getByRole("button", { name: "添加书籍" }));
  await waitFor(() => expect(submitted).toHaveLength(1));
  expect(submitted[0].get("plugin_book_id")).toBe(selectedId);
  expect(submitted[0].get("plugin_source")).toBe("novelia");
  expect(submitted[0].get("title")).toBe("本地书目");
  expect(submitted[0].has("meta_plugin_book_id")).toBe(false);
});

// A late response for a previous book must not attach its content to the current draft.
it("discards an in-flight preview after the metadata selection changes", async () => {
  let resolveOld!: (value: unknown) => void;
  vi.mocked(api).mockImplementationOnce(() => new Promise((resolve) => { resolveOld = resolve; }));
  const picked = vi.fn();
  const view = render(<PluginContentChoice key="old" pick={{ instance: source, item }} disabled={false} selectedIds={[]} onPick={picked} />);
  await waitFor(() => expect(resolveOld).toBeTypeOf("function"));
  view.rerender(<PluginContentChoice key="new" pick={{ instance: source, item: { ...item, id: "other" } }} disabled={false} selectedIds={[]} onPick={picked} />);
  resolveOld({ id: "obsolete", mode: "chapters", chapter_count: 99 });
  await screen.findByText("来源提供 12 章正文，添加后在后台获取。");
  await userEvent.click(screen.getByRole("button", { name: "添加此来源的内容" }));
  expect(picked.mock.calls[0][0].item.id).toBe("3617:content1");
});

// Once confirmed, the dialog shows the chosen book and editions rather than stale search results.
it("replaces metadata results with a compact confirmation and summarizes selected content", async () => {
  dialog(); const user = await pickMetadata(metadataOnly);
  expect(screen.queryByRole("button", { name: "使用此书目信息" })).toBeNull();
  expect(screen.getByRole("button", { name: "更换书目信息" })).toBeTruthy();
  expect(screen.getByText("书籍内容：尚未添加")).toBeTruthy();
  expect(screen.getByText(/保存后暂时无法阅读/)).toBeTruthy();
  const file = new File(["正文"], "本地.txt");
  fireEvent.change(screen.getByLabelText("上传文件"), { target: { files: [file] } });
  expect(screen.getByText("书籍内容：已选择 1 项")).toBeTruthy();
  expect(screen.queryByText(/保存后暂时无法阅读/)).toBeNull();
  await user.click(screen.getByRole("button", { name: "更换书目信息" }));
  expect(screen.getByText("书籍内容：已选择 1 项")).toBeTruthy();
  expect(screen.getByText("书目信息：尚未选择或填写")).toBeTruthy();
});
