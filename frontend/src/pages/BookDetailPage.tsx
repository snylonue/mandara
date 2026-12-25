import { useCallback, useEffect, useRef, useState, type ChangeEvent } from "react";
import { Link, useNavigate, useParams } from "react-router-dom";
import { useTranslation } from "react-i18next";
import { ApiError, api, downloadBinary } from "../api";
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
import { usePluginInstances } from "../components/SourceSearch";
import { AttachContentDialog } from "../components/AttachContentDialog";
import type {
  BookEntry,
  BookMeta,
  CreateShare,
  FileMeta,
  ReadingProgress,
  SeriesBrief,
  SessionsResponse,
  ShareInfo,
} from "../types";

const fmtTime = (s: string) => new Date(s).toLocaleString("zh-CN", { hour12: false });
const fmtPercent = (s: ReadingProgress) => {
  const frac = "fraction" in s.position.in_chapter ? s.position.in_chapter.fraction : 0;
  return `${Math.round(frac * 100)}%`;
};

// Shared file actions and the current reader’s progress.
function FileSection({
  file,
  sourceName,
  onChanged,
  onShare,
}: {
  file: FileMeta;
  sourceName?: string;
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
      await api<FileMeta>(`/files/${file.id}/rebuild`, { method: "POST" });
      toast.push("success", t("book.rebuildContentDone"));
      await onChanged();
    } catch (err) {
      toast.push("error", err instanceof Error ? err.message : t("book.opFailed"));
    }
  }

  const readable = file.chapter_count > 0;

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
        </div>
        <div className="row-actions">
          {readable && (
            <Link className="btn sm primary" to={`/read/${file.id}`}>
              {t("book.read")}
            </Link>
          )}
          <button className="btn sm" onClick={() => void onShare(file.id, "book")}>
            {t("book.share")}
          </button>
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
          <button className="btn sm danger" onClick={() => void deleteFile()}>
            {t("book.delete")}
          </button>
          {(file.source !== "local" || file.original) && (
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
                    <button
                      className="btn link"
                      onClick={() => void onShare(file.id, "session", s.id)}
                    >
                      {t("book.shareProgress")}
                    </button>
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
  const toast = useToast();
  const instances = usePluginInstances();
  const sourceNames = new Map(instances.map(({ id, name }) => [id, name]));
  const [detail, setDetail] = useState<BookEntry | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [share, setShare] = useState<ShareInfo | null>(null);
  const [attachDraft, setAttachDraft] = useState<{ bookId: string } | null>(null);
  const currentId = useRef(id);
  currentId.current = id;
  const [deleting, setDeleting] = useState(false);
  const coverInput = useRef<HTMLInputElement>(null);
  const [coverUploading, setCoverUploading] = useState(false);
  const [coverRevision, setCoverRevision] = useState(0);
  const [shareSelection, setShareSelection] = useState<{ bookId: string; initialFileId?: string } | null>(null);
  const [fileCount409, setFileCount409] = useState<number | null>(null);
  // Extended-metadata edit dialog.
  const [extOpen, setExtOpen] = useState(false);
  const [extDraft, setExtDraft] = useState<ExtRecord>({});
  const [extSaving, setExtSaving] = useState(false);
  const [refreshing, setRefreshing] = useState(false);

  const load = useCallback(async () => {
    if (currentId.current !== id) return;
    setRefreshing(true);
    try {
      const d = await api<BookEntry>(`/books/${id}`);
      if (currentId.current !== id) return;
      setDetail(d);
      setLoadError(null);
    } catch (err) {
      if (currentId.current === id) setLoadError(err instanceof Error ? err.message : t("common.failed"));
    } finally {
      if (currentId.current === id) setRefreshing(false);
    }
  }, [id, t]);

  useEffect(() => {
    setAttachDraft(null);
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

  /** Book links use explicit selection; progress links stay scoped to one file. */
  async function makeShare(fileId: string, kind: "book" | "session", sessionId?: string) {
    if (kind === "book") {
      setShareSelection({ bookId: id, initialFileId: fileId });
      return;
    }
    try {
      const info = await api<ShareInfo>(`/files/${fileId}/shares`, {
        method: "POST",
        body: JSON.stringify({ kind, file_ids: [fileId], session_id: sessionId } satisfies CreateShare),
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
      setSeriesPickId(detail?.book.series_id ?? list[0]?.id ?? "");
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

  async function refreshMetadata() {
    try {
      await api<BookMeta>(`/books/${id}/refresh`, { method: "POST" });
      toast.push("success", t("book.refreshed"));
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
      const patch = extMergePatch(book.ext as ExtRecord, extDraft);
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
  const firstReadable = files.find((f) => f.chapter_count > 0);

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
            {files[0] && (
              <button className="btn ghost" onClick={() => void makeShare(files[0].id, "book")}>
                <IconShare size={14} /> {t("book.shareBookShort")}
              </button>
            )}
            <button className="btn ghost" disabled={coverUploading || deleting}
              onClick={() => coverInput.current?.click()}>
              {t(coverUploading ? "book.uploadingCover" : "book.uploadCover")}
            </button>
            <input ref={coverInput} type="file" hidden accept="image/jpeg,image/png,image/webp,image/gif"
              onChange={(event) => void uploadCover(book.id, event)} />
            {book.has_metadata_source && (
              <button className="btn ghost" disabled={deleting} onClick={() => void refreshMetadata()}>
                <IconRefresh size={14} /> {t("book.refreshFromSource")}
              </button>
            )}
            <button className="btn ghost" onClick={() => void openSeriesDialog()}>
              {t("book.manageSeries")}
            </button>
            <button
              className="btn ghost"
              onClick={() => {
                setExtDraft({ ...book.ext });
                setExtOpen(true);
              }}
            >
              <IconEdit size={14} /> {t("book.editInfo")}
            </button>
            <button
              className="btn ghost danger-text"
              disabled={deleting}
              onClick={() => void deleteMetadata(false)}
            >
              <IconTrash size={14} /> {t("book.deleteMetadata")}
            </button>
        </>}
      />
      {shareSelection && shareSelection.bookId === id && (
        <ShareBookDialog key={`share:${id}`} files={files}
          initialFileId={files.some((file) => file.id === shareSelection.initialFileId) ? shareSelection.initialFileId : undefined}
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
            onChanged={load}
            onShare={makeShare}
          />
        ))}
      </section>

      <section className="detail-section">
        <h2>{t("book.attachTitle")}</h2>
        <button className="btn primary" disabled={refreshing || book.id !== id}
          onClick={() => setAttachDraft({ bookId: book.id })}>
          {t("book.attachOpen")}
        </button>
      </section>
      {attachDraft && attachDraft.bookId === id && <AttachContentDialog
        bookId={attachDraft.bookId} instances={instances} onChanged={load}
        onClose={() => setAttachDraft((prev) => prev === attachDraft ? null : prev)} />}

      {/* Series membership control. */}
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

      {/* Extended metadata edit. */}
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