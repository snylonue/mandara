import { beforeEach, expect, it, vi } from "vitest";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { api, ApiError } from "../src/api";
import { AddSeriesDialog } from "../src/components/AddSeriesDialog";
import { attachmentRequest, type AttachmentRequest } from "./acquisitionRequest";
import type { LoadedPluginInstance, PluginSearchItem } from "../src/types";

vi.mock("../src/api", async (importOriginal) => ({ ...await importOriginal<typeof import("../src/api")>(), api: vi.fn() }));
const metadataSource: LoadedPluginInstance = { id: "bangumi", name: "Bangumi", wasm_file: "bangumi.wasm", enabled: true,
  metadata: { status: "loaded", name: "Bangumi", capabilities: ["lookup"], source_info: { kind: "manual-id", id_kind: "" } } };
const contentSource: LoadedPluginInstance = { ...metadataSource, id: "wenku8", name: "文库", metadata: { ...metadataSource.metadata, name: "文库", capabilities: ["content-list", "book-file"] } };
const book = (id: string, title: string): PluginSearchItem => ({ kind: "book", id, title, authors: ["作者"], book_id: null });
const metadataSeries = { kind: "series", id: "metadata-series", title: "元数据系列", authors: ["作者"], book_id: null };
const metadataBooks = [book("metadata:1", "元数据卷一"), book("metadata:2", "元数据卷二")];
let contentBooks: PluginSearchItem[];
let submissions: AttachmentRequest[];
function contentIds() {
  return submissions.map(({ descriptor: { content } }) => content.kind === "plugin" && content.content_id);
}
let imports: { series_id: string; book_ids: string[] }[];
const onAdded = vi.fn();
const onClose = vi.fn();
const onSeriesCreated = vi.fn();
let handler: (path: string, init?: RequestInit) => Promise<unknown>;

beforeEach(() => {
  vi.clearAllMocks();
  submissions = []; imports = [];
  contentBooks = [book("candidate:1", "正文卷甲"), book("candidate:2", "正文卷乙")];
  handler = async (path, init) => {
    if (path.startsWith("/plugins/bangumi/series?")) return { series: metadataSeries, books: metadataBooks };
    if (path.startsWith("/plugins/wenku8/content-options?")) return contentBooks.map(({ id, title }) => ({ id, title, available: true }));
    if (path.includes("/content?")) {
      const id = new URLSearchParams(path.split("?")[1]).get("q")!;
      return { id: id.replace("candidate:", "content:"), mode: "chapters", chapter_count: 10 };
    }
    if (path === "/plugins/bangumi/series") {
      const request = JSON.parse(init!.body as string);
      imports.push(request);
      // The server may return reused members in any order.
      return {
        series: { id: "library-series", title: metadataSeries.title },
        members: [...request.book_ids].reverse().map((external_id) => ({
          external_id, book_id: external_id === "metadata:1" ? "reused" : "new",
        })),
      };
    }
    if (path.endsWith("/files")) {
      const request = await attachmentRequest(path, init!);
      submissions.push(request);
      return { id: "file", book_id: request.bookId };
    }
    if (path === "/series") return { id: "manual-series", title: "手动系列" };
    throw new Error("Unexpected API call: " + path);
  };
  vi.mocked(api).mockImplementation((path, init) => handler(path, init) as ReturnType<typeof api>);
});
function dialog() {
  render(<AddSeriesDialog onClose={onClose} instances={[metadataSource, contentSource]} onAdded={onAdded} onSeriesCreated={onSeriesCreated} />);
}
async function listContents(confirm = true) {
  const user = userEvent.setup();
  const pane = within(contentPane());
  await user.selectOptions(pane.getByRole("combobox"), contentSource.id);
  await user.type(pane.getByLabelText("书籍 ID"), "series");
  await user.click(pane.getByRole("button", { name: "列出文件" }));
  if (confirm) await user.click(await pane.findByRole("button", { name: "使用这些文件并匹配卷册" }));
}
async function pickMetadata() {
  const user = userEvent.setup();
  await user.click(screen.getByLabelText("从插件源选择"));
  await user.selectOptions(screen.getByRole("combobox"), metadataSource.id);
  await user.type(screen.getByLabelText("输入系列 ID（如网站系列书号）"), "series");
  await user.click(screen.getByRole("button", { name: "查找" }));
  await screen.findByLabelText("元数据卷一对应的内容");
  return user;
}
function contentPane() { return document.querySelectorAll(".source-search")[1] as HTMLElement; }
async function pickContent() {
  await listContents();
  await waitFor(() => expect((screen.getByRole("button", { name: "创建系列并添加内容" }) as HTMLButtonElement).disabled).toBe(false));
}

