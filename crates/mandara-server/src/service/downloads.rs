//! Atomic download starts and delivery of persisted content.

use mandara_core::model::Chapter;
use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Arc, Mutex};
use tokio::sync::{Semaphore, oneshot};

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

type DownloadResult = Result<DownloadedContent, DownloadError>;

pub(crate) struct Downloads {
    in_flight: Mutex<HashMap<CacheKey, Vec<oneshot::Sender<DownloadResult>>>>,
    pub permits: Semaphore,
}

/// The writer owns the registration until it publishes content or exits.
pub(super) struct DownloadWriter {
    downloads: Arc<Downloads>,
    key: Option<CacheKey>,
}

impl DownloadWriter {
    fn unregister(&mut self) -> Vec<oneshot::Sender<DownloadResult>> {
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

    pub(super) fn is_in_flight(&self, key: &CacheKey) -> bool {
        self.in_flight
            .lock()
            .expect("downloads poisoned")
            .contains_key(key)
    }

    /// Join a background download without subscribing to its result.
    pub(super) fn join(self: &Arc<Self>, key: CacheKey) -> Option<DownloadWriter> {
        self.register(key, None)
    }

    pub(super) fn subscribe(
        self: &Arc<Self>,
        key: CacheKey,
    ) -> (oneshot::Receiver<DownloadResult>, Option<DownloadWriter>) {
        let (sender, receiver) = oneshot::channel();
        (receiver, self.register(key, Some(sender)))
    }

    /// Elect the writer and attach any subscriber under the same lock.
    fn register(
        self: &Arc<Self>,
        key: CacheKey,
        subscriber: Option<oneshot::Sender<DownloadResult>>,
    ) -> Option<DownloadWriter> {
        let mut in_flight = self.in_flight.lock().expect("downloads poisoned");
        match in_flight.entry(key) {
            Entry::Vacant(entry) => {
                let key = entry.key().clone();
                entry.insert(subscriber.into_iter().collect());
                Some(DownloadWriter {
                    downloads: self.clone(),
                    key: Some(key),
                })
            }
            Entry::Occupied(mut entry) => {
                entry.get_mut().extend(subscriber);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests;
