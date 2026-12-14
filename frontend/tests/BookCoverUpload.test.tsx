import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { ApiError, api } from "../src/api";
import { ToastProvider } from "../src/components/toast";
import { BookDetailPage } from "../src/pages/BookDetailPage";
import type { BookEntry, User } from "../src/types";

vi.mock("../src/api", async (importOriginal) => ({ ...await importOriginal<typeof import("../src/api")>(), api: vi.fn() }));
vi.mock("../src/auth", () => ({ useAuth: () => ({ user: viewer }) }));

const date = "2026-01-01T00:00:00Z";
const entry: BookEntry = {
  book: { id: "book", title: "测试书籍", authors: [], description: null, cover_url: "https://example.com/cover.png", ext: {}, has_metadata_source: true, created_by: "owner", created_at: date, series_id: null, volume_no: 0 },
  files: [], series: null,
};
let viewer: User;
let detail: BookEntry;

beforeEach(() => {
  detail = entry;
  viewer = { id: "owner", username: "读者", role: "user", created_at: date };
  vi.resetAllMocks();
  vi.mocked(api).mockImplementation(async (path) => {
    if (path === "/books/book") return detail;
    if (path === "/books/book/refresh") return detail.book;
    if (path === "/files/file/rebuild") return detail.files[0];
    if (path === "/files/file/sessions") return { sessions: [], last_session_id: null };
    if (path === "/plugins") return [];
    if (path === "/books/book/cover") return undefined;
    throw new Error(`Unexpected API call: ${path}`);
  });
});

function page() {
  return render(<ToastProvider><MemoryRouter initialEntries={["/books/book"]}>
    <Routes><Route path="/books/:id" element={<BookDetailPage />} /></Routes>
  </MemoryRouter></ToastProvider>);
}

it("refreshes plugin metadata even when the book has no files", async () => {
  page();
  fireEvent.click(await screen.findByRole("button", { name: "从插件源更新书目信息" }));
  await screen.findByText("书目信息已从插件源更新。");
  expect(api).toHaveBeenCalledWith("/books/book/refresh", { method: "POST" });
});

it("offers only file rebuild for manually entered metadata with plugin content", async () => {
  detail = {
    ...entry, book: { ...entry.book, has_metadata_source: false },
    files: [{ id: "file", book_id: "book", source: "source", external_id: "volume", format: "plugin",
      label: "网络版", owner_id: "owner", visibility: "public", content_mode: "chapters", chapter_count: 2, created_at: date }],
  };
  page();
  const rebuild = await screen.findByRole("button", { name: "重新获取内容" });
  expect(screen.queryByRole("button", { name: "从插件源更新书目信息" })).toBeNull();
  fireEvent.click(rebuild);
  await screen.findByText("已开始后台更新，期间仍可阅读原有内容");
  expect(api).toHaveBeenCalledWith("/files/file/rebuild", { method: "POST" });
});

it("lets the metadata owner upload a file and reloads the stored cover from its fallback", async () => {
  const { container } = page();
  const button = await screen.findByRole("button", { name: "上传封面" });
  const cover = () => container.querySelector(".detail-cover img")!;
  expect(cover().getAttribute("src")).toBe("/api/books/book/cover");
  fireEvent.error(cover());
  expect(cover().getAttribute("src")).toBe(entry.book.cover_url);

  const input = container.querySelector<HTMLInputElement>('input[accept^="image/"]')!;
  const pick = vi.spyOn(input, "click");
  fireEvent.click(button);
  expect(pick).toHaveBeenCalledOnce();
  const file = new File(["image bytes"], "cover.png", { type: "image/png" });
  fireEvent.change(input, { target: { files: [file] } });
  await screen.findByText("封面已更新");
  expect(cover().getAttribute("src")).toBe("/api/books/book/cover?v=1");
  const [, request] = vi.mocked(api).mock.calls.find(([path]) => path === "/books/book/cover")!;
  expect(request?.method).toBe("PUT");
  expect((request?.body as FormData).get("file")).toBe(file);
});

it("hides uploading from non-owners but allows administrators", async () => {
  viewer.id = "other";
  const { unmount } = page();
  await screen.findByRole("heading", { name: "测试书籍" });
  expect(screen.queryByRole("button", { name: "上传封面" })).toBeNull();
  unmount();
  viewer.role = "admin";
  page();
  await screen.findByRole("button", { name: "上传封面" });
});

it("keeps the old cover when the upload fails", async () => {
  const { container } = page();
  await screen.findByRole("button", { name: "上传封面" });
  vi.mocked(api).mockRejectedValueOnce(new ApiError(400, "Error parsing multipart/form-data request"));
  fireEvent.change(container.querySelector('input[accept^="image/"]')!, {
    target: { files: [new File(["image bytes"], "cover.png")] },
  });
  await screen.findByText("Error parsing multipart/form-data request");
  expect(container.querySelector(".detail-cover img")?.getAttribute("src")).toBe("/api/books/book/cover");
  await waitFor(() => expect((screen.getByRole("button", { name: "上传封面" }) as HTMLButtonElement).disabled).toBe(false));
});
