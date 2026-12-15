//! Durable, instance-scoped storage for the borrowed plugin state resource.

use std::sync::Arc;

use diesel::{ExpressionMethods, OptionalExtension, QueryDsl};
use diesel_async::RunQueryDsl;
use mandara_plugin::{StateStore, StateStoreError};

use crate::db::DieselDb;
use crate::schema::plugin_state;

/// The namespace is selected by the server, never passed by the guest.
pub(super) struct DbPluginState {
    db: DieselDb,
    instance: String,
}

impl DbPluginState {
    pub(super) fn new(db: DieselDb, instance: String) -> Arc<Self> {
        Arc::new(Self { db, instance })
    }

    async fn run<T, F>(
        &self,
        key: &str,
        op: impl FnOnce(DieselDb, String, String) -> F,
    ) -> Result<T, StateStoreError>
    where
        T: Send + 'static,
        F: Future<Output = anyhow::Result<T>> + Send + 'static,
    {
        let operation = op(self.db.clone(), self.instance.clone(), key.to_owned());
        // A dropped guest call must not return a connection with an in-flight
        // SQLite operation or an open transaction to the pool.
        tokio::spawn(operation)
            .await
            .map_err(|error| StateStoreError::Backend(error.into()))?
            .map_err(StateStoreError::from)
    }
}

#[async_trait::async_trait]
impl StateStore for DbPluginState {
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, StateStoreError> {
        self.run(key, async |db, instance, key| {
            let mut conn = db.get().await?;
            Ok(plugin_state::table
                .find((&instance, &key))
                .select(plugin_state::value)
                .first(&mut conn)
                .await
                .optional()?)
        })
        .await
    }

    async fn set(&self, key: &str, value: &[u8]) -> Result<(), StateStoreError> {
        let value = value.to_vec();
        self.run(key, move |db, instance, key| async move {
            diesel::insert_into(plugin_state::table)
                .values((
                    plugin_state::instance_id.eq(&instance),
                    plugin_state::key.eq(&key),
                    plugin_state::value.eq(&value),
                ))
                .on_conflict((plugin_state::instance_id, plugin_state::key))
                .do_update()
                .set(plugin_state::value.eq(diesel::upsert::excluded(plugin_state::value)))
                .execute(&mut db.get().await?)
                .await?;
            Ok(())
        })
        .await
    }

    async fn delete(&self, key: &str) -> Result<bool, StateStoreError> {
        self.run(key, async |db, instance, key| {
            let mut conn = db.get().await?;
            Ok(diesel::delete(plugin_state::table.find((&instance, &key)))
                .execute(&mut conn)
                .await?
                != 0)
        })
        .await
    }
}

#[cfg(test)]
mod tests;
