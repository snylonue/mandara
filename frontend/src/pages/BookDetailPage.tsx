import { useCallback, useEffect, useRef, useState, type ChangeEvent } from "react";
import { Link, useNavigate, useParams } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { ApiError, api, downloadBinary } from "../api";
import { useAuth } from "../auth";
import { BookHero } from "../components/BookHero";
import { ShareBookDialog } from "../components/ShareBookDialog";
import {
  IconArrowLeft,
  IconEdit,
  IconLayers,
  IconRefresh,
  IconShare,
  IconTrash,
} from "../components/icons";
import { Modal } from "../components/Modal";
import { ExtMetaForm, extMergePatch, type ExtRecord } from "../components/ExtMetaForm";
import { useToast } from "../components/toast";
import {
  SourceSearchPane,
  usePluginInstances,
  type SourcePick,
} from "../components/SourceSearch";
import type {
  AcquireResult,
  BookEntry,
  BookMeta,
  FileMeta,
  ReadingProgress,
  SeriesBrief,
  SessionsResponse,
  ShareInfo,
  Visibility,
} from "../types";

const fmtTime = (s: string) => new Date(s).toLocaleString("zh-CN", { hour12: false });
const fmtPercent = (s: ReadingProgress) => {
  const frac = "fraction" in s.position.in_chapter ? s.position.in_chapter.fraction : 0;
  return `${Math.round(frac * 100)}%`;
};

