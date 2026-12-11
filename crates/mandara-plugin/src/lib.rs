//! Mandara plugin host: loads wasm components implementing the
//! `mandara:plugin/mandara-plugin` world and exposes per-instance
//! calls with configuration injection and guest instruction metering.
//!
//! See `wit/mandara.wit` for the plugin interface definition,
//! `docs/plugin-v2-design.md` for the design, and `docs/plugins.md` for
//! how to write and build a plugin.

pub mod error;
pub mod host;
pub mod http_fetch;
pub mod state;

pub use error::ImageStoreError;
pub use host::{
    BookEntry, Capability, CatalogEntry, CompiledPlugin, ConfigErrors, ConfigField,
    ConfigFieldError, ConfigKind, ConfigValue, ContentMode, DeclaredChapter, DeclaredContent,
    ImageStore, MAX_BOOK_FILE_BYTES, MAX_CALL_IMAGE_BYTES, MAX_CHAPTER_CONTENT_BYTES,
    MAX_CONTENT_CHAPTERS, MAX_CONTENT_OPTIONS, MAX_IMAGE_BYTES, MAX_SEARCH_LIMIT,
    MAX_SEARCH_OFFSET, MAX_SERIES_BOOKS, PluginInstance, PluginRuntime, SearchResult, SeriesEntry,
    SeriesResult, SourceInfo, validate_config, values_from_config,
};
pub use http_fetch::{FetchError, FetchPolicy, FetchRequest, FetchResponse, MAX_REDIRECTS};
pub use state::{StateStore, StateStoreError};
