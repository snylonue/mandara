//! Host unit tests against the checked-in `hello` component fixture.
//!
//! Rebuild the fixture after changing the WIT or the hello guest:
//! `./scripts/build-plugins.sh hello` (copies `plugins-built/hello.wasm`
//! into `tests/fixtures/`).

use std::sync::Arc;

use mandara_plugin::error::Error;
use mandara_plugin::host::{
    CompiledPlugin, ConfigField, ConfigKind, ConfigValue, MAX_SEARCH_LIMIT, PluginInstance,
    PluginRuntime, validate_config, values_from_config,
};
use mandara_plugin::{Capability, FetchPolicy};

const FIXTURE: &[u8] = include_bytes!("fixtures/hello.wasm");

#[derive(Default)]
struct TestState(std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>);

#[async_trait::async_trait]

impl mandara_plugin::StateStore for TestState {
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, mandara_plugin::StateStoreError> {
        Ok(self.0.lock().unwrap().get(key).cloned())
    }
    async fn set(&self, key: &str, value: &[u8]) -> Result<(), mandara_plugin::StateStoreError> {
        self.0.lock().unwrap().insert(key.into(), value.to_vec());
        Ok(())
    }
    async fn delete(&self, key: &str) -> Result<bool, mandara_plugin::StateStoreError> {
        Ok(self.0.lock().unwrap().remove(key).is_some())
    }
}

async fn state_probe(
    runtime: &PluginRuntime,
    plugin: &PluginInstance,
    key: &str,
    index: u32,
    value: &str,
) -> String {
    runtime
        .get_chapter(
            &plugin.with_config(serde_json::json!({"site-name":value})),
            &format!("state:{key}"),
            index,
        )
        .await
        .unwrap()
        .unwrap()
        .content
}

/// Fresh guest calls see prior state from the same instance, never another instance's entries.
#[tokio::test]
async fn borrowed_state_survives_fresh_guest_calls_and_is_scoped() {
    let (runtime, compiled) = compile(FetchPolicy::default());
    let store = Arc::new(TestState::default());
    let first = runtime
        .instance(
            "first",
            compiled.clone(),
            serde_json::json!({}),
            store.clone(),
        )
        .unwrap();
    let second = runtime
        .instance("second", compiled, serde_json::json!({}), state())
        .unwrap();
    assert_eq!(
        state_probe(&runtime, &first, "目录", 0, "").await,
        "Ok(None)"
    );
    assert_eq!(
        state_probe(&runtime, &first, "目录", 1, "a").await,
        "Ok(())"
    );
    assert_eq!(
        state_probe(&runtime, &first, "目录", 0, "").await,
        "Ok(Some([97]))"
    );
    assert_eq!(
        state_probe(&runtime, &second, "目录", 0, "").await,
        "Ok(None)"
    );
    // Recompiling does not change the instance's persistent backend.
    let (runtime, compiled) = compile(FetchPolicy::default());
    let first = runtime
        .instance("first", compiled, serde_json::json!({}), store)
        .unwrap();
    assert_eq!(
        state_probe(&runtime, &first, "目录", 0, "").await,
        "Ok(Some([97]))"
    );
    assert_eq!(
        state_probe(&runtime, &first, "目录", 1, "b").await,
        "Ok(())"
    );
    assert_eq!(
        state_probe(&runtime, &first, "目录", 0, "").await,
        "Ok(Some([98]))"
    );
    assert_eq!(state_probe(&runtime, &first, "目录", 4, "").await, "Ok(())");
    assert_eq!(
        state_probe(&runtime, &first, "目录", 0, "").await,
        "Ok(Some([]))"
    );
    assert_eq!(
        state_probe(&runtime, &first, "目录", 2, "").await,
        "Ok(true)"
    );
    assert_eq!(
        state_probe(&runtime, &first, "目录", 2, "").await,
        "Ok(false)"
    );
    assert_eq!(
        state_probe(&runtime, &first, "目录", 0, "").await,
        "Ok(None)"
    );
}

