//! Atomic download starts and delivery of persisted content.

use futures_util::future::{FutureExt as _, Shared};
use mandara_core::model::Chapter;
use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Arc, Mutex};
use tokio::sync::{Semaphore, oneshot};

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) enum CacheKey {
    Chapter(String, u32),
    BookFile(String),
    Rebuild(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum DownloadError {
    #[error("content not found")]
    NotFound,
    #[error("content download failed")]
    Failed,
}

#[derive(Debug, Clone)]
pub(super) enum DownloadOutcome {
    Chapter(Chapter),
    // All chapter indices share one immutable whole-book result.
    Book(Arc<[Chapter]>),
    // Rebuild requests return on admission, before the replacement is committed.
    RebuildQueued,
}

impl DownloadOutcome {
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

pub(super) type DownloadResult = Result<DownloadOutcome, DownloadError>;
pub(super) type Completion = Shared<oneshot::Receiver<DownloadResult>>;

pub(crate) struct Downloads {
    in_flight: Mutex<HashMap<CacheKey, Completion>>,
    pub permits: Semaphore,
}

/// Only the writer owns the registration. Publishing a result need not end it:
/// a queued rebuild keeps its key until the background write finishes.
pub(super) struct DownloadWriter {
    downloads: Arc<Downloads>,
    key: CacheKey,
    sender: Option<oneshot::Sender<DownloadResult>>,
}

impl DownloadWriter {
    pub(super) fn publish(&mut self, result: DownloadResult) {
        let sender = self.sender.take().expect("publish only once");
        let _ = sender.send(result);
    }
}

impl Drop for DownloadWriter {
    fn drop(&mut self) {
        self.downloads
            .in_flight
            .lock()
            .expect("downloads poisoned")
            .remove(&self.key);
    }
}

impl Default for Downloads {
    fn default() -> Self {
        Self {
            in_flight: Mutex::new(HashMap::new()),
            permits: Semaphore::new(2),
        }
    }
}

impl Downloads {
    /// Only the first caller gets a writer. Late joiners share the same result
    /// even if it was published before they arrived.
    pub(super) fn join(self: &Arc<Self>, key: CacheKey) -> (Completion, Option<DownloadWriter>) {
        let mut in_flight = self.in_flight.lock().expect("downloads poisoned");
        match in_flight.entry(key) {
            Entry::Vacant(entry) => {
                let (sender, receiver) = oneshot::channel();
                let writer = DownloadWriter {
                    downloads: self.clone(),
                    key: entry.key().clone(),
                    sender: Some(sender),
                };
                (entry.insert(receiver.shared()).clone(), Some(writer))
            }
            Entry::Occupied(entry) => (entry.get().clone(), None),
        }
    }

    pub(super) async fn start_rebuild(self: &Arc<Self>, file_id: &str) -> Option<DownloadWriter> {
        loop {
            let (queued, writer) = self.join(CacheKey::Rebuild(file_id.to_owned()));
            if writer.is_some() {
                return writer;
            }
            if matches!(queued.await, Ok(Ok(DownloadOutcome::RebuildQueued))) {
                return None;
            }
            // Directory validation failed or was canceled before a job was queued.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn content() -> DownloadOutcome {
        DownloadOutcome::Chapter(Chapter {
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
            let single = DownloadOutcome::Chapter(chapter.clone());
            assert_eq!(single.clone().chapter(0).unwrap().content, content);
            assert_eq!(single.chapter(1).unwrap_err(), DownloadError::NotFound);
            let book = DownloadOutcome::Book(vec![chapter].into());
            assert_eq!(book.clone().chapter(0).unwrap().content, content);
            assert_eq!(book.chapter(1).unwrap_err(), DownloadError::NotFound);
        }
    }

    #[tokio::test]
    async fn rebuilds_share_directory_validation_and_release_the_file_on_drop() {
        let downloads = Arc::new(Downloads::default());
        let first = downloads.start_rebuild("file").await.unwrap();
        let mut duplicate = std::pin::pin!(downloads.start_rebuild("file"));
        assert!(futures_util::poll!(&mut duplicate).is_pending());
        let _other = downloads.start_rebuild("other").await.unwrap();
        // Cache fills and explicit rebuilds have different completion semantics.
        let (_, fill) = downloads.join(CacheKey::BookFile("file".into()));
        assert!(fill.is_some());

        // No successful response if the first request exits before queueing.
        drop(first);
        let mut writer = duplicate.await.unwrap();
        let mut waiting = std::pin::pin!(downloads.start_rebuild("file"));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        writer.publish(Ok(DownloadOutcome::RebuildQueued));
        assert!(waiting.await.is_none());
        assert!(downloads.start_rebuild("file").await.is_none());
        drop(writer);
        assert!(downloads.start_rebuild("file").await.is_some());
    }

    #[tokio::test]
    async fn starts_once_and_delivers_content_after_the_cache_write() {
        let downloads = Arc::new(Downloads::default());
        let key = CacheKey::Chapter("file".into(), 0);
        let (first, writer) = downloads.join(key.clone());
        let (mut second, duplicate) = downloads.join(key.clone());
        assert!(duplicate.is_none());
        let (canceled, duplicate) = downloads.join(key);
        assert!(duplicate.is_none());
        drop(canceled);
        assert!(futures_util::poll!(&mut second).is_pending());
        for other in [
            CacheKey::Chapter("file".into(), 1),
            CacheKey::Chapter("other".into(), 0),
            CacheKey::BookFile("file".into()),
        ] {
            let (done, other_writer) = downloads.join(other);
            other_writer.unwrap().publish(Ok(content()));
            done.await.unwrap().unwrap();
        }
        let cache = Arc::new(AtomicUsize::new(0));
        let writer = {
            let cache = cache.clone();
            tokio::spawn(async move {
                cache.store(42, Ordering::Release);
                writer.unwrap().publish(Ok(content()));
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
        assert!(downloads.in_flight.lock().unwrap().is_empty());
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
                let (completed, writer) = downloads.join(key);
                joined.wait().await;
                if let Some(mut writer) = writer {
                    starts.fetch_add(1, Ordering::Relaxed);
                    writer.publish(Ok(content()));
                }
                completed.await.unwrap().unwrap();
            }));
        }
        joined.wait().await;
        for reader in readers {
            reader.await.unwrap();
        }
        assert_eq!(starts.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn failures_notify_waiters_and_a_new_request_can_start() {
        let downloads = Arc::new(Downloads::default());
        let key = CacheKey::BookFile("file".into());
        for error in [DownloadError::NotFound, DownloadError::Failed] {
            let (first, writer) = downloads.join(key.clone());
            let (second, duplicate) = downloads.join(key.clone());
            assert!(duplicate.is_none());
            writer.unwrap().publish(Err(error));
            for waiter in [first, second] {
                assert_eq!(waiter.await.unwrap().unwrap_err(), error);
            }
        }
        let (aborted, writer) = downloads.join(key.clone());
        drop(writer.unwrap());
        assert!(aborted.await.is_err());
        let (retry, writer) = downloads.join(key);
        writer.unwrap().publish(Ok(content()));
        retry.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn whole_book_waiters_select_different_chapters_from_the_same_result() {
        let downloads = Arc::new(Downloads::default());
        let key = CacheKey::BookFile("file".into());
        let (first, writer) = downloads.join(key.clone());
        let (second, duplicate) = downloads.join(key);
        assert!(duplicate.is_none());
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
        writer
            .unwrap()
            .publish(Ok(DownloadOutcome::Book(chapters.clone())));
        let first = first.await.unwrap().unwrap();
        let second = second.await.unwrap().unwrap();
        assert!(matches!(&first,DownloadOutcome::Book(book) if Arc::ptr_eq(book,&chapters)));
        assert!(matches!(&second,DownloadOutcome::Book(book) if Arc::ptr_eq(book,&chapters)));
        assert_eq!(first.clone().chapter(0).unwrap().content, "<p>甲</p>");
        assert_eq!(second.chapter(1).unwrap().content, "<p>乙</p>");
        assert_eq!(first.chapter(2).unwrap_err(), DownloadError::NotFound);
    }
}
