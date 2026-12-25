import { api } from "./api";
import type { components } from "./api/schema";
import i18n from "./i18n";
import type {
  BookEntry, FileAttachment, FileBookImport, FileMeta, ManualBookImport,
  PluginAttachment, PluginBookImport, SeriesImportResult,
} from "./types";

// Drafts hold browser files and canonical preview IDs, not catalog records.
export type EditionSource =
  | { kind: "file"; file: File }
  | { kind: "plugin"; source: string; id: string };

function multipart(descriptor: FileBookImport | FileAttachment, file: File): FormData {
  const body = new FormData();
  body.append("descriptor", new Blob([JSON.stringify(descriptor)], { type: "application/json" }), "descriptor.json");
  body.append("file", file);
  return body;
}

export async function importBook(
  ...args: [descriptor: ManualBookImport | PluginBookImport] | [descriptor: FileBookImport, file: File]
): Promise<BookEntry> {
  const body = args.length === 2 ? multipart(...args) : JSON.stringify(args[0]);
  const entry = await api<BookEntry>("/books", { method: "POST", body });
  if (!entry?.book?.id) throw new Error(i18n.t("library.invalidResponse"));
  return entry;
}

export async function attachContent(bookId: string, content: EditionSource, label: string): Promise<FileMeta> {
  const body = content.kind === "file"
    ? multipart({ content: { kind: "file" }, label: label.trim() }, content.file)
    : JSON.stringify({
        content: { kind: "plugin", source: content.source, content_id: content.id },
        label: label.trim(),
      } satisfies PluginAttachment);
  const file = await api<FileMeta>("/books/" + encodeURIComponent(bookId) + "/files", { method: "POST", body });
  if (!file?.id || file.book_id !== bookId) throw new Error(i18n.t("library.invalidResponse"));
  return file;
}

export function importPluginSeries(source: string, seriesId: string, bookIds: string[]): Promise<SeriesImportResult> {
  const request: components["schemas"]["ImportPluginSeries"] = { series_id: seriesId, book_ids: bookIds };
  return api<SeriesImportResult>("/plugins/" + encodeURIComponent(source) + "/series", {
    method: "POST", body: JSON.stringify(request),
  });
}