/// The storage backend, not the host bridge, decides which keys and values are acceptable.
#[tokio::test]
async fn borrowed_state_delegates_key_and_value_policy() {
    let (runtime, compiled) = compile(FetchPolicy::default());
    let store = Arc::new(TestState::default());
    let plugin = runtime
        .instance("first", compiled, serde_json::json!({}), store.clone())
        .unwrap();
    for key in [String::new(), "字".repeat(1024)] {
        assert_eq!(
            state_probe(&runtime, &plugin, &key, 0, "").await,
            "Ok(None)"
        );
        assert_eq!(state_probe(&runtime, &plugin, &key, 1, "a").await, "Ok(())");
        assert_eq!(
            state_probe(&runtime, &plugin, &key, 0, "").await,
            "Ok(Some([97]))"
        );
        assert_eq!(
            state_probe(&runtime, &plugin, &key, 2, "").await,
            "Ok(true)"
        );
    }
    assert_eq!(state_probe(&runtime, &plugin, "key", 3, "").await, "Ok(())");
    assert_eq!(store.0.lock().unwrap()["key"].len(), 256 * 1024 + 1);
}

struct FailingState;
impl FailingState {
    fn error(&self) -> mandara_plugin::StateStoreError {
        anyhow::anyhow!("private backend failure details").into()
    }
}
#[async_trait::async_trait]
impl mandara_plugin::StateStore for FailingState {
    async fn get(&self, _: &str) -> Result<Option<Vec<u8>>, mandara_plugin::StateStoreError> {
        Err(self.error())
    }
    async fn set(&self, _: &str, _: &[u8]) -> Result<(), mandara_plugin::StateStoreError> {
        Err(self.error())
    }
    async fn delete(&self, _: &str) -> Result<bool, mandara_plugin::StateStoreError> {
        Err(self.error())
    }
}

/// A storage failure must not disclose backend diagnostics to the guest.
#[tokio::test]
async fn state_backend_errors_are_redacted() {
    let (runtime, compiled) = compile(FetchPolicy::default());
    let plugin = runtime
        .instance(
            "test",
            compiled,
            serde_json::json!({}),
            Arc::new(FailingState),
        )
        .unwrap();
    for operation in [0, 1, 2] {
        let result = state_probe(&runtime, &plugin, "key", operation, "value").await;
        assert!(result.starts_with("Err("));
        assert!(result.contains("storage unavailable"));
        assert!(!result.contains("private backend"));
    }
}

fn state() -> Arc<dyn mandara_plugin::StateStore> {
    Arc::new(TestState::default())
}

/// No-op image store for tests: records calls, returns a fake id.
#[derive(Default)]
struct TestImages {
    count: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]

impl mandara_plugin::host::ImageStore for TestImages {
    async fn store_image(
        &self,
        bytes: Vec<u8>,
        _mime: String,
    ) -> Result<String, mandara_plugin::ImageStoreError> {
        let n = self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(format!("{:064x}", bytes.len() as u128 + n as u128))
    }
}

fn compile(policy: FetchPolicy) -> (Arc<PluginRuntime>, Arc<CompiledPlugin>) {
    let runtime = Arc::new(PluginRuntime::new(policy, Arc::new(TestImages::default())).unwrap());
    let plugin = runtime
        .compile("hello.wasm", FIXTURE)
        .expect("fixture loads");
    (runtime, plugin)
}

fn load() -> (Arc<PluginRuntime>, PluginInstance) {
    let (runtime, compiled) = compile(FetchPolicy::default());
    let instance = runtime
        .instance("test", compiled, serde_json::json!({}), state())
        .unwrap();
    (runtime, instance)
}

