// API types — derived from the API contract in
// `../docs/api/openapi.yaml` via openapi-typescript (see `npm run api-types`
// which regenerates `./schema.d.ts`).
//
// Do not hand-mirror backend types here; only re-export convenient aliases
// so pages can use short names.

import type { components } from "./api/schema";

type Schemas = components["schemas"];

export type Health = Schemas["Health"];
export type Role = Schemas["Role"];
export type User = Schemas["User"];
export type AuthResp = Schemas["AuthResponse"];
export type BookMeta = Schemas["BookMeta"];
export type FileMeta = Schemas["FileMeta"];
export type BookEntry = Schemas["BookEntry"];
export type ManualBookImport = Schemas["ManualBookImport"];
export type PluginBookImport = Schemas["PluginBookImport"];
export type FileBookImport = Schemas["FileBookImport"];
export type SeriesImportResult = Schemas["SeriesImportResult"];
export type FileAttachment = Schemas["FileAttachment"];
export type PluginAttachment = Schemas["PluginAttachment"];
export type SeriesMeta = Schemas["SeriesMeta"];
export type SeriesBrief = Schemas["SeriesBrief"];
export type SeriesDetail = Schemas["SeriesDetail"];
export type FileDetail = Schemas["FileDetail"];
export type ChapterMeta = Schemas["ChapterMeta"];
export type TocNode = Schemas["TocNode"];
export type Chapter = Schemas["Chapter"];
export type Position = Schemas["Position"];
export type ReadingSession = Schemas["ReadingSession"];
export type ReadingProgress = Schemas["ReadingProgress"];
export type SessionList = ReadingProgress[];
export type SessionsResponse = Schemas["SessionsResponse"];
export type CreateShare = Schemas["CreateShare"];
export type ShareKind = Schemas["ShareKind"];
export type ShareInfo = Schemas["ShareResponse"];
export type ShareBookView = Schemas["ShareBookView"];
export type ShareFileView = Schemas["ShareFileView"];
export type ShareSessionView = Schemas["ShareSessionView"];
export type ShareView = Schemas["ShareView"];
export type ShareBookResponse = Schemas["ShareBookResponse"];
export type PluginInstance = Schemas["PluginInstance"];
export type PluginInstanceInUse = Schemas["PluginInstanceInUse"];
export type LoadedPluginInstance = PluginInstance & {
  metadata: Extract<PluginInstance["metadata"], { status: "loaded" }>;
};
export type PluginContentOption = Schemas["PluginContentOption"];
export type PluginContentPreview = Schemas["PluginContentPreview"];
export type PluginSearchItem = Schemas["PluginSearchItem"];
export type PluginSearchResponse = Schemas["PluginSearchResponse"];
export type PluginSeriesLookupResponse = Schemas["PluginSeriesLookupResponse"];
export type ConfigField = Schemas["ConfigField"];
export type ConfigSchema = Schemas["ConfigSchema"];
export type ConfigError = Schemas["ConfigError"];
export type ValidationErrorResponse = Schemas["ValidationErrorResponse"];
export type BookExt = Schemas["BookExt"];
export type SeriesExt = Schemas["SeriesExt"];
