import { strict as assert } from "node:assert";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import ts from "typescript";

// Compile valid and deliberately invalid uses so both widening and narrowing the API contract fail.
test("API models share canonical schemas and distinguish metadata from summaries", () => {
  const file = fileURLToPath(new URL("api-model-contract.ts", import.meta.url));
  const source = `
    import type { BookEntry, BookMeta, SeriesBrief, SeriesMeta, ValidationErrorResponse, SeriesImportResult,
      FileAttachment, PluginAttachment, FileBookImport, ManualBookImport, PluginBookImport } from "../src/types";
    import type { components, operations } from "../src/api/schema";
    declare const book: BookMeta;
    declare const metadata: SeriesMeta;
    const member: BookEntry = { book, files: [], series: metadata };
    const standalone: BookEntry = { book, files: [], series: null };
    const summary: SeriesBrief = { ...metadata, volume_count: 1 };
    type Import = operations["importBook"]["requestBody"]["content"];
    type Attach = operations["attachFile"]["requestBody"]["content"];
    const acquisition: operations["importBook"]["responses"][201]["content"]["application/json"] = standalone;
    const series: SeriesImportResult = { series: summary, members: [{ external_id: "volume", book_id: book.id }] };
    const imported: operations["importPluginSeries"]["responses"][201]["content"]["application/json"] = series;
    declare const manual: ManualBookImport, plugin: PluginBookImport, file: FileBookImport;
    const local: FileAttachment = {}, remote: PluginAttachment = { content: { source: "demo", content_id: "edition" } };
    const metadataOnly: FileBookImport = {};
    // @ts-expect-error The multipart file is already the metadata source.
    const redundantFile: FileBookImport = { metadata: { kind: "file" } };
    // @ts-expect-error The multipart file supplies the attachment.
    const redundantContent: FileAttachment = { content: { kind: "file" } };
    // @ts-expect-error JSON attachments always reference plugin content.
    const redundantKind: PluginAttachment = { content: { kind: "plugin", source: "demo", content_id: "edition" } };
    const manualImport: Import["application/json"] = manual;
    const pluginImport: Import["application/json"] = plugin;
    const fileImport: Import["multipart/form-data"]["descriptor"] = file;
    const jsonAttachment: Attach["application/json"] = remote;
    const fileAttachment: Attach["multipart/form-data"]["descriptor"] = local;
    // @ts-expect-error A manual book always needs its own title.
    const untitled: ManualBookImport = { metadata: { kind: "manual" } };
    // @ts-expect-error Content references cannot stand in for catalog references.
    const noMetadata: PluginBookImport = { metadata: remote.content, selected_contents: [] };
    // @ts-expect-error Catalog references are not content references.
    const noContent: PluginAttachment = { content: plugin.metadata };
    const status = summary.ext.status;
    // @ts-expect-error Metadata is not a summary: it has no member count.
    const invalidSummary: SeriesBrief = metadata;
    // @ts-expect-error Member metadata does not promise a summary count.
    metadata.volume_count;
    // @ts-expect-error Publication status lives only in ext.
    summary.status;
    declare const wireError: components["responses"]["ValidationError"]["content"]["application/json"];
    const validationError: ValidationErrorResponse = wireError;
    const responseError: typeof wireError = validationError;
    const invalidConfig: ValidationErrorResponse = {
      error: "invalid plugin configuration",
      errors: [{ field: "site-name", message: "required" }],
    };
    // @ts-expect-error Field errors are required in validation responses.
    const missingErrors: ValidationErrorResponse = { error: "invalid plugin configuration" };
  `;
  const options = {
    strict: true,
    noEmit: true,
    skipLibCheck: true,
    types: [],
    target: ts.ScriptTarget.ES2022,
    module: ts.ModuleKind.ESNext,
    moduleResolution: ts.ModuleResolutionKind.Bundler,
  };
  const host = ts.createCompilerHost(options);
  const getSourceFile = host.getSourceFile.bind(host);
  host.getSourceFile = (name, languageVersion, onError, shouldCreateNewSourceFile) =>
    name === file ? ts.createSourceFile(name, source, languageVersion, true) :
      getSourceFile(name, languageVersion, onError, shouldCreateNewSourceFile);
  const program = ts.createProgram([file], options, host);
  const errors = ts.getPreEmitDiagnostics(program);
  assert.equal(errors.length, 0, errors.map((error) =>
    ts.flattenDiagnosticMessageText(error.messageText, "\n")).join("\n"));
});
