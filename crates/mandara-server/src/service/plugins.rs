//! Plugin instance service: the bridge between the wasm host and the
//! library.
//!
//! The service compiles every `data/plugins/*.wasm` once and registers one
//! *instance* per plugin row of `sources` (id = source id, wasm file +
//! validated config + enabled flag; one wasm file can back several
//! instances). Every call into a plugin:
//!
//!   1. loads the instance row,
//!   2. converts the stored config into the WIT `config-value` list in
//!      schema order,
//!   3. calls the export with a fresh store (statelessness, design R2),
//!      injected config (R3) and fuel-metered execution.
//!
//! All durable state lives in SQLite under the host's control.

use std::collections::HashMap;
use std::sync::Arc;

use futures_util::{StreamExt as _, stream};
use serde::Serialize;

use mandara_core::source::{
    SourceBook, SourceBookFile, SourceChapter, SourceDeclaredContent, SourceSeries,
};
use mandara_plugin::{
    BookEntry, Capability, CompiledPlugin, ConfigErrors, ConfigKind, PluginInstance, PluginRuntime,
    SourceInfo, validate_config,
};

use crate::error::ApiError;
use crate::schema::sources;
use diesel::{NullableExpressionMethods as _, SelectableHelper as _};

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchItemKind {
    Book,
    Series,
}

/// One search hit, annotated with the library metadata entry it is
/// already imported into (when it is).
#[derive(Serialize)]
pub struct SearchItem {
    pub kind: SearchItemKind,
    pub id: String,
    pub title: String,
    pub authors: Vec<String>,
    pub description: Option<String>,
    pub cover_url: Option<String>,
    pub book_id: Option<String>,
}

#[derive(Serialize)]
pub struct SearchResponse {
    pub total: u64,
    pub items: Vec<SearchItem>,
}

impl TryFrom<mandara_plugin::CatalogEntry> for SearchItem {
    type Error = ApiError;

    fn try_from(entry: mandara_plugin::CatalogEntry) -> Result<Self, Self::Error> {
        match entry {
            mandara_plugin::CatalogEntry::Single(book) => {
                let book = SourceBook::try_from(book)?;
                Ok(Self {
                    kind: SearchItemKind::Book,
                    id: book.id,
                    title: book.title,
                    authors: book.authors,
                    description: book.description,
                    cover_url: book.cover_url,
                    book_id: None,
                })
            }
            mandara_plugin::CatalogEntry::Series(series) => {
                let series = SourceSeries::try_from(series)?;
                Ok(Self {
                    kind: SearchItemKind::Series,
                    id: series.id,
                    title: series.title,
                    authors: series.authors,
                    description: series.description,
                    cover_url: series.cover_url,
                    book_id: None,
                })
            }
        }
    }
}

impl TryFrom<mandara_plugin::SearchResult> for SearchResponse {
    type Error = ApiError;

