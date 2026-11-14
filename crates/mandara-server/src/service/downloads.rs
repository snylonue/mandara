//! Atomic download starts and delivery of persisted content.

use super::{content::Content, files::FileStorage, plugins::PluginRegistry};
use crate::{db::DieselDb, error::ApiError};
use mandara_core::model::Chapter;
use mandara_core::model::FileMeta;
use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) enum CacheKey {
    Chapter(String, u32),
    BookFile(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum DownloadError {
    #[error("content not found")]
    NotFound,
    #[error("content download failed")]
    Failed,
}

#[derive(Debug, Clone)]
pub(super) enum DownloadedContent {
    Chapter(Chapter),
    // All chapter indices share one immutable whole-book result.
    Book(Arc<[Chapter]>),
}

impl DownloadedContent {
    pub fn chapter(self, idx: u32) -> Result<Chapter, DownloadError> {
        match self {
            Self::Chapter(chapter) if chapter.idx == idx => Ok(chapter),
            Self::Book(chapters) => chapters
                .get(idx as usize)
                .cloned()
                .ok_or(DownloadError::NotFound),
            _ => Err(DownloadError::NotFound),
        }
    }
}

pub(super) type DownloadResult = Result<DownloadedContent, DownloadError>;
type Completion = oneshot::Sender<DownloadResult>;

pub(super) struct Downloads {
    waiters: Mutex<HashMap<CacheKey, Vec<Completion>>>,
    file_gates: Mutex<HashMap<String, Weak<RwLock<()>>>>,
}

impl Default for Downloads {
    fn default() -> Self {
        Self {
            waiters: Mutex::new(HashMap::new()),
            file_gates: Mutex::new(HashMap::new()),
        }
    }
}

impl Downloads {
    fn file_gate(&self, id: &str) -> Arc<RwLock<()>> {
        let mut gates = self.file_gates.lock().expect("file gates poisoned");
        gates.retain(|_, gate| gate.strong_count() != 0);
        if let Some(gate) = gates.get(id).and_then(Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(RwLock::new(()));
        gates.insert(id.to_owned(), Arc::downgrade(&gate));
        gate
    }

    /// Only the first caller starts a writer; all callers receive its result.
    pub fn join(&self, key: CacheKey) -> (oneshot::Receiver<DownloadResult>, bool) {
        let (sender, receiver) = oneshot::channel();
        let mut waiters = self.waiters.lock().expect("download waiters poisoned");
        let start = match waiters.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(vec![sender]);
                true
            }
            Entry::Occupied(mut entry) => {
                entry.get_mut().push(sender);
                false
            }
        };
        (receiver, start)
    }

    /// Deliver content only after its cache write has finished, without holding a lock during I/O.
    pub fn complete(&self, key: &CacheKey, result: DownloadResult) {
        let waiters = self
            .waiters
            .lock()
            .expect("download waiters poisoned")
            .remove(key)
            .unwrap_or_default();
        for waiter in waiters {
            let _ = waiter.send(result.clone());
        }
    }
}

const QUEUE_CAPACITY: usize = 32;
const CONCURRENT_LOADS: usize = 2;
const CONCURRENT_PREFETCHES: usize = 2;

/// Cloneable admission handle; it owns no database, library, or plugin runtime.
#[derive(Clone)]
pub struct DownloadHandle {
    jobs: mpsc::Sender<Job>,
    prefetch: mpsc::Sender<FileMeta>,
    shared: Arc<Downloads>,
}

impl DownloadHandle {
    pub(super) async fn loading(&self, id: &str) -> OwnedRwLockReadGuard<()> {
        self.shared.file_gate(id).read_owned().await
    }

    pub(super) async fn edit_file(&self, id: &str) -> OwnedRwLockWriteGuard<()> {
        self.shared.file_gate(id).write_owned().await
    }

    pub(super) async fn queue(&self, file: FileMeta) -> Result<(), DownloadError> {
        self.prefetch
            .send(file)
            .await
            .map_err(|_| DownloadError::Failed)
    }

    pub(super) async fn chapter(&self, file: FileMeta, idx: u32) -> Result<Chapter, DownloadError> {
        // Reserve before registration: cancelling admission cannot strand a cache key.
        // Sending after registration has no await/cancellation point.
        let permit = self
            .jobs
            .reserve()
            .await
            .map_err(|_| DownloadError::Failed)?;
        let key = if file.content_mode.has_file() {
            CacheKey::BookFile(file.id.clone())
        } else {
            CacheKey::Chapter(file.id.clone(), idx)
        };
        let (completed, start) = self.shared.join(key.clone());
        if start {
            permit.send(Job {
                completion: WriterCompletion {
                    key: Some(key),
                    shared: self.shared.clone(),
                },
                file,
                idx,
            });
        } else {
            drop(permit);
        }
        completed
            .await
            .unwrap_or(Err(DownloadError::Failed))?
            .chapter(idx)
    }

    #[cfg(test)]
    pub(super) fn join(&self, key: CacheKey) -> (oneshot::Receiver<DownloadResult>, bool) {
        self.shared.join(key)
    }

    #[cfg(test)]
    pub(super) fn complete(&self, key: &CacheKey, result: DownloadResult) {
        self.shared.complete(key, result);
    }
}

/// An admitted writer owns completion even if its task panics or its queue is dropped.
struct Job {
    completion: WriterCompletion,
    file: FileMeta,
    idx: u32,
}

struct WriterCompletion {
    key: Option<CacheKey>,
    shared: Arc<Downloads>,
}

impl WriterCompletion {
    fn finish(mut self, result: Result<DownloadedContent, ApiError>) {
        let key = self.key.take().expect("writer completes once");
        let result = result.map_err(|error| {
            if matches!(error, ApiError::NotFound(_)) {
                DownloadError::NotFound
            } else {
                tracing::error!(cache_key = ?key, %error, "content download failed");
                DownloadError::Failed
            }
        });
        // Loaders return only after persistence has succeeded.
        self.shared.complete(&key, result);
    }
}

impl Drop for WriterCompletion {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.shared.complete(&key, Err(DownloadError::Failed));
        }
    }
}

