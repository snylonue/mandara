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
  book: { id: "book", title: "测试书籍", authors: [], description: null, cover_url: "https://example.com/cover.png", ext: {}, created_by: "owner", created_at: date, series_id: null, volume_no: 0 },
  files: [], series: null,
};
let viewer: User;

beforeEach(() => {
  viewer = { id: "owner", username: "读者", role: "user", created_at: date };
  vi.resetAllMocks();
  vi.mocked(api).mockImplementation(async (path) => {
    if (path === "/books/book") return entry;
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