// Pair by displayed order, but route each attachment by the returned identity map.
it("matches by displayed order and attaches to the mapped local IDs, including reused books", async () => {
  dialog(); const user = await pickMetadata(); await pickContent();
  expect((screen.getByLabelText("元数据卷一对应的内容") as HTMLSelectElement).value).toBe("wenku8:candidate:1");
  expect(submissions).toHaveLength(0); expect(imports).toHaveLength(0);
  expect(screen.queryByLabelText("元数据卷一内容的可见性")).toBeNull();
  await user.type(screen.getByLabelText("元数据卷一内容的备注"), "精校版");
  await user.click(screen.getByRole("button", { name: "创建系列并添加内容" }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(imports).toEqual([{ series_id: "metadata-series", book_ids: ["metadata:1", "metadata:2"] }]);
  expect(submissions).toEqual([
    { bookId: "reused", descriptor: { content: { kind: "plugin", source: "wenku8", content_id: "content:1" }, label: "精校版" } },
    { bookId: "new", descriptor: { content: { kind: "plugin", source: "wenku8", content_id: "content:2" }, label: "" } },
  ]);
  expect(onSeriesCreated).toHaveBeenCalledWith(expect.objectContaining({ title: "元数据系列" }));
});

// Changing one assignment swaps its partner rather than attaching one candidate to two volumes.
it("lets users swap matches and keeps only the selected content for each member", async () => {
  dialog(); const user = await pickMetadata(); await pickContent();
  await user.selectOptions(screen.getByLabelText("元数据卷一对应的内容"), "wenku8:candidate:2");
  expect((screen.getByLabelText("元数据卷二对应的内容") as HTMLSelectElement).value).toBe("wenku8:candidate:1");
  await user.click(screen.getByRole("button", { name: "创建系列并添加内容" }));
  await waitFor(() => expect(submissions).toHaveLength(2));
  expect(contentIds()).toEqual(["content:2", "content:1"]);
});

// Clearing a match should skip the attachment, not remove the selected book from the series.
it("unmatched selected members remain metadata-only", async () => {
  dialog(); const user = await pickMetadata(); await pickContent();
  await user.selectOptions(screen.getByLabelText("元数据卷二对应的内容"), "");
  await user.click(screen.getByRole("button", { name: "创建系列并添加内容" }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(imports[0].book_ids).toEqual(["metadata:1", "metadata:2"]); expect(submissions).toHaveLength(1);
});

// Deselecting volume one must not shift its edition onto volume two.
it("does not shift ordinal matching when earlier metadata volumes are unchecked", async () => {
  dialog(); const user = await pickMetadata(); await pickContent();
  await user.click(screen.getByRole("checkbox", { name: "元数据卷一" }));
  await user.click(screen.getByRole("button", { name: "创建系列并添加内容" }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(imports[0].book_ids).toEqual(["metadata:2"]); expect(contentIds()[0]).toBe("content:2");
});

// An explicit empty selection creates only the series, without defaulting to every volume.
it("allows an empty series with no implicit volume or content import", async () => {
  dialog(); const user = await pickMetadata();
  await user.click(screen.getByRole("button", { name: "取消全选" }));
  await user.click(screen.getByRole("button", { name: "新建系列", exact: true }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(imports[0].book_ids).toEqual([]); expect(submissions).toHaveLength(0);
});

// A shorter content catalog leaves a visible gap and sends only the available attachment.
it("leaves missing volumes unmatched when the provider has fewer volumes", async () => {
  contentBooks = [book("candidate:1", "正文卷甲")];
  dialog(); const user = await pickMetadata(); await pickContent();
  expect((screen.getByLabelText("元数据卷二对应的内容") as HTMLSelectElement).value).toBe("");
  expect(screen.getByText(/内容来源有 1 卷/)).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "创建系列并添加内容" }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce()); expect(submissions).toHaveLength(1);
});

// A longer content catalog cannot expand the list of books selected from the metadata provider.
it("does not import surplus provider volumes as metadata", async () => {
  contentBooks.push(book("candidate:3", "番外"));
  dialog(); const user = await pickMetadata(); await pickContent();
  await user.click(screen.getByRole("button", { name: "创建系列并添加内容" }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(imports[0].book_ids).toEqual(["metadata:1", "metadata:2"]);
  expect(contentIds()).toEqual(["content:1", "content:2"]);
});

// Local uploads follow the user's revised volume order rather than the original picker order.
it("allows uploading local volume files and adjusting their order", async () => {
  dialog(); const user = await pickMetadata();
  await user.click(screen.getByLabelText("上传文件"));
  const first = new File(["正文甲"], "甲.epub", { type: "application/epub+zip" });
  const second = new File(["正文乙"], "乙.txt", { type: "text/plain" });
  fireEvent.change(screen.getByLabelText("选择系列书籍文件"), { target: { files: [first, second] } });
  await user.selectOptions(screen.getByLabelText("元数据卷一对应的内容"), "file:1");
  await user.click(screen.getByRole("button", { name: "创建系列并添加内容" }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(submissions.map(({ bookId, file }) => [bookId, file?.name])).toEqual([["reused", "乙.txt"], ["new", "甲.epub"]]);
  expect(submissions[0].descriptor).toEqual({ content: { kind: "file" }, label: "" });
});

// Unavailable content blocks submission only while the unconfirmed candidate is still selected.
it("blocks unconfirmed content but permits skipping an unavailable candidate", async () => {
  const original = handler;
  handler = (path, init) => path.includes("/content?") ? Promise.reject(new ApiError(404, "not found")) : original(path, init);
  dialog(); const user = await pickMetadata(); await listContents();
  await screen.findAllByText("not found");
  expect((screen.getByRole("button", { name: "新建系列", exact: true }) as HTMLButtonElement).disabled).toBe(true);
  await user.click(screen.getByRole("button", { name: "不添加内容", exact: true }));
  await user.click(screen.getByRole("button", { name: "新建系列", exact: true }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce()); expect(submissions).toHaveLength(0);
});

// Direct candidate IDs can be corrected before committing the match.
it("reconfirms edited content IDs before attaching the matching edition", async () => {
  dialog(); const user = await pickMetadata();
  const pane = within(contentPane());
  await user.selectOptions(pane.getByRole("combobox"), contentSource.id);
  await user.click(pane.getByRole("button", { name: "直接输入内容 ID" }));
  await user.type(pane.getByLabelText("内容 ID"), "first-id{Enter}second-id");
  await user.click(pane.getByRole("button", { name: "作为内容来源" }));
  await user.click(screen.getByText(/查看内容卷/));
  const input = screen.getByLabelText("first-id的内容 ID");
  await user.clear(input); await user.type(input, "actual-text-id");
  await waitFor(() => expect((screen.getByRole("button", { name: "创建系列并添加内容" }) as HTMLButtonElement).disabled).toBe(false));
  await user.click(screen.getByRole("button", { name: "创建系列并添加内容" }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(contentIds()[0]).toBe("actual-text-id");
  expect(submissions[0].bookId).toBe("reused");
});

// Two distinct choices that resolve to the same provider content cannot both be submitted.
it("rejects different candidates that resolve to the same canonical content ID", async () => {
  const original = handler;
  handler = (path, init) => path.includes("/content?") ? Promise.resolve({ id: "same-text", mode: "chapters", chapter_count: 1 }) : original(path, init);
  dialog(); await pickMetadata(); await listContents();
  await screen.findByText("同一内容 ID 不能重复匹配多卷，请调整对应关系。");
  expect((screen.getByRole("button", { name: "创建系列并添加内容" }) as HTMLButtonElement).disabled).toBe(true);
  expect(imports).toHaveLength(0);
});

// Retry failed attachments against already created books instead of importing the series a second time.
it("keeps partial successes and retries failed content without reimporting metadata", async () => {
  const original = handler; let failed = false;
  handler = (path, init) => {
    if (path === "/books/new/files" && !failed) {
      failed = true; return Promise.reject(new Error("第二卷暂时失败"));
    }
    return original(path, init);
  };
  dialog(); const user = await pickMetadata(); await pickContent();
  await user.click(screen.getByRole("button", { name: "创建系列并添加内容" }));
  await screen.findByText("第二卷暂时失败");
  expect(onClose).not.toHaveBeenCalled(); expect(onSeriesCreated).not.toHaveBeenCalled();
  expect((screen.getByLabelText("元数据卷一对应的内容") as HTMLSelectElement).closest("fieldset")!.disabled).toBe(true);
  await user.click(screen.getByRole("button", { name: "重试失败内容" }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(imports).toHaveLength(1);
  expect(submissions.map(({ bookId }) => bookId)).toEqual(["reused", "new"]);
  expect(vi.mocked(api).mock.calls.filter(([path]) => path.endsWith("/files")).map(([path]) => path))
    .toEqual(["/books/reused/files", "/books/new/files", "/books/new/files"]);
});

// Late previews from a discarded provider must not repopulate the current matching draft.
it("discards stale declaration previews when switching away from the content provider", async () => {
  let resolve!: (value: unknown) => void;
  const original = handler;
  handler = (path, init) => path.includes("/content?") ? new Promise((done) => { resolve = done; }) : original(path, init);
  dialog(); const user = await pickMetadata(); await listContents();
  await waitFor(() => expect(resolve).toBeTypeOf("function"));
  await user.click(screen.getByLabelText("上传文件"));
  await act(async () => { resolve({ id: "stale-text", mode: "chapters", chapter_count: 1 }); });
  expect(screen.queryByText("stale-text")).toBeNull();
  await user.click(screen.getByRole("button", { name: "新建系列", exact: true }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce()); expect(submissions).toHaveLength(0);
});

// Creation remains blocked until the provider returns the volume list used to build assignments.
it("blocks creation while the content source's volume lookup is pending", async () => {
  let resolve!: (value: unknown) => void;
  const original = handler;
  handler = (path, init) => path.startsWith("/plugins/wenku8/content-options?") ? new Promise((done) => { resolve = done; }) : original(path, init);
  dialog(); await pickMetadata(); await listContents(false);
  await waitFor(() => expect(resolve).toBeTypeOf("function"));
  expect((screen.getByRole("button", { name: "新建系列", exact: true }) as HTMLButtonElement).disabled).toBe(true);
  expect(imports).toHaveLength(0);
  await act(async () => { resolve([]); });
  await waitFor(() => expect((screen.getByRole("button", { name: "新建系列", exact: true }) as HTMLButtonElement).disabled).toBe(false));
});

// Clearing a provider stops the remaining preview queue as well as limiting simultaneous requests.
it("bounds preview concurrency and drops queued requests after the source is cleared", async () => {
  contentBooks = Array.from({ length: 10 }, (_, index) => book("candidate:" + index, "正文卷" + index));
  const original = handler;
  const pending: ((value: unknown) => void)[] = [];
  handler = (path, init) => path.includes("/content?") ? new Promise((done) => { pending.push(done); }) : original(path, init);
  dialog(); const user = await pickMetadata(); await listContents();
  await waitFor(() => expect(pending).toHaveLength(4));
  await user.click(screen.getByRole("button", { name: "不添加内容", exact: true }));
  await act(async () => { for (const resolve of pending) resolve({ id: "ignored", mode: "chapters", chapter_count: 1 }); });
  expect(pending).toHaveLength(4);
  expect(imports).toHaveLength(0);
});

// Content requests depend on successful creation of their target metadata records.
it("does not acquire content if importing the metadata series fails", async () => {
  const original = handler;
  handler = (path, init) => path === "/plugins/bangumi/series" ? Promise.reject(new Error("元数据导入失败")) : original(path, init);
  dialog(); const user = await pickMetadata(); await pickContent();
  await user.click(screen.getByRole("button", { name: "创建系列并添加内容" }));
  await screen.findByText("元数据导入失败");
  expect(submissions).toHaveLength(0); expect(onClose).not.toHaveBeenCalled();
  expect((screen.getByLabelText("元数据卷一对应的内容") as HTMLSelectElement).closest("fieldset")!.disabled).toBe(false);
});

// Selecting the same series again requires fresh confirmation rather than trusting old previews.
it("reconfirms candidates when the same content series is selected again", async () => {
  dialog(); const user = await pickMetadata(); await pickContent();
  const count = vi.mocked(api).mock.calls.filter(([path]) => path.includes("/content?")).length;
  await user.click(within(contentPane()).getByRole("button", { name: "使用这些文件并匹配卷册" }));
  await waitFor(() => expect(vi.mocked(api).mock.calls.filter(([path]) => path.includes("/content?")).length).toBe(count + 2));
  await waitFor(() => expect((screen.getByRole("button", { name: "创建系列并添加内容" }) as HTMLButtonElement).disabled).toBe(false));
});

// The manual creation path remains independent of plugin content discovery.
it("retains manual series creation without requiring a content source", async () => {
  dialog(); const user = userEvent.setup();
  await user.type(screen.getByPlaceholderText("系列名称"), "手动系列");
  await user.click(screen.getByRole("button", { name: "新建系列", exact: true }));
  await waitFor(() => expect(onClose).toHaveBeenCalledOnce());
  expect(submissions).toHaveLength(0); expect(onSeriesCreated).toHaveBeenCalledWith(expect.objectContaining({ id: "manual-series" }));
});