/// Resources with the worker's independent lifetime, shared only by its active loaders.
struct LoadResources {
    db: DieselDb,
    plugins: Arc<PluginRegistry>,
    files: FileStorage,
}

impl LoadResources {
    async fn load(&self, file: &FileMeta, idx: u32) -> Result<DownloadedContent, ApiError> {
        let id = file.id.clone();
        let expected = file.clone();
        let mut conn = self.db.get().await?;
        let current = conn
            .spawn_blocking(move |conn| super::content_rows::file(conn, &id))
            .await?
            .filter(|current| {
                current.source == expected.source
                    && current.external_id == expected.external_id
                    && current.content_mode == expected.content_mode
            })
            .ok_or_else(|| ApiError::not_found("file"))?;
        drop(conn);
        let file = &current;
        let content = Content::new(&self.db, self.plugins.service(&self.db), &self.files);
        if file.content_mode.has_file() {
            content.load_book_file(file).await
        } else {
            content.load_chapter(file, idx).await
        }
    }
}

/// The composition root supervises this task separately from HTTP state.
pub struct DownloadRuntime {
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl DownloadRuntime {
    /// Stop admitting prefetches, drain accepted work, and join every loader.
    /// Running blocking plugin calls are awaited, never treated as abortable.
    pub async fn shutdown(mut self) -> Result<(), tokio::task::JoinError> {
        let _ = self.stop.send(true);
        self.task.take().expect("worker joined once").await
    }
}

impl Drop for DownloadRuntime {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

pub(crate) fn start(
    db: DieselDb,
    plugins: Arc<PluginRegistry>,
    files: FileStorage,
) -> (DownloadHandle, DownloadRuntime) {
    let (jobs_tx, mut jobs_rx) = mpsc::channel::<Job>(QUEUE_CAPACITY);
    let (prefetch_tx, mut prefetch_rx) = mpsc::channel::<FileMeta>(QUEUE_CAPACITY);
    let (stop, mut stopping) = watch::channel(false);
    let handle = DownloadHandle {
        jobs: jobs_tx,
        prefetch: prefetch_tx,
        shared: Arc::new(Downloads::default()),
    };
    let worker_handle = handle.clone();
    let resources = Arc::new(LoadResources { db, plugins, files });
    let task = tokio::spawn(async move {
        let mut loads = JoinSet::new();
        let mut prefetches = JoinSet::new();
        let mut prefetch_ids = HashMap::new();
        let mut jobs_open = true;
        let mut prefetch_open = true;
        let mut shutting_down = false;
        loop {
            if shutting_down && !prefetch_open && prefetches.is_empty() {
                jobs_rx.close();
            }
            if !jobs_open && !prefetch_open && loads.is_empty() && prefetches.is_empty() {
                break;
            }
            tokio::select! {
                _ = stopping.changed(), if !shutting_down => {
                    shutting_down = true;
                    prefetch_rx.close();
                }
                job = jobs_rx.recv(), if jobs_open && loads.len() < CONCURRENT_LOADS => match job {
                    Some(job) => {
                        let resources = resources.clone();
                        loads.spawn(async move {
                            // Keep the lease through persistence and waiter delivery. Refresh
                            // and deletion wait for started loads instead of aborting them.
                            let _loading = job.completion.shared.file_gate(&job.file.id).read_owned().await;
                            let result = resources.load(&job.file, job.idx).await;
                            job.completion.finish(result);
                        });
                    }
                    None => jobs_open = false,
                },
                file = prefetch_rx.recv(), if prefetch_open && prefetches.len() < CONCURRENT_PREFETCHES => match file {
                    Some(file) => {
                        if prefetch_ids.values().any(|id| id == &file.id) { continue; }
                        let id = file.id.clone();
                        let handle = worker_handle.clone();
                        let task = prefetches.spawn(async move {
                            // Sequential, lazy admission avoids a task or queue entry per chapter.
                            for idx in 0..file.chapter_count.max(1) {
                                if let Err(error) = handle.chapter(file.clone(), idx).await
                                    && !matches!(error, DownloadError::NotFound) {
                                    tracing::warn!(file = %file.id, idx, %error, "background chapter download failed");
                                }
                            }
                        });
                        prefetch_ids.insert(task.id(), id);
                    }
                    None => prefetch_open = false,
                },
                result = loads.join_next(), if !loads.is_empty() => {
                    if let Some(Err(error)) = result { tracing::error!(%error, "content writer panicked"); }
                }
                result = prefetches.join_next_with_id(), if !prefetches.is_empty() => {
                    match result.expect("nonempty prefetch set") {
                        Ok((id, ())) => { prefetch_ids.remove(&id); }
                        Err(error) => { prefetch_ids.remove(&error.id()); tracing::error!(%error, "content prefetch panicked"); }
                    }
                }
            }
        }
    });
    (
        handle,
        DownloadRuntime {
            stop,
            task: Some(task),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn panicked_writer_releases_waiters_and_allows_a_new_writer() {
        let shared = Arc::new(Downloads::default());
        let key = CacheKey::Chapter("panic".into(), 0);
        let (completed, start) = shared.join(key.clone());
        assert!(start);
        let completion = WriterCompletion {
            key: Some(key.clone()),
            shared: shared.clone(),
        };
        let writer = tokio::spawn(async move {
            let _completion = completion;
            panic!("simulated writer panic");
        });
        assert!(writer.await.unwrap_err().is_panic());
        assert!(matches!(
            completed.await.unwrap(),
            Err(DownloadError::Failed)
        ));
        let (retry, start) = shared.join(key.clone());
        assert!(start);
        shared.complete(&key, Ok(content()));
        assert!(retry.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn completed_writer_does_not_fail_the_next_generation_of_waiters() {
        let shared = Arc::new(Downloads::default());
        let key = CacheKey::Chapter("reused".into(), 0);
        let (completed, _) = shared.join(key.clone());
        WriterCompletion {
            key: Some(key.clone()),
            shared: shared.clone(),
        }
        .finish(Ok(content()));
        assert!(completed.await.unwrap().is_ok());
        let (mut retry, start) = shared.join(key.clone());
        assert!(start);
        assert!(matches!(
            retry.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        shared.complete(&key, Ok(content()));
        assert!(retry.await.unwrap().is_ok());
    }

    fn content() -> DownloadedContent {
        DownloadedContent::Chapter(Chapter {
            idx: 0,
            title: "第一章".into(),
            content: "<p>内容</p>".into(),
        })
    }

    #[test]
    fn empty_or_blank_content_does_not_make_an_existing_chapter_missing() {
        for content in ["", " \n\t", "<p></p>"] {
            let chapter = Chapter {
                idx: 0,
                title: "第一章".into(),
                content: content.into(),
            };
            let single = DownloadedContent::Chapter(chapter.clone());
            assert_eq!(single.clone().chapter(0).unwrap().content, content);
            assert_eq!(single.chapter(1).unwrap_err(), DownloadError::NotFound);
            let book = DownloadedContent::Book(vec![chapter].into());
            assert_eq!(book.clone().chapter(0).unwrap().content, content);
            assert_eq!(book.chapter(1).unwrap_err(), DownloadError::NotFound);
        }
    }

    #[tokio::test]
    async fn starts_once_and_delivers_content_after_the_cache_write() {
        let downloads = Arc::new(Downloads::default());
        let key = CacheKey::Chapter("file".into(), 0);
        let (first, start) = downloads.join(key.clone());
        assert!(start);
        let (mut second, start) = downloads.join(key.clone());
        assert!(!start);
        let (canceled, start) = downloads.join(key.clone());
        assert!(!start);
        drop(canceled);
        assert!(matches!(
            second.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        for other in [
            CacheKey::Chapter("file".into(), 1),
            CacheKey::Chapter("other".into(), 0),
            CacheKey::BookFile("file".into()),
        ] {
            let (done, start) = downloads.join(other.clone());
            assert!(start);
            downloads.complete(&other, Ok(content()));
            done.await.unwrap().unwrap();
        }
        let cache = Arc::new(AtomicUsize::new(0));
        let writer = {
            let downloads = downloads.clone();
            let cache = cache.clone();
            let key = key.clone();
            tokio::spawn(async move {
                cache.store(42, Ordering::Release);
                downloads.complete(&key, Ok(content()));
            })
        };
        for reader in [first, second] {
            assert_eq!(
                reader.await.unwrap().unwrap().chapter(0).unwrap().content,
                "<p>内容</p>"
            );
            assert_eq!(cache.load(Ordering::Acquire), 42);
        }
        writer.await.unwrap();
        assert!(downloads.waiters.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn concurrent_requests_start_exactly_one_writer() {
        let downloads = Arc::new(Downloads::default());
        let key = CacheKey::Chapter("file".into(), 0);
        let joined = Arc::new(tokio::sync::Barrier::new(17));
        let starts = Arc::new(AtomicUsize::new(0));
        let mut readers = Vec::new();
        for _ in 0..16 {
            let downloads = downloads.clone();
            let key = key.clone();
            let joined = joined.clone();
            let starts = starts.clone();
            readers.push(tokio::spawn(async move {
                let (completed, start) = downloads.join(key);
                if start {
                    starts.fetch_add(1, Ordering::Relaxed);
                }
                joined.wait().await;
                completed.await.unwrap().unwrap();
            }));
        }
        joined.wait().await;
        assert_eq!(starts.load(Ordering::Relaxed), 1);
        downloads.complete(&key, Ok(content()));
        for reader in readers {
            reader.await.unwrap();
        }
    }

    #[tokio::test]
    async fn failures_notify_waiters_and_a_new_request_can_start() {
        let downloads = Downloads::default();
        let key = CacheKey::BookFile("file".into());
        for error in [DownloadError::NotFound, DownloadError::Failed] {
            let (first, start) = downloads.join(key.clone());
            assert!(start);
            let (second, start) = downloads.join(key.clone());
            assert!(!start);
            downloads.complete(&key, Err(error));
            for waiter in [first, second] {
                assert_eq!(waiter.await.unwrap().unwrap_err(), error);
            }
        }
        let (retry, start) = downloads.join(key.clone());
        assert!(start);
        downloads.complete(&key, Ok(content()));
        retry.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn whole_book_waiters_select_different_chapters_from_the_same_result() {
        let downloads = Downloads::default();
        let key = CacheKey::BookFile("file".into());
        let (first, start) = downloads.join(key.clone());
        assert!(start);
        let (second, start) = downloads.join(key.clone());
        assert!(!start);
        let chapters: Arc<[Chapter]> = vec![
            Chapter {
                idx: 0,
                title: "第一章".into(),
                content: "<p>甲</p>".into(),
            },
            Chapter {
                idx: 1,
                title: "第二章".into(),
                content: "<p>乙</p>".into(),
            },
        ]
        .into();
        downloads.complete(&key, Ok(DownloadedContent::Book(chapters.clone())));
        let first = first.await.unwrap().unwrap();
        let second = second.await.unwrap().unwrap();
        assert!(matches!(&first,DownloadedContent::Book(book) if Arc::ptr_eq(book,&chapters)));
        assert!(matches!(&second,DownloadedContent::Book(book) if Arc::ptr_eq(book,&chapters)));
        assert_eq!(first.clone().chapter(0).unwrap().content, "<p>甲</p>");
        assert_eq!(second.chapter(1).unwrap().content, "<p>乙</p>");
        assert_eq!(first.chapter(2).unwrap_err(), DownloadError::NotFound);
    }
}
