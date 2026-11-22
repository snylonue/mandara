//! Root ownership for HTTP resources and construction of operation contexts.

use crate::service::{
    Library,
    blobs::BlobStore,
    downloads::Downloads,
    images::DbImageStore,
    plugins::{PluginRegistry, PluginService},
};
use crate::{auth::AuthService, db::DieselDb};
use std::sync::Arc;

pub struct AppState {
    pub diesel_db: DieselDb,
    pub auth: AuthService,
    pub plugins: Arc<PluginRegistry>,
    pub blobs: BlobStore,
    pub images: Arc<DbImageStore>,
    pub downloads: Arc<Downloads>,
}

impl AppState {
    pub fn plugins(&self) -> PluginService<'_> {
        self.plugins.service(&self.diesel_db)
    }
    pub fn library(&self) -> Library<'_> {
        Library::new(
            &self.diesel_db,
            self.plugins.clone(),
            &self.blobs,
            self.images.clone(),
            self.downloads.clone(),
        )
    }
}

pub type St = Arc<AppState>;