/// One file row: actions per file (read, visibility toggle, share, delete)
/// plus its sessions. Visibility/delete require ownership or admin; sharing
/// also allows ownerless public catalogs, but never other users' uploads.
function FileSection({
  file,
  sourceName,
  canManage,
  onChanged,
  onShare,
}: {
  file: FileMeta;
  sourceName?: string;
  canManage: boolean;
  onChanged: () => Promise<void>;
  onShare: (fileId: string, kind: "book" | "session", sessionId?: string) => Promise<void>;
}) {
  const { t } = useTranslation();
  const toast = useToast();
  const [sessions, setSessions] = useState<ReadingProgress[]>([]);

  const loadSessions = useCallback(async () => {
    try {
      const s = await api<SessionsResponse>(`/files/${file.id}/sessions`);
      setSessions(s.sessions);
    } catch {
      setSessions([]);
    }
  }, [file.id]);

  useEffect(() => {
    void loadSessions();
  }, [loadSessions]);

  async function toggleVisibility() {
    const next: Visibility = file.visibility === "public" ? "private" : "public";
    try {
      await api<FileMeta>(`/files/${file.id}`, {
        method: "PATCH",
        body: JSON.stringify({ visibility: next }),
      });
      await onChanged();
    } catch (err) {
      toast.push("error", err instanceof Error ? err.message : t("book.opFailed"));
    }
  }

  async function deleteFile() {
    if (!window.confirm(t("book.confirmDeleteFile", { label: file.label || file.format }))) return;
    try {
      await api(`/files/${file.id}`, { method: "DELETE" });
      await onChanged();
    } catch (err) {
      toast.push("error", err instanceof Error ? err.message : t("book.deleteFailed"));
    }
  }

  async function rebuildContent() {
    try {
      await api<FileMeta>(`/files/${file.id}/rematerialize`, { method: "POST" });
      toast.push("success", t("book.rebuildContentDone"));
      await onChanged();
    } catch (err) {
      toast.push("error", err instanceof Error ? err.message : t("book.opFailed"));
    }
  }

  const readable = file.chapter_count > 0;
  const canShare = canManage || (file.visibility === "public" && file.owner_id === null);

  return (
    <div className="file-card">
      <div className="file-head">
        <div className="file-title">
          <Link to={`/read/${file.id}`} className="file-label">
            {file.label || file.format}
          </Link>
          <span className={`fmt-badge fmt-${file.format}`}>{file.format}</span>
          {file.source !== "local" && (
            <span className="tag" title={t("book.contentSourceLine", { source: sourceName || file.label || t("book.pluginTag"), external: file.external_id })}>
              {t("book.pluginTag")}
            </span>
          )}
          <span className={`tag ${file.visibility === "public" ? "tag-public" : ""}`}>
            {file.visibility === "public" ? t("book.publicTag") : t("book.privateTag")}
          </span>
        </div>
        <div className="row-actions">
          {readable && (
            <Link className="btn sm primary" to={`/read/${file.id}`}>
              {t("book.read")}
            </Link>
          )}
          {canShare && <button className="btn sm" onClick={() => void onShare(file.id, "book")}>
            {t("book.share")}
          </button>}
          {file.original && (
            <button
              className="btn sm"
              title={t("book.downloadOriginal")}
              onClick={() =>
                void downloadBinary(
                  `/files/${file.id}/download`,
                  `${file.label || file.format}.${file.original!.ext}`,
                ).catch((err) =>
                  toast.push("error", err instanceof Error ? err.message : t("book.opFailed")),
                )
              }
            >
              {t("book.download")}
            </button>
          )}
          {canManage && (
            <>
              {file.source === "local" && <button className="btn sm" onClick={() => void toggleVisibility()}>
                {file.visibility === "public" ? t("book.setPrivate") : t("book.setPublic")}
              </button>}
              <button className="btn sm danger" onClick={() => void deleteFile()}>
                {t("book.delete")}
              </button>
            </>
          )}
          {canManage && file.source !== "local" && (
            <button
              className="btn sm"
              title={t("book.rebuildContentHint")}
              onClick={() => void rebuildContent()}
            >
              {t("book.rebuildContent")}
            </button>
          )}
        </div>
      </div>
      {!canManage && file.source === "local" && (
        <div className="hint file-sub">{t("book.othersUpload")}</div>
      )}
      <div className="hint file-sub">
        {t("book.uploadedAt", { count: file.chapter_count, time: fmtTime(file.created_at) })}
      </div>
      {sessions.length > 0 && (
        <table className="sessions">
          <thead>
            <tr>
              <th>{t("book.sessions")}</th>
              <th>{t("book.sessionProgress")}</th>
              <th>{t("book.sessionUpdated")}</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {sessions.map((s) => {
              return (
                <tr key={s.id}>
                  <td>
                    <Link to={`/read/${file.id}?session=${s.session_id}`} className="strong">
                      {s.label}
                    </Link>
                  </td>
                  <td>
                    {t("book.sessionProgressAt", {
                      chapter: s.position.chapter_idx + 1,
                      percent: fmtPercent(s),
                    })}
                  </td>
                  <td className="hint">{fmtTime(s.updated_at)}</td>
                  <td className="row-actions">
                    {canShare && <button
                      className="btn link"
                      onClick={() => void onShare(file.id, "session", s.id)}
                    >
                      {t("book.shareProgress")}
                    </button>}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
    </div>
  );
}

export function BookDetailPage() {
  const { id = "" } = useParams();
  const navigate = useNavigate();
  const { t } = useTranslation();
  const { user } = useAuth();
  const toast = useToast();
  const instances = usePluginInstances();
  const sourceNames = new Map(instances.map(({ id, name }) => [id, name]));
  const [detail, setDetail] = useState<BookEntry | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [share, setShare] = useState<ShareInfo | null>(null);
  const [attachLabel, setAttachLabel] = useState("");
  const [attachVisibility, setAttachVisibility] = useState<Visibility>("private");
  const [attaching, setAttaching] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const coverInput = useRef<HTMLInputElement>(null);
  const [coverUploading, setCoverUploading] = useState(false);
  const [coverRevision, setCoverRevision] = useState(0);
  const [shareSelection, setShareSelection] = useState<{ bookId: string; initialFileId?: string } | null>(null);
  const [fileCount409, setFileCount409] = useState<number | null>(null);
  // Extended-metadata edit dialog (creator/admin).
  const [extOpen, setExtOpen] = useState(false);
  const [extDraft, setExtDraft] = useState<ExtRecord>({});
  const [extSaving, setExtSaving] = useState(false);
  const attachRef = { current: null as HTMLInputElement | null };
  // Unified "add a file to this book" dialog: upload tab + plugin tab.
  const [attachOpen, setAttachOpen] = useState(false);
  const [attachTab, setAttachTab] = useState<"upload" | "plugin">("upload");
  const [attachPluginPick, setAttachPluginPick] = useState<SourcePick | null>(null);
  const [attachBusy, setAttachBusy] = useState(false);

  const load = useCallback(async () => {
    try {
      const d = await api<BookEntry>(`/books/${id}`);
      setDetail(d);
      setLoadError(null);
    } catch (err) {
      setLoadError(err instanceof Error ? err.message : t("common.failed"));
    }
  }, [id, t]);

  useEffect(() => {
    setShareSelection(null);
    setShare(null);
    void load();
  }, [load]);

  async function uploadCover(bookId: string, e: ChangeEvent<HTMLInputElement>) {
    const file = e.currentTarget.files?.[0];
    e.currentTarget.value = "";
    if (!file || coverUploading) return;
    setCoverUploading(true);
    try {
      const form = new FormData();
      form.append("file", file);
      await api<void>(`/books/${bookId}/cover`, { method: "PUT", body: form });
      setCoverRevision((revision) => revision + 1);
      toast.push("success", t("book.coverUploaded"));
    } catch (err) {
      toast.push("error", err instanceof Error ? err.message : t("book.coverUploadFailed"));
    } finally {
      setCoverUploading(false);
    }
  }

  async function attach(e: ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    if (!file) return;
    setAttaching(true);
    try {
      const form = new FormData();
      form.append("file", file);
      form.append("visibility", attachVisibility);
      if (attachLabel.trim()) form.append("label", attachLabel.trim());
      await api<FileMeta>(`/books/${id}/files`, { method: "POST", body: form });
      setAttachLabel("");
      await load();
    } catch (err) {
      toast.push("error", err instanceof Error ? err.message : t("book.attachFailed"));
    } finally {
      setAttaching(false);
      if (attachRef.current) attachRef.current.value = "";
    }
  }

  /** Attach a plugin book's content to this metadata entry. The unified
   *  acquisition endpoint handles `book_id` (attach) + plugin content. */
  async function attachPlugin(pick: SourcePick) {
    setAttachBusy(true);
    try {
      const form = new FormData();
      form.append("book_id", id);
      form.append("plugin_source", pick.instance.id);
      form.append("plugin_book_id", pick.item.id);
      form.append("visibility", "public");
      if (attachLabel.trim()) form.append("label", attachLabel.trim());
      const result = await api<AcquireResult>("/books", { method: "POST", body: form });
      const file = result.books[0]?.files[0];
      if (!file) throw new Error(t("book.attachNoFile"));
      setAttachLabel("");
      setAttachPluginPick(null);
      toast.push("success", t("book.attachedPlugin", { title: pick.item.title }));
      await load();
    } catch (err) {
      toast.push("error", err instanceof Error ? err.message : t("book.attachFailed"));
    } finally {
      setAttachBusy(false);
    }
  }

  function closeAttachDialog() {
    setAttachOpen(false);
    setAttachPluginPick(null);
    setAttachTab("upload");
  }

  /** Book links use explicit selection; progress links stay scoped to one file. */
  async function makeShare(fileId: string, kind: "book" | "session", sessionId?: string) {
    if (kind === "book") {
      setShareSelection({ bookId: id, initialFileId: fileId });
      return;
    }
    try {
      const info = await api<ShareInfo>(`/files/${fileId}/shares`, {
        method: "POST",
        body: JSON.stringify({ kind, session_id: sessionId }),
      });
      setShare(info);
    } catch (err) {
      toast.push("error", err instanceof Error ? err.message : t("common.failed_verb"));
    }
  }

  // Series membership (assign / move / unassign).
  const [seriesOpen, setSeriesOpen] = useState(false);
  const [seriesList, setSeriesList] = useState<SeriesBrief[]>([]);
  const [seriesPickId, setSeriesPickId] = useState("");
  const [seriesVolume, setSeriesVolume] = useState("");
  const [seriesError, setSeriesError] = useState<string | null>(null);
  const [seriesSaving, setSeriesSaving] = useState(false);

  async function openSeriesDialog() {
    setSeriesError(null);
    setSeriesVolume("");
    try {
      const list = await api<SeriesBrief[]>("/series");
      // Prefer the book's current series; else the first manageable one.
      setSeriesList(list);
      setSeriesPickId(detail?.book.series_id ?? list.find((s) => s.created_by === user?.id)?.id ?? "");
      setSeriesOpen(true);
    } catch (err) {
      toast.push("error", err instanceof Error ? err.message : t("common.failed"));
    }
  }

  async function saveSeries() {
    const book = detail?.book;
    if (!book) return;
    setSeriesSaving(true);
    setSeriesError(null);
    try {
      const body: Record<string, unknown> = {};
      if (seriesPickId) {
        body.series_id = seriesPickId;
        if (seriesVolume.trim()) body.volume_no = Number(seriesVolume.trim());
      } else {
        body.series_id = null;
      }
      await api<BookMeta>(`/books/${book.id}`, { method: "PATCH", body: JSON.stringify(body) });
      setSeriesOpen(false);
      toast.push("success", t("book.seriesSaved"));
      await load();
    } catch (err) {
      setSeriesError(err instanceof Error ? err.message : t("common.failed_verb"));
    } finally {
      setSeriesSaving(false);
    }
  }

  /** Refresh metadata and queue full rebuilds of eligible chapter files. */
  async function refreshFromSource() {
    try {
      await api<BookMeta>(`/books/${id}/refresh`, { method: "POST" });
      toast.push("success", t(rebuildsChapters ? "book.refreshRebuilding" : "book.refreshed"));
      await load();
    } catch (err) {
      toast.push("error", err instanceof Error ? err.message : t("book.opFailed"));
    }
  }

  /** Save the extended-metadata edit (merge-patch: null clears a key). */
  async function saveExt() {
    const book = detail?.book;
    if (!book) return;
    setExtSaving(true);
    try {
      const patch = extMergePatch((book.ext ?? {}) as ExtRecord, extDraft);
      if (patch) {
        await api<BookMeta>(`/books/${book.id}`, {
          method: "PATCH",
          body: JSON.stringify({ ext: patch }),
        });
      }
      setExtOpen(false);
      toast.push("success", t("book.extSaved"));
      await load();
    } catch (err) {
      toast.push("error", err instanceof Error ? err.message : t("book.opFailed"));
    } finally {
      setExtSaving(false);
    }
  }

  /**
   * Delete the metadata entry only. Metadata deletion never cascades into
   * files: while files remain the server answers 409, and the caller may
   * then delete the files explicitly first (`withFiles`).
   */
  async function deleteMetadata(withFiles: boolean) {
    const book = detail?.book;
    if (!book) return;
    if (!window.confirm(t("book.confirmDeleteMetadata", { title: book.title }))) return;
    setDeleting(true);
    setFileCount409(null);
    try {
      if (withFiles && detail) {
        // Delete the files one by one (they are independent resources).
        // A 404 mid-loop (file already gone) is not fatal: keep going
        // with the remaining files instead of aborting the whole delete.
        for (const f of detail.files) {
          try {
            await api(`/files/${f.id}`, { method: "DELETE" });
          } catch (e) {
            if (e instanceof ApiError && e.status === 404) continue;
            throw e;
          }
        }
        await load();
      }
      await api(`/books/${id}`, { method: "DELETE" });
      navigate("/");
    } catch (err) {
      if (err instanceof ApiError && err.status === 409) {
        const files = (err.details as { files?: string[] } | undefined)?.files ?? [];
        setFileCount409(files.length || null);
        toast.push("warning", err.message);
      } else {
        toast.push("error", err instanceof Error ? err.message : t("book.opFailed"));
      }
    } finally {
      setDeleting(false);
    }
  }

  if (loadError)
    return (
      <div>
        <div className="error">{loadError}</div>
        <Link to="/" className="btn link">
          {t("common.backToShelf")}
        </Link>
      </div>
    );
  if (!detail) return <div className="page-loading">{t("common.loading")}</div>;
  const { book, files } = detail;
  const canManage = user !== null && (user.role === "admin" || book.created_by === user.id);
  const pluginBacked = files.some((f) => f.source !== "local");
  const rebuildsChapters = files.some((f) =>
    f.source !== "local" && f.content_mode === "chapters" &&
    (user?.role === "admin" || f.owner_id === user?.id),
  );
  const firstReadable = files.find((f) => f.chapter_count > 0);
  const shareableFiles = files.filter((file) => user && (user.role === "admin" || file.owner_id === user.id || (file.visibility === "public" && file.owner_id === null)));

  return (
    <div className="book-detail">
      <div className="page-back">
        <Link to="/" className="btn link">
          <IconArrowLeft size={14} /> {t("common.backToShelf")}
        </Link>
      </div>

      <BookHero key={book.id} book={book} fileCount={files.length} coverRevision={coverRevision}
        series={<>
          {(detail.series || book.volume_no > 0) && (
            <div>
              {detail.series ? (
                <Link className="tag lg" to={`/series/${detail.series.id}`}>
                  <IconLayers size={13} />
                  <span>{t("book.seriesLine", {
                    title: detail.series.title,
                    volume: book.volume_no,
                  })}</span>
                </Link>
              ) : (
                <span className="tag lg">第{book.volume_no}卷</span>
              )}
            </div>
          )}
        </>}
        actions={<>
            {firstReadable && (
              <button
                className="btn primary"
                onClick={() => navigate(`/read/${firstReadable.id}`)}
              >
                {t("book.startReading")}
              </button>
            )}
            {shareableFiles[0] && (
              <button className="btn ghost" onClick={() => void makeShare(shareableFiles[0].id, "book")}>
                <IconShare size={14} /> {t("book.shareBookShort")}
              </button>
            )}
            {canManage && (
              <>
                <button className="btn ghost" disabled={coverUploading || deleting}
                  onClick={() => coverInput.current?.click()}>
                  {t(coverUploading ? "book.uploadingCover" : "book.uploadCover")}
                </button>
                <input ref={coverInput} type="file" hidden accept="image/jpeg,image/png,image/webp,image/gif"
                  onChange={(event) => void uploadCover(book.id, event)} />
              </>
            )}
            {canManage && pluginBacked && (
              <button className="btn ghost" disabled={deleting} onClick={() => void refreshFromSource()}>
                <IconRefresh size={14} /> {t(rebuildsChapters ? "book.refreshWithChapters" : "book.refreshFromSource")}
              </button>
            )}
            {canManage && (
              <button className="btn ghost" onClick={() => void openSeriesDialog()}>
                {t("book.manageSeries")}
              </button>
            )}
            {canManage && (
              <button
                className="btn ghost"
                onClick={() => {
                  setExtDraft({ ...(book.ext ?? {}) });
                  setExtOpen(true);
                }}
              >
                <IconEdit size={14} /> {t("book.editInfo")}
              </button>
            )}
            {canManage && (
              <button
                className="btn ghost danger-text"
                disabled={deleting}
                onClick={() => void deleteMetadata(false)}
              >
                <IconTrash size={14} /> {t("book.deleteMetadata")}
              </button>
            )}
        </>}
      />
      {shareSelection && shareSelection.bookId === id && (
        <ShareBookDialog key={`share:${id}`} files={shareableFiles}
          initialFileId={shareableFiles.some((file) => file.id === shareSelection.initialFileId) ? shareSelection.initialFileId : undefined}
          onClose={() => setShareSelection(null)}
          onCreated={(info) => { setShare(info); setShareSelection(null); }}
        />
      )}
      {share && (
        <div className="share-box">
          <span className="tag">
            {share.kind === "book" ? t("book.shareBookTag") : t("book.shareSessionTag")}
            {t("book.shareTag")}
          </span>
          <code>{share.url}</code>
          <button
            className="btn sm"
            onClick={() => void navigator.clipboard?.writeText(`${location.origin}${share.url}`)}
          >
            {t("book.copy")}
          </button>
        </div>
      )}
      {fileCount409 !== null && (
        <div className="error">
          <p className="hint">{t("book.metadataHasFiles", { count: fileCount409 })}</p>
          <button
            className="btn danger"
            disabled={deleting}
            onClick={() => void deleteMetadata(true)}
          >
            {t("book.deleteMetadataAndFiles")}
          </button>
        </div>
      )}

      <section className="detail-section">
        <h2>
          {t("book.filesTitle", { count: files.length })}
        </h2>
        {files.length === 0 && <p className="hint">{t("book.noFiles")}</p>}
        {files.map((f) => (
          <FileSection
            key={f.id}
            file={f}
            sourceName={sourceNames.get(f.source)}
            canManage={user !== null && (user.role === "admin" || f.owner_id === user.id)}
            onChanged={load}
            onShare={makeShare}
          />
        ))}
      </section>

      <section className="detail-section">
        <h2>{t("book.attachTitle")}</h2>
        <div className="panel-box">
          <div className="inline-form">
            <input
              placeholder={t("book.attachPlaceholder")}
              value={attachLabel}
              onChange={(e) => setAttachLabel(e.target.value)}
            />
            <button className="btn primary" onClick={() => setAttachOpen(true)}>
              {t("book.attachOpen")}
            </button>
            <input
              ref={(el) => {
                attachRef.current = el;
              }}
              type="file"
              accept=".epub,.txt,.text"
              hidden
              onChange={attach}
            />
          </div>
        </div>
      </section>

      {/* Unified attach dialog: upload a file or pull content from a
          plugin source (metadata stays on this book). */}
      <Modal
        open={attachOpen}
        onClose={closeAttachDialog}
        title={t("book.attachTitle")}
        wide
      >
        <div className="row">
          <label className="radio">
            <input
              type="radio"
              checked={attachTab === "upload"}
              onChange={() => setAttachTab("upload")}
            />
            {t("library.tabUpload")}
          </label>
          <label className="radio">
            <input
              type="radio"
              checked={attachTab === "plugin"}
              onChange={() => setAttachTab("plugin")}
            />
            {t("library.tabPlugin")}
          </label>
        </div>

        {attachTab === "upload" && (
          <div className="field">
            <p className="hint">{t("book.attachUploadHint")}</p>
            <select aria-label={t("book.attachVisibility")} value={attachVisibility}
              onChange={(e) => setAttachVisibility(e.target.value as Visibility)}>
              <option value="private">{t("book.privateTag")}</option>
              <option value="public">{t("book.publicTag")}</option>
            </select>
            <button
              className="file-picker"
              disabled={attaching}
              onClick={() => attachRef.current?.click()}
            >
              {attaching ? t("library.uploading") : t("book.attach")}
            </button>
            <input
              ref={(el) => {
                attachRef.current = el;
              }}
              type="file"
              accept=".epub,.txt,.text"
              hidden
              onChange={(e) => {
                void attach(e);
                setAttachOpen(false);
              }}
            />
          </div>
        )}

        {attachTab === "plugin" && (
          <div className="field">
            <p className="hint">{t("library.pluginPublicOnly")}</p>
            <SourceSearchPane
              purpose="content"
              instances={instances}
              filter={(i) =>
                i.enabled &&
                (i.metadata.capabilities.includes("content") ||
                  i.metadata.capabilities.includes("book-file"))
              }
              pickLabel={() => t("book.useAsContentSource")}
              onPick={(pick) => {
                setAttachPluginPick(pick);
              }}
              onClear={() => setAttachPluginPick(null)}
            />
            {attachPluginPick && (
              <p className="hint">
                {t("book.attachPluginPicked", {
                  title: attachPluginPick.item.title,
                  plugin: attachPluginPick.instance.name,
                })}
              </p>
            )}
          </div>
        )}

        <div className="modal-actions">
          <button onClick={closeAttachDialog}>{t("library.cancel")}</button>
          <button
            className="btn primary"
            disabled={!attachPluginPick || attachBusy}
            onClick={() => attachPluginPick && void attachPlugin(attachPluginPick)}
          >
            {attachBusy ? t("library.uploading") : t("book.attachConfirm")}
          </button>
        </div>
      </Modal>

      {/* Series membership control (creator/admin of the book). */}
      <Modal
        open={seriesOpen}
        onClose={() => setSeriesOpen(false)}
        title={t("book.seriesTitle")}
      >
        <div className="field">
          <select
            value={seriesPickId}
            onChange={(e) => setSeriesPickId(e.target.value)}
            aria-label={t("book.seriesLabel")}
          >
            <option value="">{t("book.seriesNone")}</option>
            {seriesList.map((s) => (
              <option key={s.id} value={s.id}>
                {s.title}
              </option>
            ))}
          </select>
          <input
            type="number"
            min={1}
            placeholder={t("book.seriesVolumePlaceholder")}
            value={seriesVolume}
            onChange={(e) => setSeriesVolume(e.target.value)}
            disabled={!seriesPickId}
          />
          <p className="hint">{t("book.seriesHint")}</p>
        </div>
        {seriesError && <div className="error">{seriesError}</div>}
        <div className="modal-actions">
          <button onClick={() => setSeriesOpen(false)}>{t("library.cancel")}</button>
          <button className="btn primary" disabled={seriesSaving} onClick={() => void saveSeries()}>
            {seriesSaving ? t("library.uploading") : t("series.save")}
          </button>
        </div>
      </Modal>

      {/* Extended metadata edit (creator/admin). */}
      <Modal open={extOpen} onClose={() => setExtOpen(false)} title={t("book.editInfoTitle")}>
        <ExtMetaForm kind="book" value={extDraft} onChange={setExtDraft} />
        <div className="modal-actions">
          <button onClick={() => setExtOpen(false)}>{t("library.cancel")}</button>
          <button className="btn primary" disabled={extSaving} onClick={() => void saveExt()}>
            {extSaving ? t("library.uploading") : t("series.save")}
          </button>
        </div>
      </Modal>
    </div>
  );
}