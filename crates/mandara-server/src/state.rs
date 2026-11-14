//! Root ownership for HTTP resources. Operations borrow only their dependencies.

use crate::service::{
    Library,
    downloads::DownloadHandle,
    files::FileStorage,
    plugins::{PluginRegistry, PluginService},
};
use crate::{auth::AuthService, config::Config, db::DieselDb};
use std::sync::Arc;

pub struct AppState {
    pub cfg: Config,
    pub diesel_db: DieselDb,
    pub auth: AuthService,
    pub plugins: Arc<PluginRegistry>,
    pub files: FileStorage,
    pub downloads: DownloadHandle,
}

impl AppState {
    pub fn plugins(&self) -> PluginService<'_> {
        self.plugins.service(&self.diesel_db)
    }
    pub fn library(&self) -> Library<'_> {
        Library::new(
            &self.diesel_db,
            self.plugins(),
            &self.files,
            &self.downloads,
        )
    }
}

pub type St = Arc<AppState>;
