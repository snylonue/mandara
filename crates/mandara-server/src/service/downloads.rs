//! Atomic download starts and delivery of persisted content.

use mandara_core::model::Chapter;
use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Arc, Mutex};
use tokio::sync::{Semaphore, oneshot, watch};

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) enum CacheKey {
    Chapter(String, u32),
    File(String),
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
pub(super) type Completion = oneshot::Receiver<DownloadResult>;
type Waiter = oneshot::Sender<DownloadResult>;

struct Flight {
    queued: watch::Receiver<bool>,
    waiters: Vec<Waiter>,
}

pub(crate) struct Downloads {
    in_flight: Mutex<HashMap<CacheKey, Flight>>,
    pub permits: Semaphore,
}

/// The writer owns the registration until it publishes content or exits.
pub(super) struct DownloadWriter {
    downloads: Arc<Downloads>,
    key: Option<CacheKey>,
    queued: watch::Sender<bool>,
}

impl DownloadWriter {
    /// Only an actual download can satisfy a caller that requested fresh content.
    pub(super) fn mark_queued(&self) {
        self.queued.send_replace(true);
    }

    fn unregister(&mut self) -> Vec<Waiter> {
        // Never remove a subsequent writer's registration on drop after publish.
        let Some(key) = self.key.take() else {
            return Vec::new();
        };
        self.downloads
            .in_flight
            .lock()
            .expect("downloads poisoned")
            .remove(&key)
            .expect("writer owns its registration")
            .waiters
    }

    pub(super) fn publish(mut self, result: DownloadResult) {
        for waiter in self.unregister() {
            let _ = waiter.send(result.clone());
        }
    }
}

impl Drop for DownloadWriter {
    fn drop(&mut self) {
        self.unregister();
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
    pub(super) async fn permit(&self) -> tokio::sync::SemaphorePermit<'_> {
        self.permits
            .acquire()
            .await
            .expect("download limiter stays open")
    }

    fn register(
        self: &Arc<Self>,
        key: CacheKey,
        waiter: Option<Waiter>,
    ) -> Result<DownloadWriter, watch::Receiver<bool>> {
        let mut in_flight = self.in_flight.lock().expect("downloads poisoned");
        match in_flight.entry(key) {
            Entry::Vacant(entry) => {
                let key = entry.key().clone();
                let (sender, queued) = watch::channel(false);
                entry.insert(Flight {
                    queued,
                    waiters: waiter.into_iter().collect(),
                });
                Ok(DownloadWriter {
                    downloads: self.clone(),
                    key: Some(key),
                    queued: sender,
                })
            }
            Entry::Occupied(mut entry) => {
                entry.get_mut().waiters.extend(waiter);
                Err(entry.get().queued.clone())
            }
        }
    }

    /// Wait for admission, not content. If preparation failed or a cache recheck
    /// satisfied the readers without queuing a download, try to claim the key again.
    pub(super) async fn join(self: &Arc<Self>, key: CacheKey) -> Option<DownloadWriter> {
        loop {
            let mut queued = match self.register(key.clone(), None) {
                Ok(writer) => return Some(writer),
                Err(queued) => queued,
            };
            if queued.wait_for(|ready| *ready).await.is_ok() {
                return None;
            }
        }
    }

    pub(super) fn subscribe(
        self: &Arc<Self>,
        key: CacheKey,
    ) -> (Completion, Option<DownloadWriter>) {
        let (sender, receiver) = oneshot::channel();
        (receiver, self.register(key, Some(sender)).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
    async fn joins_wait_only_for_admission_and_share_the_file_with_readers() {
        let downloads = Arc::new(Downloads::default());
        let key = CacheKey::File("file".into());
        let writer = downloads.join(key.clone()).await.unwrap();
        let mut join = std::pin::pin!(downloads.join(key.clone()));
        assert!(futures_util::poll!(&mut join).is_pending());
        assert!(
            downloads
                .join(CacheKey::File("other".into()))
                .await
                .is_some()
        );
        writer.mark_queued();
        assert!(join.await.is_none());
        assert!(downloads.join(key.clone()).await.is_none());
        assert!(downloads.in_flight.lock().unwrap()[&key].waiters.is_empty());
        let (reader, duplicate) = downloads.subscribe(key.clone());
        assert!(duplicate.is_none());
        drop(writer);
        assert!(reader.await.is_err());
        assert!(downloads.join(key).await.is_some());
    }

    #[tokio::test]
    async fn a_cache_hit_or_cancelled_preparation_does_not_consume_a_fresh_request() {
        let downloads = Arc::new(Downloads::default());
        let key = CacheKey::File("file".into());
        let (reader, writer) = downloads.subscribe(key.clone());
        let mut first = std::pin::pin!(downloads.join(key.clone()));
        assert!(futures_util::poll!(&mut first).is_pending());
        writer.unwrap().publish(Ok(content()));
        reader.await.unwrap().unwrap();
        let preparing = first.await.unwrap();
        let mut second = std::pin::pin!(downloads.join(key));
        assert!(futures_util::poll!(&mut second).is_pending());
        drop(preparing);
        assert!(second.await.is_some());
    }

    #[tokio::test]
    async fn starts_once_and_delivers_content_after_the_cache_write() {
        let downloads = Arc::new(Downloads::default());
        let key = CacheKey::Chapter("file".into(), 0);
        let (first, writer) = downloads.subscribe(key.clone());
        let (mut second, duplicate) = downloads.subscribe(key.clone());
        assert!(duplicate.is_none());
        let (canceled, duplicate) = downloads.subscribe(key);
        assert!(duplicate.is_none());
        drop(canceled);
        assert!(futures_util::poll!(&mut second).is_pending());
        for other in [
            CacheKey::Chapter("file".into(), 1),
            CacheKey::Chapter("other".into(), 0),
            CacheKey::File("file".into()),
        ] {
            let (done, other_writer) = downloads.subscribe(other);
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
                let (completed, writer) = downloads.subscribe(key);
                joined.wait().await;
                if let Some(writer) = writer {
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
        let key = CacheKey::File("file".into());
        for error in [DownloadError::NotFound, DownloadError::Failed] {
            let (first, writer) = downloads.subscribe(key.clone());
            let (second, duplicate) = downloads.subscribe(key.clone());
            assert!(duplicate.is_none());
            writer.unwrap().publish(Err(error));
            for waiter in [first, second] {
                assert_eq!(waiter.await.unwrap().unwrap_err(), error);
            }
        }
        let (aborted, writer) = downloads.subscribe(key.clone());
        drop(writer.unwrap());
        assert!(aborted.await.is_err());
        let (retry, writer) = downloads.subscribe(key);
        writer.unwrap().publish(Ok(content()));
        retry.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn whole_book_waiters_select_different_chapters_from_the_same_result() {
        let downloads = Arc::new(Downloads::default());
        let key = CacheKey::File("file".into());
        let (first, writer) = downloads.subscribe(key.clone());
        let (second, duplicate) = downloads.subscribe(key);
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
            .publish(Ok(DownloadedContent::Book(chapters.clone())));
        let first = first.await.unwrap().unwrap();
        let second = second.await.unwrap().unwrap();
        assert!(matches!(&first,DownloadedContent::Book(book) if Arc::ptr_eq(book,&chapters)));
        assert!(matches!(&second,DownloadedContent::Book(book) if Arc::ptr_eq(book,&chapters)));
        assert_eq!(first.clone().chapter(0).unwrap().content, "<p>甲</p>");
        assert_eq!(second.chapter(1).unwrap().content, "<p>乙</p>");
        assert_eq!(first.chapter(2).unwrap_err(), DownloadError::NotFound);
    }
}
