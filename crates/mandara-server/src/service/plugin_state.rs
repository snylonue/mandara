//! Durable, instance-scoped storage for the plugin state import.

use std::sync::Arc;

use diesel::{ExpressionMethods, OptionalExtension, QueryDsl};
use diesel_async::{AsyncConnection, RunQueryDsl};
use mandara_plugin::state::{MAX_STATE_BYTES, MAX_STATE_ENTRIES};
use mandara_plugin::{StateStore, StateStoreError};

use crate::db::DieselDb;
use crate::schema::plugin_state;

/// The namespace is selected by the server, never passed by the guest.
pub(super) struct DbPluginState {
    db: DieselDb,
    instance: String,
}

impl DbPluginState {
    const MAX_STATE_VALUE_BYTES: usize = 256 * 1024;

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
            .map_err(|error| {
                error
                    .downcast::<StateStoreError>()
                    .unwrap_or_else(StateStoreError::Backend)
            })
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
        if value.len() > Self::MAX_STATE_VALUE_BYTES {
            return Err(StateStoreError::QuotaExceeded);
        }
        let value = value.to_vec();
        self.run(key, move |db, instance, key| async move {
            let mut conn = db.get().await?;
            conn.transaction::<_, anyhow::Error, _>(async |conn| {
                // Write first to acquire SQLite's writer lock before checking
                // quotas. A rejected write rolls back, preserving the old value.
                diesel::insert_into(plugin_state::table)
                    .values((
                        plugin_state::instance_id.eq(&instance),
                        plugin_state::key.eq(&key),
                        plugin_state::value.eq(&value),
                    ))
                    .on_conflict((plugin_state::instance_id, plugin_state::key))
                    .do_update()
                    .set(plugin_state::value.eq(&value))
                    .execute(&mut *conn)
                    .await?;
                let (count, bytes): (i64, i64) = plugin_state::table
                    .filter(plugin_state::instance_id.eq(&instance))
                    .select((
                        diesel::dsl::count_star(),
                        diesel::dsl::sql::<diesel::sql_types::BigInt>(
                            "coalesce(sum(length(CAST(key AS BLOB)) + length(value)), 0)",
                        ),
                    ))
                    .first(conn)
                    .await?;
                if count > MAX_STATE_ENTRIES as i64 || bytes > MAX_STATE_BYTES as i64 {
                    return Err(StateStoreError::QuotaExceeded.into());
                }
                Ok(())
            })
            .await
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
mod tests {
    use super::*;
    use crate::test_support::tempdir;
    use diesel_async::SimpleAsyncConnection;

    async fn fixture() -> (tempfile::TempDir, DieselDb) {
        let dir = tempdir("mandara-state-");
        crate::db::run_migrations(&dir.path().join("test.db"))
            .await
            .unwrap();
        let db = crate::db::connect_diesel(&dir.path().join("test.db")).unwrap();
        db.get().await.unwrap().batch_execute(
            "INSERT INTO sources (id, kind, wasm_file) VALUES ('first','plugin','hello.wasm'), ('second','plugin','hello.wasm');",
        ).await.unwrap();
        (dir, db)
    }

    #[tokio::test]
    async fn state_is_binary_scoped_and_durable() {
        let (dir, db) = fixture().await;
        let first = DbPluginState::new(db.clone(), "first".into());
        let second = DbPluginState::new(db.clone(), "second".into());
        assert_eq!(first.get("目录").await.unwrap(), None);
        first.set("目录", &[0, 255, 128]).await.unwrap();
        assert_eq!(first.get("目录").await.unwrap(), Some(vec![0, 255, 128]));
        assert_eq!(second.get("目录").await.unwrap(), None);
        second.set("目录", &[]).await.unwrap();
        assert_eq!(second.get("目录").await.unwrap(), Some(vec![]));
        first.set("目录", &[254, 0]).await.unwrap();
        for key in [String::new(), "目录".repeat(1024)] {
            first.set(&key, &[42]).await.unwrap();
            assert_eq!(first.get(&key).await.unwrap(), Some(vec![42]));
            assert!(first.delete(&key).await.unwrap());
        }
        drop(db);
        // A new pool and state handle simulate opening the persisted DB again.
        let db = crate::db::connect_diesel(&dir.path().join("test.db")).unwrap();
        let first = DbPluginState::new(db.clone(), "first".into());
        let second = DbPluginState::new(db.clone(), "second".into());
        assert_eq!(first.get("目录").await.unwrap(), Some(vec![254, 0]));
        assert_eq!(second.get("目录").await.unwrap(), Some(vec![]));
        assert!(first.delete("目录").await.unwrap());
        assert!(!first.delete("目录").await.unwrap());
        assert_eq!(first.get("目录").await.unwrap(), None);
        drop(db);
    }

    #[tokio::test]
    async fn value_size_limit_is_enforced_by_sqlite_store() {
        let (_dir, db) = fixture().await;
        let state = DbPluginState::new(db.clone(), "first".into());
        let bytes = vec![1; DbPluginState::MAX_STATE_VALUE_BYTES];
        state.set("key", &bytes).await.unwrap();
        let oversized = vec![2; DbPluginState::MAX_STATE_VALUE_BYTES + 1];
        for key in ["key", "missing"] {
            assert!(matches!(
                state.set(key, &oversized).await,
                Err(StateStoreError::QuotaExceeded)
            ));
        }
        assert_eq!(state.get("key").await.unwrap(), Some(bytes));
        assert_eq!(state.get("missing").await.unwrap(), None);
        drop(db);
    }

    #[tokio::test]
    async fn quotas_rollback_and_delete_reclaims_space() {
        let (_dir, db) = fixture().await;
        let first = DbPluginState::new(db.clone(), "first".into());
        let large = vec![1; DbPluginState::MAX_STATE_VALUE_BYTES];
        for i in 0..63 {
            first.set(&format!("bulk:{i}"), &large).await.unwrap();
        }
        first.set("keep", &[7]).await.unwrap();
        assert!(matches!(
            first.set("keep", &large).await,
            Err(StateStoreError::QuotaExceeded)
        ));
        assert_eq!(first.get("keep").await.unwrap(), Some(vec![7]));
        assert!(matches!(
            first.set("extra", &large).await,
            Err(StateStoreError::QuotaExceeded)
        ));
        assert_eq!(first.get("extra").await.unwrap(), None);
        assert!(first.delete("bulk:0").await.unwrap());
        first.set("keep", &large).await.unwrap();
        let mut conn = db.get().await.unwrap();
        let sql: String = (0..MAX_STATE_ENTRIES)
            .map(|i| format!("INSERT INTO plugin_state VALUES('second','key:{i}',X'');"))
            .collect();
        conn.batch_execute(&sql).await.unwrap();
        drop(conn);
        let second = DbPluginState::new(db.clone(), "second".into());
        assert!(matches!(
            second.set("one-too-many", &[]).await,
            Err(StateStoreError::QuotaExceeded)
        ));
        assert_eq!(second.get("one-too-many").await.unwrap(), None);
        second.set("key:0", &[2]).await.unwrap();
        assert!(second.delete("key:1").await.unwrap());
        second.set("one-too-many", &[]).await.unwrap();
        drop(db);
    }

    #[tokio::test]
    async fn concurrent_writes_do_not_overshoot_quota() {
        let (_dir, db) = fixture().await;
        let state = DbPluginState::new(db.clone(), "first".into());
        let bytes = vec![0; DbPluginState::MAX_STATE_VALUE_BYTES];
        for i in 0..62 {
            state.set(&format!("seed:{i}"), &bytes).await.unwrap();
        }
        let results = tokio::join!(state.set("race:a", &bytes), state.set("race:b", &bytes));
        let mut successes = 0;
        for result in [results.0, results.1] {
            match result {
                Ok(()) => successes += 1,
                Err(StateStoreError::QuotaExceeded) => {}
                other => panic!("unexpected write result: {other:?}"),
            }
        }
        assert_eq!(successes, 1);
        drop(state);
        drop(db);
    }

    struct NoImages;
    #[async_trait::async_trait]
    impl mandara_plugin::ImageStore for NoImages {
        async fn store_image(
            &self,
            _: Vec<u8>,
            _: String,
        ) -> Result<String, mandara_plugin::ImageStoreError> {
            panic!("state test does not store images")
        }
    }

    async fn service(db: &DieselDb) -> super::super::plugins::PluginRegistry {
        let runtime = Arc::new(
            mandara_plugin::PluginRuntime::new(
                mandara_plugin::FetchPolicy::default(),
                Arc::new(NoImages),
            )
            .unwrap(),
        );
        let wasm = runtime
            .compile(
                "hello.wasm",
                include_bytes!("../../../mandara-plugin/tests/fixtures/hello.wasm"),
            )
            .unwrap();
        super::super::plugins::PluginRegistry::load(db, runtime, vec![wasm])
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn plugin_information_uses_state_only_after_registration() {
        let (_dir, db) = fixture().await;
        let first = DbPluginState::new(db.clone(), "first".into());
        let second = DbPluginState::new(db.clone(), "second".into());
        let registry = service(&db).await;
        let plugins = registry.service(&db);
        // Constructing the compiled-file registry must not call exports.
        assert_eq!(first.get("demo:metadata-called").await.unwrap(), None);
        assert_eq!(second.get("demo:metadata-called").await.unwrap(), None);
        first.set("demo:name", b"first-instance").await.unwrap();
        second.set("demo:name", b"second-instance").await.unwrap();
        first.set("demo:no-default", &[]).await.unwrap();
        let infos = plugins.infos().await.unwrap();
        for (id, expected) in [("first", "first-instance"), ("second", "second-instance")] {
            let info = infos.iter().find(|i| i.id == id).unwrap();
            assert!(matches!(
                &info.metadata,
                super::super::plugins::InstanceMetadata::Loaded { name, .. } if name == expected
            ));
        }
        let (fields, config) = plugins.config_schema("first").await.unwrap();
        assert_eq!(config, serde_json::json!({}));
        assert!(fields[0].required);
        assert!(fields[0].default.is_none());
        // Missing required fields are rejected only when saving configuration.
        assert!(
            plugins
                .set_config("first", serde_json::json!({}))
                .await
                .is_err()
        );
        plugins
            .set_config("first", serde_json::json!({"site-name":"站点"}))
            .await
            .unwrap();
        let new = plugins.register("hello.wasm", Some("new")).await.unwrap();
        assert_eq!(
            plugins.config_schema(&new.id).await.unwrap().1,
            serde_json::json!({})
        );
        let state = DbPluginState::new(db.clone(), new.id.clone());
        assert_eq!(
            state.get("demo:metadata-called").await.unwrap(),
            Some(vec![])
        );
        let another = plugins.register("hello.wasm", Some("new")).await.unwrap();
        assert_ne!(new.id, another.id);
        assert_eq!(new.name, another.name);
        drop(db);
    }

    #[tokio::test]
    async fn configuration_and_lookup_do_not_require_display_metadata() {
        let (_dir, db) = fixture().await;
        let registry = service(&db).await;
        let plugins = registry.service(&db);
        // The fixture's name export traps if this write fails; config-schema and get-book do not write it.
        db.get()
            .await
            .unwrap()
            .batch_execute(
                "CREATE TRIGGER reject_plugin_name_probe BEFORE INSERT ON plugin_state
                 WHEN NEW.instance_id = 'first' AND NEW.key = 'demo:metadata-called'
                 BEGIN SELECT RAISE(ABORT, 'reject metadata probe'); END;",
            )
            .await
            .unwrap();

        let (fields, config) = plugins.config_schema("first").await.unwrap();
        assert!(fields.iter().any(|field| field.key == "site-name"));
        assert_eq!(config, serde_json::json!({}));
        let info = plugins
            .set_config("first", serde_json::json!({"site-name": "测试站点"}))
            .await
            .unwrap();
        assert!(matches!(
            info.metadata,
            super::super::plugins::InstanceMetadata::Failed
        ));
        let book = plugins.get_book("first", "hello-1").await.unwrap().unwrap();
        assert!(book.title.contains("测试站点"));
    }

    #[tokio::test]
    async fn service_binds_instance_state_and_unregister_cascades() {
        let (_dir, db) = fixture().await;
        let registry = service(&db).await;
        let plugins = registry.service(&db);
        assert_eq!(
            plugins
                .get_chapter("first", "state:key", 1)
                .await
                .unwrap()
                .unwrap()
                .content,
            "Ok(())"
        );
        assert_eq!(
            plugins
                .get_chapter("second", "state:key", 0)
                .await
                .unwrap()
                .unwrap()
                .content,
            "Ok(None)"
        );
        let expected = plugins
            .get_chapter("first", "state:key", 0)
            .await
            .unwrap()
            .unwrap()
            .content;
        assert!(expected.starts_with("Ok(Some("));
        plugins
            .set_config("first", serde_json::json!({"site-name":"新的配置"}))
            .await
            .unwrap();
        plugins.set_enabled("first", false).await.unwrap();
        assert_eq!(
            plugins
                .get_chapter("first", "state:key", 0)
                .await
                .unwrap()
                .unwrap()
                .content,
            expected
        );
        // Loading a replacement compiled component keeps the instance namespace.
        let registry = service(&db).await;
        let plugins = registry.service(&db);
        assert_eq!(
            plugins
                .get_chapter("first", "state:key", 0)
                .await
                .unwrap()
                .unwrap()
                .content,
            expected
        );
        let stale = DbPluginState::new(db.clone(), "first".into());
        plugins.unregister("first").await.unwrap();
        assert_eq!(stale.get("key").await.unwrap(), None);
        assert!(stale.set("key", &[1]).await.is_err());
        assert_eq!(
            plugin_state::table
                .filter(plugin_state::instance_id.eq("first"))
                .count()
                .get_result::<i64>(&mut db.get().await.unwrap())
                .await
                .unwrap(),
            0
        );
        let replacement = plugins.register("hello.wasm", Some("first")).await.unwrap();
        assert_ne!(replacement.id, "first");
        assert!(stale.set("key", &[1]).await.is_err());
        assert_eq!(
            plugins
                .get_chapter(&replacement.id, "state:key", 0)
                .await
                .unwrap()
                .unwrap()
                .content,
            "Ok(None)"
        );
        drop(db);
    }
}
