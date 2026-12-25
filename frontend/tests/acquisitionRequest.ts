import { expect } from "vitest";
import type { FileAttachment, FileBookImport, PluginAttachment } from "../src/types";

export async function multipart<T extends FileBookImport | FileAttachment>(body: FormData) {
  expect([...body.keys()].sort()).toEqual(["descriptor", "file"]);
  const descriptor = body.get("descriptor") as Blob;
  expect(descriptor.type).toBe("application/json");
  const text = await new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsText(descriptor);
  });
  return { descriptor: JSON.parse(text) as T, file: body.get("file") as File };
}

export type AttachmentRequest = {
  bookId: string;
  descriptor: PluginAttachment | FileAttachment;
  file?: File;
};

export async function attachmentRequest(path: string, init: RequestInit): Promise<AttachmentRequest> {
  expect(init.method).toBe("POST");
  const match = /^\/books\/([^/]+)\/files$/.exec(path);
  const bookId = decodeURIComponent(match![1]);
  return init.body instanceof FormData ? { bookId, ...await multipart<FileAttachment>(init.body) }
    : { bookId, descriptor: JSON.parse(init.body as string) };
}