/// Sharing compiled code must not mix the state and configuration snapshots bound to each instance.
#[tokio::test]
async fn runtime_shares_code_and_binds_storage_to_configuration_snapshots() {
    let (runtime, compiled) = compile(FetchPolicy::default());
    let another = runtime.compile("another.wasm", FIXTURE).unwrap();
    let store = Arc::new(TestState::default());
    let first = runtime
        .instance(
            "first",
            compiled.clone(),
            serde_json::json!({"site-name":"站点一"}),
            store.clone(),
        )
        .unwrap();
    let second = runtime
        .instance(
            "second",
            compiled.clone(),
            serde_json::json!({"site-name":"站点二"}),
            state(),
        )
        .unwrap();
    let third = runtime
        .instance("third", another, serde_json::json!({}), state())
        .unwrap();
    // Compilation and binding must not execute metadata exports.
    assert!(store.0.lock().unwrap().is_empty());
    assert_eq!(runtime.name(third.compiled()).await.unwrap(), "hello");
    assert!(!first.same_registration(&second));
    assert_eq!(
        state_probe(&runtime, &first, "key", 1, "value").await,
        "Ok(())"
    );
    let updated = first.with_config(serde_json::json!({"site-name":"新站点"}));
    assert!(first.same_registration(&updated));
    assert_eq!(updated.id(), "first");
    assert_eq!(
        state_probe(&runtime, &updated, "key", 0, "").await,
        "Ok(Some([118, 97, 108, 117, 101]))"
    );
    assert_eq!(
        state_probe(&runtime, &second, "key", 0, "").await,
        "Ok(None)"
    );
    assert!(
        runtime
            .get_book(&first, "hello-1")
            .await
            .unwrap()
            .unwrap()
            .title
            .contains("站点一")
    );
    assert!(
        runtime
            .get_book(&updated, "hello-1")
            .await
            .unwrap()
            .unwrap()
            .title
            .contains("新站点")
    );
    assert!(
        runtime
            .get_book(&second, "hello-1")
            .await
            .unwrap()
            .unwrap()
            .title
            .contains("站点二")
    );
    assert_eq!(first.config()["site-name"], "站点一");
    let recreated = runtime
        .instance("first", compiled.clone(), serde_json::json!({}), state())
        .unwrap();
    assert!(!first.same_registration(&recreated));
    let foreign = Arc::new(
        PluginRuntime::new(FetchPolicy::default(), Arc::new(TestImages::default())).unwrap(),
    );
    assert!(foreign.name(&compiled).await.is_err());
    assert!(
        foreign
            .instance("invalid", compiled, serde_json::json!({}), state())
            .is_err()
    );
}

/// Keeping an instance alive must not keep the runtime or shared services alive after shutdown.
#[tokio::test]
async fn instances_do_not_retain_the_executor_or_shared_host_services() {
    let images = Arc::new(TestImages::default());
    let weak_images = Arc::downgrade(&images);
    let runtime = Arc::new(PluginRuntime::new(FetchPolicy::default(), images).unwrap());
    let weak_runtime = Arc::downgrade(&runtime);
    let compiled = runtime.compile("hello.wasm", FIXTURE).unwrap();
    let instance = runtime
        .instance("test", compiled, serde_json::json!({}), state())
        .unwrap();
    let updated = instance.with_config(serde_json::json!({"site-name":"测试站点"}));
    assert_eq!(runtime.name(instance.compiled()).await.unwrap(), "hello");
    drop(runtime);
    assert!(weak_runtime.upgrade().is_none());
    assert!(weak_images.upgrade().is_none());
    assert_eq!(instance.id(), "test");
    assert!(instance.same_registration(&updated));
}

/// Explicit options affect book and chapter exports without
/// changing the original instance's defaults.
#[tokio::test]
async fn business_exports_receive_explicit_configuration_parameters() {
    let (runtime, instance) = load();
    let configured = instance.with_config(serde_json::json!({
        "site-name": "参数配置",
        "mode": 1,
        "verbose": true,
        "spin": false,
        "tags": ["显式", "隔离"],
    }));
    let book = runtime
        .get_book(&configured, "hello-1")
        .await
        .unwrap()
        .unwrap();
    assert!(book.title.contains("参数配置"));
    assert!(book.description.as_ref().unwrap().contains("显式、隔离"));
    let chapter = runtime
        .get_chapter(&configured, "hello-content-1", 0)
        .await
        .unwrap()
        .unwrap();
    assert!(chapter.title.ends_with("（变体）"));
    let default_chapter = runtime
        .get_chapter(&instance, "hello-content-1", 0)
        .await
        .unwrap()
        .unwrap();
    assert!(!default_chapter.title.ends_with("（变体）"));
}