    fn try_from(result: mandara_plugin::SearchResult) -> Result<Self, Self::Error> {
        Ok(Self {
            total: result.total,
            items: result
                .items
                .into_iter()
                .map(SearchItem::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}

/// Only plugin rows have a Wasm filename, guaranteed by the sources CHECK.
#[diesel::dsl::auto_type]
pub(super) fn plugin_sources() -> _ {
    use diesel::{ExpressionMethods as _, QueryDsl as _};
    sources::table.filter(sources::kind.eq("plugin"))
}

#[derive(diesel::Queryable, diesel::Selectable)]
#[diesel(table_name = sources)]
struct InstanceRow {
    id: String,
    name: String,
    #[diesel(select_expression = sources::wasm_file.assume_not_null())]
    wasm_file: String,
    config: String,
    enabled: i64,
}

impl InstanceRow {
    fn config(&self) -> serde_json::Value {
        serde_json::from_str(&self.config).unwrap_or_else(|_| serde_json::json!({}))
    }
}

/// Instance as seen by `GET /api/plugins` (no config values — they may
/// contain secrets; only admins fetch them via the config-schema endpoint).
#[derive(Debug, Serialize)]
pub struct InstanceInfo {
    pub id: String,
    pub name: String,
    pub wasm_file: String,
    pub enabled: bool,
    pub metadata: InstanceMetadata,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum InstanceMetadata {
    Loaded {
        name: String,
        capabilities: Vec<Capability>,
        source_info: SourceInfoView,
    },
    Failed,
}

/// A serializable view of the WIT `source-info` record.
#[derive(Debug, Clone, Serialize)]
pub struct SourceInfoView {
    /// `"search"` | `"manual-id"` | `""` = capability default.
    pub kind: String,
    /// `"numeric"` | `"slug"` | `"uuid"` | `"free"` …
    pub id_kind: String,
    /// zh-CN hint for the manual id entry box.
    pub id_hint: Option<String>,
    /// zh-CN placeholder for the search box.
    pub search_hint: Option<String>,
}

impl From<&SourceInfo> for SourceInfoView {
    fn from(s: &SourceInfo) -> Self {
        SourceInfoView {
            kind: s.kind.clone(),
            id_kind: s.id_kind.clone(),
            id_hint: s.id_hint.clone(),
            search_hint: s.search_hint.clone(),
        }
    }
}

/// A serializable view of one `config-field` (the bindgen type itself is
/// not serializable).
#[derive(Debug, Serialize)]
pub struct ConfigFieldView {
    pub key: String,
    pub label: String,
    /// `"string"` | `"number"` | `"boolean"` | `"enum"` | `"list-of-string"`
    pub kind: String,
    /// Enum options (empty for other kinds).
    pub options: Vec<String>,
    pub default: Option<String>,
    pub required: bool,
    pub hint: Option<String>,
}

/// Process-local compiled code and registration snapshots; durable data stays in SQLite.
pub struct PluginRegistry {
    runtime: Arc<PluginRuntime>,
    wasm_by_file: HashMap<String, Arc<CompiledPlugin>>,
    instances: tokio::sync::RwLock<HashMap<String, PluginInstance>>,
}

impl PluginRegistry {
    /// Restore registered instances without executing guest exports.
    pub async fn load(
        db: &crate::db::DieselDb,
        runtime: Arc<PluginRuntime>,
        wasms: Vec<Arc<CompiledPlugin>>,
    ) -> Result<Self, ApiError> {
        let registry = Self {
            runtime,
            wasm_by_file: wasms
                .into_iter()
                .map(|wasm| (wasm.file().to_string(), wasm))
                .collect(),
            instances: Default::default(),
        };
        let service = registry.service(db);
        for row in service.rows().await? {
            if registry.wasm_by_file.contains_key(&row.wasm_file) {
                let instance = service.bind_instance(&row)?;
                registry.instances.write().await.insert(row.id, instance);
            }
        }
        Ok(registry)
    }

    pub fn service<'a>(&'a self, db: &'a crate::db::DieselDb) -> PluginService<'a> {
        PluginService { db, registry: self }
    }
}

/// A borrowed plugin operation context, not another owner of application resources.
pub struct PluginService<'a> {
    db: &'a crate::db::DieselDb,
    registry: &'a PluginRegistry,
}

impl PluginService<'_> {
    fn bind_instance(&self, row: &InstanceRow) -> Result<PluginInstance, ApiError> {
        let wasm = self.wasm(&row.wasm_file).ok_or_else(|| {
            ApiError::bad_request(format!("wasm file '{}' is not loaded", row.wasm_file))
        })?;
        Ok(self.registry.runtime.instance(
            row.id.clone(),
            wasm,
            row.config(),
            super::plugin_state::DbPluginState::new(self.db.clone(), row.id.clone()),
        )?)
    }

    async fn instance(&self, row: &InstanceRow) -> Result<PluginInstance, ApiError> {
        self.registry
            .instances
            .read()
            .await
            .get(&row.id)
            .cloned()
            .ok_or_else(|| {
                ApiError::bad_request(format!("wasm file '{}' is not loaded", row.wasm_file))
            })
    }

    /// Basenames of the compiled wasm files (for the register form).
    pub fn wasm_files(&self) -> Vec<String> {
        let mut files: Vec<String> = self.registry.wasm_by_file.keys().cloned().collect();
        files.sort();
        files
    }

    // ---- instance rows ---------------------------------------------------

    async fn rows(&self) -> Result<Vec<InstanceRow>, ApiError> {
        use diesel::ExpressionMethods as _;
        use diesel::QueryDsl as _;
        use diesel_async::RunQueryDsl as _;

        Ok(plugin_sources()
            .order(sources::created_at.asc())
            .select(InstanceRow::as_select())
            .load(&mut self.db.get().await?)
            .await?)
    }

    async fn row(&self, id: &str) -> Result<Option<InstanceRow>, ApiError> {
        use diesel::QueryDsl as _;
        use diesel::{ExpressionMethods as _, OptionalExtension as _};
        use diesel_async::RunQueryDsl as _;

        Ok(plugin_sources()
            .filter(sources::id.eq(id))
            .select(InstanceRow::as_select())
            .first(&mut self.db.get().await?)
            .await
            .optional()?)
    }

    fn wasm(&self, wasm_file: &str) -> Option<Arc<CompiledPlugin>> {
        self.registry.wasm_by_file.get(wasm_file).cloned()
    }

    async fn instance_metadata(&self, row: &InstanceRow) -> Result<InstanceMetadata, ApiError> {
        let instance = self.instance(row).await?;
        let runtime = &self.registry.runtime;
        Ok(InstanceMetadata::Loaded {
            name: runtime.name(&instance).await?,
            capabilities: runtime.capabilities(&instance).await?,
            source_info: SourceInfoView::from(&runtime.source_info(&instance).await?),
        })
    }

    async fn instance_info(&self, row: &InstanceRow) -> InstanceInfo {
        let metadata = match self.instance_metadata(row).await {
            Ok(metadata) => metadata,
            Err(error) => {
                tracing::warn!(instance = %row.id, %error, "could not read plugin display metadata");
                InstanceMetadata::Failed
            }
        };
        let name = if row.name.is_empty() {
            match &metadata {
                InstanceMetadata::Loaded { name, .. } if !name.trim().is_empty() => {
                    name.trim().to_owned()
                }
                _ => row.wasm_file.clone(),
            }
        } else {
            row.name.clone()
        };
        InstanceInfo {
            id: row.id.clone(),
            name,
            wasm_file: row.wasm_file.clone(),
            enabled: row.enabled != 0,
            metadata,
        }
    }

    /// All instances in creation order.
    pub async fn infos(&self) -> Result<Vec<InstanceInfo>, ApiError> {
        Ok(stream::iter(self.rows().await?)
            .map(|row| async move { self.instance_info(&row).await })
            .buffered(8)
            .collect()
            .await)
    }

    // ---- instance management (admin) -------------------------------------

    pub async fn register(
        &self,
        wasm_file: &str,
        name: Option<&str>,
    ) -> Result<InstanceInfo, ApiError> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        self.insert_instance(&id, wasm_file, name.unwrap_or_default().trim())
            .await
    }

    #[cfg(test)]
    pub async fn register_fixture(
        &self,
        id: &str,
        wasm_file: &str,
    ) -> Result<InstanceInfo, ApiError> {
        self.insert_instance(id, wasm_file, id).await
    }

    /// Register before executing guest code: even name() can access instance state.
    async fn insert_instance(
        &self,
        id: &str,
        wasm_file: &str,
        name: &str,
    ) -> Result<InstanceInfo, ApiError> {
        use diesel::{ExpressionMethods as _, QueryDsl as _};
        use diesel_async::RunQueryDsl as _;

        self.wasm(wasm_file).ok_or_else(|| {
            ApiError::bad_request(format!("no wasm file `{wasm_file}` is loaded"))
        })?;
        let mut instances = self.registry.instances.write().await;
        diesel::insert_into(sources::table)
            .values((
                sources::id.eq(id),
                sources::kind.eq("plugin"),
                sources::name.eq(name),
                sources::created_at.eq(chrono::Utc::now()),
                sources::wasm_file.eq(wasm_file),
            ))
            .execute(&mut self.db.get().await?)
            .await?;
        let row = self
            .row(id)
            .await?
            .ok_or_else(|| ApiError::not_found("plugin instance"))?;
        instances.insert(row.id.clone(), self.bind_instance(&row)?);
        drop(instances);
        let info = self.instance_info(&row).await;
        if name.is_empty() {
            // Snapshot the default for library reads without running Wasm. A
            // concurrent rename while reading metadata must take precedence.
            diesel::update(
                plugin_sources()
                    .filter(sources::id.eq(id))
                    .filter(sources::name.eq("")),
            )
            .set(sources::name.eq(&info.name))
            .execute(&mut self.db.get().await?)
            .await?;
        }
        Ok(info)
    }

    pub async fn rename(&self, id: &str, name: &str) -> Result<(), ApiError> {
        use diesel::{ExpressionMethods as _, QueryDsl as _};
        use diesel_async::RunQueryDsl as _;

        let name = name.trim();
        if name.is_empty() {
            return Err(ApiError::bad_request("instance name must not be blank"));
        }
        let changed = diesel::update(plugin_sources().filter(sources::id.eq(id)))
            .set(sources::name.eq(name))
            .execute(&mut self.db.get().await?)
            .await?;
        if changed == 0 {
            return Err(ApiError::not_found("plugin instance"));
        }
        Ok(())
    }

    /// Metadata and content can reference different instances. Neither can
    /// be reconnected by registering a replacement with the same name.
    pub async fn unregister(&self, id: &str) -> Result<(), ApiError> {
        use crate::schema::{book_files, books, series};
        use diesel::{ExpressionMethods as _, QueryDsl as _, dsl::exists};
        use diesel_async::RunQueryDsl as _;

        let mut instances = self.registry.instances.write().await;
        let mut conn = self.db.get().await?;
        conn.immediate_transaction::<_, ApiError, _>(async |conn| {
            // The registry omits registrations whose Wasm file is missing.
            if !diesel::select(exists(plugin_sources().filter(sources::id.eq(id))))
                .get_result::<bool>(conn)
                .await?
            {
                return Err(ApiError::not_found("plugin instance"));
            }
            let files = book_files::table
                .filter(book_files::source.eq(id))
                .select(book_files::id)
                .load(conn)
                .await?;
            let books = books::table
                .filter(books::meta_source.eq(id))
                .select(books::id)
                .load(conn)
                .await?;
            let series = series::table
                .filter(series::meta_source.eq(id))
                .select(series::id)
                .load(conn)
                .await?;
            if !files.is_empty() || !books.is_empty() || !series.is_empty() {
                return Err(ApiError::PluginInstanceInUse {
                    files,
                    books,
                    series,
                });
            }
            let result = diesel::delete(plugin_sources().filter(sources::id.eq(id)))
                .execute(conn)
                .await?;
            if result == 0 {
                return Err(ApiError::not_found("plugin instance"));
            }
            Ok(())
        })
        .await?;
        instances.remove(id);
        Ok(())
    }

    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<InstanceInfo, ApiError> {
        use diesel::ExpressionMethods as _;
        use diesel::QueryDsl as _;
        use diesel_async::RunQueryDsl as _;

        let mut conn = self.db.get().await?;
        let result = diesel::update(plugin_sources().filter(sources::id.eq(id)))
            .set(sources::enabled.eq(i64::from(enabled)))
            .execute(&mut conn)
            .await?;
        if result == 0 {
            return Err(ApiError::not_found("plugin instance"));
        }
        drop(conn);
        let row = self
            .row(id)
            .await?
            .ok_or_else(|| ApiError::not_found("plugin instance"))?;
        Ok(self.instance_info(&row).await)
    }

    /// Validate and store an instance's configuration.
    pub async fn set_config(
        &self,
        id: &str,
        config: serde_json::Value,
    ) -> Result<InstanceInfo, ApiError> {
        let row = self
            .row(id)
            .await?
            .ok_or_else(|| ApiError::not_found("plugin instance"))?;
        let instance = self.instance(&row).await?;
        let schema = self.registry.runtime.config_schema(&instance).await?;
        let config = validate_config(&schema, &config)?;
        use diesel::ExpressionMethods as _;
        use diesel::QueryDsl as _;
        use diesel_async::RunQueryDsl as _;
        let mut instances = self.registry.instances.write().await;
        let current = instances
            .get(id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("plugin instance"))?;
        if !instance.same_registration(&current) {
            return Err(ApiError::bad_request(
                "plugin instance changed while saving configuration",
            ));
        }
        let changed = diesel::update(plugin_sources().filter(sources::id.eq(id)))
            .set(sources::config.eq(config.to_string()))
            .execute(&mut self.db.get().await?)
            .await?;
        if changed == 0 {
            return Err(ApiError::not_found("plugin instance"));
        }
        instances.insert(id.to_string(), current.with_config(config));
        drop(instances);
        let row = self
            .row(id)
            .await?
            .ok_or_else(|| ApiError::not_found("plugin instance"))?;
        Ok(self.instance_info(&row).await)
    }

    /// The config schema plus the current values, for the admin form.
    pub async fn config_schema(
        &self,
        id: &str,
    ) -> Result<(Vec<ConfigFieldView>, serde_json::Value), ApiError> {
        let row = self
            .row(id)
            .await?
            .ok_or_else(|| ApiError::not_found("plugin instance"))?;
        let instance = self.instance(&row).await?;
        let schema = self.registry.runtime.config_schema(&instance).await?;
        let fields = schema
            .iter()
            .map(|f| ConfigFieldView {
                key: f.key.clone(),
                label: f.label.clone(),
                kind: match f.kind {
                    ConfigKind::Text => "string",
                    ConfigKind::Number => "number",
                    ConfigKind::Boolean => "boolean",
                    ConfigKind::EnumOptions(_) => "enum",
                    ConfigKind::ListOfString => "list-of-string",
                }
                .to_string(),
                options: match &f.kind {
                    ConfigKind::EnumOptions(options) => options.clone(),
                    _ => Vec::new(),
                },
                default: f.default.clone(),
                required: f.required,
                hint: f.hint.clone(),
            })
            .collect();
        Ok((fields, row.config()))
    }

    // ---- capability-gated calls ------------------------------------------

    async fn supports(
        &self,
        instance: &PluginInstance,
        capability: Capability,
    ) -> Result<bool, ApiError> {
        Ok(self
            .registry
            .runtime
            .capabilities(instance)
            .await?
            .contains(&capability))
    }

    /// `require_enabled` gates browsing/import; reading content
    /// from a disabled instance stays allowed.
    async fn instance_for_call(
        &self,
        id: &str,
        require_enabled: bool,
    ) -> Result<PluginInstance, ApiError> {
        let row = self
            .row(id)
            .await?
            .ok_or_else(|| ApiError::not_found("plugin instance"))?;
        if require_enabled && row.enabled == 0 {
            return Err(ApiError::bad_request(format!(
                "plugin instance `{id}` is disabled"
            )));
        }
        self.instance(&row).await
    }

    /// Paginated catalog search, validated and projected before leaving the plugin boundary.
    pub async fn search_books(
        &self,
        id: &str,
        query: &str,
        offset: u32,
        limit: u32,
    ) -> Result<SearchResponse, ApiError> {
        let instance = self.instance_for_call(id, true).await?;
        let result = self
            .registry
            .runtime
            .search_books(&instance, query, offset, limit)
            .await?;
        result.try_into()
    }

    /// Single book by id (requires `lookup`).
    pub async fn get_book(&self, id: &str, book_id: &str) -> Result<Option<BookEntry>, ApiError> {
        let instance = self.instance_for_call(id, true).await?;
        Ok(self.registry.runtime.get_book(&instance, book_id).await?)
    }

    /// Chapter titles (requires `content`; allowed for disabled instances).
    pub async fn get_series(
        &self,
        id: &str,
        series_id: &str,
    ) -> Result<Option<mandara_plugin::SeriesResult>, ApiError> {
        let instance = self.instance_for_call(id, true).await?;
        Ok(self
            .registry
            .runtime
            .get_series(&instance, series_id)
            .await?)
    }

    /// One chapter (requires `content`; allowed for disabled instances).
    pub async fn get_chapter(
        &self,
        id: &str,
        book_id: &str,
        index: u32,
    ) -> Result<Option<SourceChapter>, ApiError> {
        let instance = self.instance_for_call(id, false).await?;
        Ok(self
            .registry
            .runtime
            .get_chapter(&instance, book_id, index)
            .await?)
    }

    /// Enumerate choices independently of bibliographic metadata.
    pub async fn list_content(
        &self,
        id: &str,
        reference: &str,
    ) -> Result<Option<Vec<mandara_plugin::host::ContentOption>>, ApiError> {
        let instance = self.instance_for_call(id, true).await?;
        if !self.supports(&instance, Capability::ContentList).await? {
            return Err(ApiError::bad_request(format!(
                "plugin instance `{id}` does not support `content-list`"
            )));
        }
        Ok(self
            .registry
            .runtime
            .list_content(&instance, reference)
            .await?)
    }

    /// Fetch one complete content declaration, independently of book metadata.
    pub async fn get_content(
        &self,
        id: &str,
        content_id: &str,
        require_enabled: bool,
    ) -> Result<Option<SourceDeclaredContent>, ApiError> {
        let instance = self.instance_for_call(id, require_enabled).await?;
        Ok(self
            .registry
            .runtime
            .get_content(&instance, content_id)
            .await?)
    }

    /// Execute the plugin's file provider without host-owned fallback policy.
    pub async fn get_book_file(
        &self,
        id: &str,
        book_id: &str,
    ) -> Result<Option<SourceBookFile>, ApiError> {
        let instance = self.instance_for_call(id, false).await?;
        Ok(self
            .registry
            .runtime
            .get_book_file(&instance, book_id)
            .await?)
    }
}

impl From<ConfigErrors> for ApiError {
    fn from(e: ConfigErrors) -> Self {
        ApiError::ConfigErrors(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mandara_plugin::{CatalogEntry, SeriesEntry};

    fn book() -> BookEntry {
        BookEntry {
            id: "external".into(),
            title: "书籍".into(),
            authors: vec!["作者".into()],
            description: Some("简介".into()),
            cover_url: None,
            extra: None,
            series: None,
            volume_no: 0,
        }
    }

    fn series() -> SeriesEntry {
        SeriesEntry {
            id: "series".into(),
            title: "系列".into(),
            authors: vec![],
            description: None,
            cover_url: None,
            extra: None,
        }
    }

    #[test]
    fn search_boundary_returns_the_final_read_model_in_catalog_order() {
        let result = SearchResponse::try_from(mandara_plugin::SearchResult {
            total: 100,
            items: vec![
                CatalogEntry::Single(book()),
                CatalogEntry::Series(series()),
                CatalogEntry::Single(book()),
            ],
        })
        .unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            serde_json::json!({
                "total": 100,
                "items": [
                    {"kind": "book", "id": "external", "title": "书籍", "authors": ["作者"], "description": "简介", "cover_url": null, "book_id": null},
                    {"kind": "series", "id": "series", "title": "系列", "authors": [], "description": null, "cover_url": null, "book_id": null},
                    {"kind": "book", "id": "external", "title": "书籍", "authors": ["作者"], "description": "简介", "cover_url": null, "book_id": null}
                ]
            })
        );
        let empty = SearchResponse::try_from(mandara_plugin::SearchResult {
            total: 100,
            items: vec![],
        })
        .unwrap();
        assert_eq!(empty.total, 100);
        assert!(empty.items.is_empty());
    }

    #[test]
    fn search_boundary_rejects_invalid_entries_before_library_annotation() {
        let mut empty_book = book();
        empty_book.id.clear();
        let mut bad_volume = book();
        bad_volume.volume_no = 1;
        let mut bad_extra = book();
        bad_extra.extra = Some("[]".into());
        let mut bad_parent = book();
        bad_parent.series = Some(series());
        let mut empty_series = series();
        empty_series.id.clear();
        let mut bad_series_extra = series();
        bad_series_extra.extra = Some("[]".into());
        for invalid in [
            CatalogEntry::Single(empty_book),
            CatalogEntry::Single(bad_volume),
            CatalogEntry::Single(bad_extra),
            CatalogEntry::Single(bad_parent),
            CatalogEntry::Series(empty_series),
            CatalogEntry::Series(bad_series_extra),
        ] {
            assert!(
                SearchResponse::try_from(mandara_plugin::SearchResult {
                    total: 2,
                    items: vec![CatalogEntry::Single(book()), invalid],
                })
                .is_err()
            );
        }
    }
}
