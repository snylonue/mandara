//! Instance-scoped storage behind the borrowed state resource.

pub const MAX_STATE_ENTRIES: usize = 4096;
pub const MAX_STATE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum StateStoreError {
    #[error("plugin state quota exceeded")]
    QuotaExceeded,
    #[error("plugin state backend failed: {0:#}")]
    Backend(#[from] anyhow::Error),
}

/// A handle already bound to one instance. The guest cannot choose a namespace.
/// Implementations make each operation atomic, with no multi-operation lock.
#[async_trait::async_trait]
pub trait StateStore: Send + Sync {
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StateStoreError>;
    async fn set(&self, key: &str, value: &[u8]) -> Result<(), StateStoreError>;
    async fn delete(&self, key: &str) -> Result<bool, StateStoreError>;
}