/// Before registration, inspect source capabilities and the
/// ordered schema, including types and defaults.
#[tokio::test]
async fn metadata_exports_run_before_registration_without_state_or_configuration() {
    let (runtime, compiled) = compile(FetchPolicy::default());
    assert_eq!(runtime.name(&compiled).await.unwrap(), "hello");
    assert_eq!(runtime.source_info(&compiled).await.unwrap().kind, "search");
    assert_eq!(
        runtime.capabilities(&compiled).await.unwrap(),
        [
            Capability::Search,
            Capability::Lookup,
            Capability::Content,
            Capability::ContentList
        ]
    );
    let fields = runtime.config_schema(&compiled).await.unwrap();
    let keys: Vec<&str> = fields.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(keys, vec!["site-name", "mode", "verbose", "spin", "tags"]);
    let site = &fields[0];
    assert!(matches!(site.kind, ConfigKind::Text));
    assert!(site.required);
    assert_eq!(site.default.as_deref(), Some("Mandara 示例库"));
    assert!(matches!(fields[1].kind, ConfigKind::EnumOptions(ref o) if o == &["default", "alt"]));
    assert!(matches!(fields[3].kind, ConfigKind::Boolean));
    assert!(matches!(fields[4].kind, ConfigKind::ListOfString));
}

/// Validate required fields, options and unknown keys, then supply typed values in schema order.
#[tokio::test]
async fn config_validation_accepts_defaults_and_rejects_bad_values() {
    let (runtime, plugin) = compile(FetchPolicy::default());
    let fields = runtime.config_schema(&plugin).await.unwrap();

    // Empty config -> healthy defaults (a default satisfies `required`).
    let normalized = validate_config(&fields, &serde_json::json!({})).unwrap();
    assert_eq!(normalized["site-name"], "Mandara 示例库");
    assert_eq!(normalized["spin"], false);

    // A required field *without* a default must be provided.
    let synthetic = vec![ConfigField {
        key: "token".into(),
        label: "Token".into(),
        kind: ConfigKind::Text,
        default: None,
        required: true,
        hint: None,
    }];
    let err = validate_config(&synthetic, &serde_json::json!({})).unwrap_err();
    assert_eq!(err.0[0].field, "token");
    let unsaved = values_from_config(&synthetic, &serde_json::json!({}));
    assert!(matches!(&unsaved[0], ConfigValue::Text(value) if value.is_empty()));
    let defaults = values_from_config(&fields, &serde_json::json!({}));
    assert!(matches!(&defaults[0], ConfigValue::Text(value) if value == "Mandara 示例库"));

    // Unknown key + wrong types + out-of-range enum index.
    let err = validate_config(
        &fields,
        &serde_json::json!({
            "site-name": 42,
            "mode": 9,
            "tags": "not-a-list",
            "bogus": true,
        }),
    )
    .unwrap_err();
    let by_field: Vec<(&str, &str)> = err
        .0
        .iter()
        .map(|e| (e.field.as_str(), e.message.as_str()))
        .collect();
    assert!(by_field.contains(&("site-name", "expected string")));
    assert!(by_field.contains(&("mode", "must be an index in 0..2 (enum options)")));
    assert!(by_field.contains(&("tags", "expected array of strings")));
    assert!(by_field.contains(&("bogus", "unknown config key")));

    // Full valid config -> normalized (defaults filled in, unknown keys
    // gone).
    let normalized = validate_config(
        &fields,
        &serde_json::json!({
            "site-name": "我的书库",
            "mode": 1,
            "verbose": true,
            "tags": ["a", "b"],
        }),
    )
    .unwrap();
    assert_eq!(normalized["site-name"], "我的书库");
    assert_eq!(normalized["mode"], 1);
    assert_eq!(normalized["verbose"], true);
    assert_eq!(normalized["tags"], serde_json::json!(["a", "b"]));
    // `spin` was missing but optional -> default applied.
    assert_eq!(normalized["spin"], false);

    let values = values_from_config(
        &fields,
        &validate_config(
            &fields,
            &serde_json::json!({ "site-name": "我的书库", "mode": 1, "tags": ["a"] }),
        )
        .unwrap(),
    );
    assert_eq!(values.len(), 5);
    assert!(matches!(&values[0], ConfigValue::Text(s) if s == "我的书库"));
    assert!(matches!(values[1], ConfigValue::EnumIndex(1)));
    assert!(matches!(values[2], ConfigValue::Boolean(false)));
    assert!(matches!(&values[4], ConfigValue::StringList(l) if l == &["a".to_string()]));
}

