import { beforeEach, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { api } from "../src/api";
import { AddBookDialog } from "../src/components/AddBookDialog";
import { BookDetailPage } from "../src/pages/BookDetailPage";
import { LibraryPage } from "../src/pages/LibraryPage";
import type { FileBookImport, LoadedPluginInstance, PluginSearchItem } from "../src/types";
import { attachmentRequest, multipart } from "./acquisitionRequest";

vi.mock("../src/api", async (importOriginal) => ({
  ...await importOriginal<typeof import("../src/api")>(), api: vi.fn(),
}));

const source: LoadedPluginInstance = {
  id: "wenku8", name: "轻小说文库", wasm_file: "wenku8.wasm", enabled: true,
  metadata: { status: "loaded", name: "轻小说文库", capabilities: ["lookup", "content", "content-list"], source_info: { kind: "manual-id", id_kind: "opaque" } },
};
const metadataOnly: LoadedPluginInstance = { ...source, id: "bangumi", name: "Bangumi", metadata: { ...source.metadata, capabilities: ["lookup"] } };
const noList: LoadedPluginInstance = { ...source, id: "direct", name: "直接获取", metadata: { ...source.metadata, capabilities: ["lookup", "content"] } };
const contentOnly: LoadedPluginInstance = { ...source, id: "novelia", name: "文库", metadata: { ...source.metadata, capabilities: ["book-file", "content-list"] } };
const instances = [source, metadataOnly, noList, contentOnly];
const item: PluginSearchItem = { kind: "book", id: "catalog", title: "示例小说 第一卷", authors: ["作者"], book_id: null };
const entry = { book: { id: "saved", title: item.title, authors: [], ext: {}, volume_no: 0 }, files: [], series: null };
const onAdded = vi.fn();
const onClose = vi.fn();
const metaFile = () => screen.getByLabelText("请选择用于读取书目信息的本地文件");
const button = (name: string) => screen.getByRole("button", { name });
const writes = () => vi.mocked(api).mock.calls.filter(([, init]) => init?.method === "POST");
const uploads = (...files: File[]) => fireEvent.change(screen.getByLabelText("上传文件"), { target: { files } });
const txt = (name = "正文.txt") => new File(["第一章\n正文"], name, { type: "text/plain" });
let handler: (path: string, init?: RequestInit) => Promise<unknown>;

beforeEach(() => {
  vi.clearAllMocks();
  handler = async (path) => {
    if (path === "/plugins") return instances;
    if (path.startsWith("/books?")) return [];
    if (path.includes("/lookup?")) return { total: 1, items: [item] };
    const q = new URLSearchParams(path.split("?")[1]).get("q");
    if (path.includes("/content-options?")) return q === "catalog" ? [
      { id: "alias-a", title: "版本甲", available: true }, { id: "alias-b", title: "版本乙", available: true },
    ] : [{ id: "alias-c", title: "独立版", available: true }];
    if (path.includes("/content?")) return { id: q?.replace("alias-", "edition-"), mode: "chapters", chapter_count: 12 };
    if (path === "/books" || path === "/books/saved") return entry;
    if (path === "/books/saved/files") return { id: "edition", book_id: "saved" };
    throw new Error("Unexpected API call: " + path);
  };
  vi.mocked(api).mockImplementation((path, init) => handler(path, init) as ReturnType<typeof api>);
});

function dialog() {
  render(<AddBookDialog onClose={onClose} instances={instances} onAdded={onAdded} />);
  return userEvent.setup();
}

async function pickMetadata(instance = source) {
  const user = userEvent.setup();
  await user.click(screen.getByLabelText("从插件源选择"));
  const pane = within(document.querySelector(".source-search")! as HTMLElement);
  await user.selectOptions(pane.getByRole("combobox"), instance.id);
  await user.type(pane.getByLabelText("输入书籍 ID"), "3617");
  await user.click(pane.getByRole("button", { name: "查找" }));
  await user.click(await pane.findByRole("button", { name: "使用此书目信息" }));
}

async function pickListed(title: string) {
  const row = (await screen.findByText(title)).closest("li")!;
  await userEvent.click(await within(row).findByRole("button", { name: "选择此文件" }));
}

async function independent(instance = source) {
  const user = userEvent.setup();
  await user.click(button("从插件源获取"));
  await user.selectOptions(screen.getByLabelText("选择插件源…"), instance.id);
  await user.type(screen.getByLabelText("书籍 ID"), "independent");
  await user.click(button("列出文件"));
  await pickListed("独立版");
}

it("opens separate shelf dialogs and drops a closed draft", async () => {
  render(<MemoryRouter><LibraryPage /></MemoryRouter>);
  const user = userEvent.setup();
  await user.click(button("添加书籍"));
  expect(screen.queryByText("我要添加什么")).toBeNull();
  uploads(txt());
  await user.click(button("取消"));
  await user.click(button("新建系列"));
  expect(screen.getByPlaceholderText("系列名称")).toBeTruthy();
  expect(screen.queryByText("正文.txt")).toBeNull();
  await user.click(button("取消"));
  await user.click(button("添加书籍"));
  expect(screen.getByText("书籍内容：尚未添加")).toBeTruthy();
  expect(writes()).toHaveLength(0);
});

it("requires an explicit metadata source even when an upload was added first", async () => {
  const user = dialog();
  uploads(txt());
  await user.click(button("添加书籍"));
  expect(await screen.findByText("请选择用于读取书目信息的本地文件")).toBeTruthy();
  await user.click(screen.getByLabelText("手动填写"));
  await user.type(screen.getByPlaceholderText("书名"), "   ");
  await user.click(button("添加书籍"));
  expect(await screen.findByText("请填写书名")).toBeTruthy();
  expect(writes()).toHaveLength(0);
  await user.type(screen.getByPlaceholderText("书名"), "手填书目");
  await user.type(screen.getByPlaceholderText("作者（逗号分隔）"), "甲， 乙");
  await user.click(button("添加书籍"));
  await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
  expect(writes().map(([path]) => path)).toEqual(["/books", "/books/saved/files"]);
  expect(JSON.parse(writes()[0][1]!.body as string)).toEqual({ metadata: { kind: "manual", title: "手填书目", authors: ["甲", "乙"] } });
});

it("creates a manual book and independently attaches canonical content without catalog lookup", async () => {
  const user = dialog();
  await user.click(screen.getByLabelText("手动填写"));
  await user.type(screen.getByPlaceholderText("书名"), "手填书目");
  await independent(contentOnly);
  await user.type(screen.getByLabelText("独立版内容的备注"), " 译本 ");
  expect(writes()).toHaveLength(0);
  await user.click(button("添加书籍"));
  await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
  expect(vi.mocked(api).mock.calls.map(([path]) => path)).toEqual([
    "/plugins/novelia/content-options?q=independent", "/plugins/novelia/content?q=alias-c", "/books", "/books/saved/files",
  ]);
  expect(JSON.parse(writes()[0][1]!.body as string)).toEqual({ metadata: { kind: "manual", title: "手填书目" } });
  expect(JSON.parse(writes()[1][1]!.body as string)).toEqual({ content: { kind: "plugin", source: "novelia", content_id: "edition-c" }, label: "译本" });
});

it("sends a replacement metadata file once, with its explicit edition label", async () => {
  const user = dialog();
  const file = txt();
  fireEvent.change(metaFile(), { target: { files: [txt("旧版.txt")] } });
  fireEvent.change(metaFile(), { target: { files: [file] } });
  expect(screen.queryByText("旧版.txt")).toBeNull();
  expect((screen.getByLabelText("同时添加此文件作为内容") as HTMLInputElement).checked).toBe(true);
  const note = screen.getByPlaceholderText("备注（如：epub 精校版）");
  await user.type(note, " 精校版 ");
  expect(document.activeElement).toBe(note);
  expect(api).not.toHaveBeenCalled();
  await user.click(button("添加书籍"));
  await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
  expect(writes()).toHaveLength(1);
  expect(await multipart<FileBookImport>(writes()[0][1]!.body as FormData)).toEqual({ file, descriptor: { metadata: { kind: "file" }, edition: { label: "精校版" } } });
});

it("unchecks and removes the file edition without losing its metadata source", async () => {
  const user = dialog();
  const file = txt();
  fireEvent.change(metaFile(), { target: { files: [file] } });
  const include = screen.getByLabelText("同时添加此文件作为内容") as HTMLInputElement;
  await user.click(include);
  expect(screen.getByText(/保存后暂时无法阅读/)).toBeTruthy();
  await user.click(include);
  await user.click(button("移除"));
  expect(include.checked).toBe(false);
  expect(screen.getByText(file.name)).toBeTruthy();
  await user.click(button("仅添加书目"));
  await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
  expect(writes()).toHaveLength(1);
  const request = await multipart<FileBookImport>(writes()[0][1]!.body as FormData);
  expect(request.file).toBe(file);
  expect(request.descriptor).toEqual({ metadata: { kind: "file" } });
});

it("imports only metadata from the chosen file and keeps earlier independent uploads", async () => {
  const user = dialog();
  const file = txt("书目.epub");
  const extra = txt();
  uploads(extra);
  fireEvent.change(metaFile(), { target: { files: [file] } });
  await user.click(screen.getByLabelText("同时添加此文件作为内容"));
  await user.click(button("添加书籍"));
  await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
  expect(writes().map(([path]) => path)).toEqual(["/books", "/books/saved/files"]);
  const request = await multipart<FileBookImport>(writes()[0][1]!.body as FormData);
  expect(request.file).toBe(file);
  expect(request.descriptor).toEqual({ metadata: { kind: "file" } });
  const attachment = await attachmentRequest(writes()[1][0], writes()[1][1]!);
  expect(attachment.file).toBe(extra);
  expect(attachment.descriptor).toEqual({ content: { kind: "file" }, label: "" });
});

it.each([metadataOnly, noList])("does not probe a catalog ID for $name without explicit enumeration", async (instance) => {
  const user = dialog();
  await pickMetadata(instance);
  expect(screen.queryByRole("button", { name: "使用此书目信息" })).toBeNull();
  expect(screen.getByText("书籍内容：尚未添加")).toBeTruthy();
  await user.click(button("仅添加书目"));
  await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
  expect(vi.mocked(api).mock.calls.map(([path]) => path)).toEqual(["/plugins/" + instance.id + "/lookup?q=3617", "/books"]);
  expect(JSON.parse(writes()[0][1]!.body as string)).toEqual({ metadata: { kind: "plugin", source: instance.id, book_id: "catalog" }, selected_contents: [] });
});

it("keeps metadata usable after suggestion discovery fails", async () => {
  const original = handler;
  handler = (path, init) => path.includes("/content-options?") ? Promise.reject(new Error("暂不可用")) : original(path, init);
  const user = dialog();
  await pickMetadata();
  await screen.findByText("暂不可用");
  await user.click(button("仅添加书目"));
  await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
  expect(JSON.parse(writes()[0][1]!.body as string).selected_contents).toEqual([]);
});

it("clears selected suggestions but retains independent editions when metadata changes", async () => {
  const user = dialog();
  await pickMetadata();
  await pickListed("版本甲");
  await independent();
  await user.click(button("更换书目信息"));
  expect(screen.queryByText("版本甲")).toBeNull();
  expect(screen.getByText("书籍内容：已选择 1 项")).toBeTruthy();
  expect(screen.getByText("书目信息：尚未选择或填写")).toBeTruthy();
  await user.click(button("添加书籍"));
  expect(await screen.findByText("请先从插件源获取并选择书目信息")).toBeTruthy();
  await user.click(screen.getByLabelText("手动填写"));
  await user.type(screen.getByPlaceholderText("书名"), "新书");
  await user.click(button("添加书籍"));
  await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
  expect(JSON.parse(writes()[0][1]!.body as string)).toEqual({ metadata: { kind: "manual", title: "新书" } });
  expect(JSON.parse(writes()[1][1]!.body as string).content.content_id).toBe("edition-c");
});

it("deduplicates aliases across the two selection groups without moving a selection", async () => {
  const user = dialog();
  await independent();
  const original = handler;
  handler = (path, init) => path.includes("/content?q=alias-a") ? Promise.resolve({ id: "edition-c", mode: "file", chapter_count: 1 }) : original(path, init);
  await pickMetadata();
  const row = (await screen.findByText("版本甲")).closest("li")!;
  expect((await within(row).findByRole("button", { name: "已选择此内容" }) as HTMLButtonElement).disabled).toBe(true);
  await user.click(button("添加书籍"));
  await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
  expect(JSON.parse(writes()[0][1]!.body as string).selected_contents).toEqual([]);
  expect(JSON.parse(writes()[1][1]!.body as string).content.content_id).toBe("edition-c");
});

it("keeps the whole import editable on failure without dispatching any extras", async () => {
  const original = handler;
  let fail = true;
  handler = (path, init) => {
    if (path === "/books" && fail) { fail = false; return Promise.reject(new Error("版本乙导入失败")); }
    return original(path, init);
  };
  const user = dialog();
  await pickMetadata();
  await pickListed("版本甲");
  await pickListed("版本乙");
  uploads(txt());
  await user.click(button("添加 3 项内容"));
  await screen.findByText("版本乙导入失败");
  expect(writes()).toHaveLength(1);
  expect(onClose).not.toHaveBeenCalled();
  expect(onAdded).not.toHaveBeenCalled();
  await user.type(screen.getByLabelText("版本乙内容的备注"), "修订版");
  await user.click(button("添加 3 项内容"));
  await waitFor(() => expect(onAdded).toHaveBeenCalledOnce());
  expect(writes().map(([path]) => path)).toEqual(["/books", "/books", "/books/saved/files"]);
  expect(JSON.parse(writes()[1][1]!.body as string)).toEqual({
    metadata: { kind: "plugin", source: source.id, book_id: "catalog" },
    selected_contents: [{ content_id: "edition-a" }, { content_id: "edition-b", label: "修订版" }],
  });
});

it("commits suggestions together, continues past an earlier same-provider extra failure and retries it alone", async () => {
  const original = handler;
  let fail = true;
  handler = (path, init) => {
    if (path.endsWith("/files") && fail) { fail = false; return Promise.reject(new Error("独立版失败")); }
    return original(path, init);
  };
  const user = dialog();
  await independent();
  await user.type(screen.getByLabelText("独立版内容的备注"), "精校版");
  await pickMetadata();
  await pickListed("版本乙");
  await pickListed("版本甲");
  uploads(txt());
  await user.click(button("添加 4 项内容"));
  await screen.findByText("独立版失败");
  expect(onClose).not.toHaveBeenCalled();
  expect(screen.getAllByText("内容已添加")).toHaveLength(3);
  expect((screen.getByLabelText("手动填写").closest("fieldset") as HTMLFieldSetElement).disabled).toBe(true);
  expect(JSON.parse(writes()[0][1]!.body as string)).toEqual({
    metadata: { kind: "plugin", source: source.id, book_id: "catalog" },
    selected_contents: [{ content_id: "edition-b" }, { content_id: "edition-a" }],
  });
  await user.click(button("重试失败内容"));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(writes().map(([path]) => path)).toEqual(["/books", "/books/saved/files", "/books/saved/files", "/books/saved/files"]);
  expect(JSON.parse(writes()[1][1]!.body as string)).toEqual({ content: { kind: "plugin", source: source.id, content_id: "edition-c" }, label: "精校版" });
  expect(writes()[2][1]!.body).toBeInstanceOf(FormData);
  expect(writes()[3]).toEqual(writes()[1]);
});

it("locks a pending import and refreshes the shelf when a partial draft is closed", async () => {
  const original = handler;
  let resolve!: (value: unknown) => void;
  handler = (path, init) => path === "/books" ? new Promise((done) => { resolve = done; })
    : path.endsWith("/files") ? Promise.reject(new Error("正文失败")) : original(path, init);
  const user = dialog();
  await user.click(screen.getByLabelText("手动填写"));
  await user.type(screen.getByPlaceholderText("书名"), "书名");
  uploads(txt());
  await user.click(button("添加书籍"));
  await user.keyboard("{Escape}");
  await user.click(button("提交中…"));
  expect(onClose).not.toHaveBeenCalled();
  expect(writes()).toHaveLength(1);
  await act(async () => resolve(entry));
  await screen.findByText("正文失败");
  await user.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledOnce();
  expect(onAdded).toHaveBeenCalledOnce();
});

it("uses the same content editor for existing books and never posts metadata", async () => {
  const user = userEvent.setup();
  render(<MemoryRouter initialEntries={["/books/saved"]}><Routes><Route path="/books/:id" element={<BookDetailPage />} /></Routes></MemoryRouter>);
  await user.click(await screen.findByRole("button", { name: "添加内容" }));
  expect((button("添加此内容") as HTMLButtonElement).disabled).toBe(true);
  expect(screen.queryByLabelText("手动填写")).toBeNull();
  await independent(contentOnly);
  uploads(txt());
  await user.type(screen.getByLabelText("正文.txt内容的备注"), "本地版");
  expect(writes()).toHaveLength(0);
  await user.click(button("添加 2 项内容"));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(writes().map(([path]) => path)).toEqual(["/books/saved/files", "/books/saved/files"]);
  expect(JSON.parse(writes()[0][1]!.body as string).content).toEqual({ kind: "plugin", source: contentOnly.id, content_id: "edition-c" });
  const attachment = await attachmentRequest(writes()[1][0], writes()[1][1]!);
  expect(attachment.descriptor).toEqual({ content: { kind: "file" }, label: "本地版" });
  expect(vi.mocked(api).mock.calls.filter(([path]) => path === "/books/saved")).toHaveLength(2);
});