/// Configured search pages lead to matching metadata and
/// chapter content through distinct identifiers.
#[tokio::test]
async fn configured_search_results_resolve_to_books_and_chapters() {
    let (runtime, plugin) = load();
    let fields = runtime.config_schema(plugin.compiled()).await.unwrap();
    let config = validate_config(
        &fields,
        &serde_json::json!({ "site-name": "测试站点", "tags": ["tag1", "tag2"] }),
    )
    .unwrap();
    let plugin = plugin.with_config(config);

    let result = runtime.search_books(&plugin, "HELLO", 0, 1).await.unwrap();
    assert_eq!(result.total, 2);
    let [mandara_plugin::CatalogEntry::Single(first)] = result.items.as_slice() else {
        panic!("expected one book in the first page");
    };
    assert_eq!(first.id, "hello-1");
    assert!(first.title.contains("测试站点"));
    assert!(first.description.as_deref().unwrap().contains("tag1、tag2"));
    let page = runtime.search_books(&plugin, "HELLO", 1, 1).await.unwrap();
    let [mandara_plugin::CatalogEntry::Single(second)] = page.items.as_slice() else {
        panic!("expected one book in the second page");
    };
    assert_eq!(second.id, "hello-2");
    let by_id = runtime.get_book(&plugin, &first.id).await.unwrap().unwrap();
    assert_eq!(by_id.title, first.title);
    let choices = runtime
        .list_content(&plugin, &first.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].id, "hello-content-1");
    assert_eq!(choices[0].title, first.title);
    assert!(choices[0].available);
    let content = runtime
        .get_content(&plugin, &choices[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(content.id, "hello-content-1");
    assert_eq!(content.mode, mandara_core::model::ContentMode::Chapters);
    assert_eq!(content.chapters.len(), 2);
    assert!(
        content
            .chapters
            .iter()
            .all(|chapter| chapter.content.is_none())
    );

    let ch = runtime
        .get_chapter(&plugin, "hello-content-1", 0)
        .await
        .unwrap()
        .expect("chapter");
    assert!(ch.content.contains("测试站点"));

    // Unknown book -> None.
    assert!(
        runtime
            .get_book(&plugin, "hello-content-1")
            .await
            .unwrap()
            .is_none()
    );
    let result = runtime
        .search_books(&plugin, "no-match", 0, MAX_SEARCH_LIMIT)
        .await
        .unwrap();
    assert_eq!(result.items.len(), 0);
}

/// Across the guest boundary, an explicitly empty chapter remains distinct from an absent body.
#[tokio::test]
async fn declared_bodies_preserve_absence_and_empty_content() {
    let (runtime, plugin) = load();
    let content = runtime
        .get_content(&plugin, "hello-content-2")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(content.mode, mandara_core::model::ContentMode::Chapters);
    assert_eq!(content.chapters.len(), 3);
    assert!(content.chapters[0].content.is_some());
    assert_eq!(content.chapters[1].content, None);
    assert_eq!(content.chapters[2].content.as_deref(), Some(""));
    let empty = runtime
        .get_chapter(&plugin, &content.id, 2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(empty.content, "");
    let lazy = runtime
        .get_chapter(&plugin, &content.id, 1)
        .await
        .unwrap()
        .unwrap();
    assert!(lazy.content.contains("正文"));
}

/// A spinning guest yields to other calls and eventually exhausts its own fuel budget.
#[tokio::test]
async fn runaway_plugin_yields_to_other_calls_and_is_trapped_by_fuel() {
    // Guest computation is bounded independently of the HTTP timeout.
    let (runtime, compiled) = compile(FetchPolicy { timeout_ms: 100 });
    let plugin = runtime
        .instance("spin", compiled, serde_json::json!({}), state())
        .unwrap();
    let fields = runtime.config_schema(plugin.compiled()).await.unwrap();
    // `spin: true` makes the guest loop forever inside get_chapter.
    let config = validate_config(
        &fields,
        &serde_json::json!({ "site-name": "x", "spin": true }),
    )
    .unwrap();
    let plugin = plugin.with_config(config);
    let spin = runtime.get_chapter(&plugin, "hello-content-1", 0);
    tokio::pin!(spin);
    tokio::select! {
        biased;
        result = &mut spin => panic!("spinning guest did not yield: {result:?}"),
        result = runtime.name(plugin.compiled()) => assert_eq!(result.unwrap(), "hello"),
    }
    let err = spin.await.expect_err("spin must trap");
    match err {
        Error::Runtime(source) => {
            let msg = format!("{source:#}");
            assert!(msg.contains("fuel"), "unexpected message: {msg}");
        }
        other => panic!("expected plugin error, got {other:?}"),
    }
}
