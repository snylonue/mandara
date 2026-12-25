//! Guest side of the `mandara:plugin/mandara-plugin` world (v2).
//!
//! Build:
//! ```sh
//! cargo build -p hello-plugin --release --target wasm32-unknown-unknown
//! wasm-tools component new \
//!     target/wasm32-unknown-unknown/release/hello_plugin.wasm \
//!     -o plugins-built/hello.wasm
//! # copy plugins-built/hello.wasm to the server plugins dir (default: data/plugins)
//! ```
//!
//! The generated core module embeds a `component-type` custom section, so
//! `wasm-tools component new` can lift it into a component without adapters
//! (this world does not import any wasi interfaces).
//!
//! This demo plugin serves a small catalog on demand. The host passes
//! configuration values to each business call, and guest memory is per-call.
//! A state API probe
//! demonstrates explicit persistence through the host for integration tests.

wit_bindgen::generate!({
    world: "mandara-plugin",
    path: "../../crates/mandara-plugin/wit",
});

// `BookEntry`, `Chapter`, `DeclaredContent`, `SearchResult`, `ConfigField`,
// `ConfigValue` and the `Guest` trait are generated in this scope by
// generate!() (the world `use`s the types interface).

/// Configuration schema field order — the host injects values in this
/// order, so the guest maps indices back to keys.
const FIELDS: [&str; 5] = ["site-name", "mode", "verbose", "spin", "tags"];

fn field_value(config: &[ConfigValue], key: &str) -> Option<ConfigValue> {
    let idx = FIELDS.iter().position(|k| *k == key)?;
    config.get(idx).cloned()
}

fn config_string(config: &[ConfigValue], key: &str, default: &str) -> String {
    match field_value(config, key) {
        Some(ConfigValue::Text(s)) if !s.is_empty() => s,
        _ => default.to_string(),
    }
}

fn config_bool(config: &[ConfigValue], key: &str, default: bool) -> bool {
    match field_value(config, key) {
        Some(ConfigValue::Boolean(b)) => b,
        _ => default,
    }
}

fn config_enum_index(config: &[ConfigValue], key: &str) -> u32 {
    match field_value(config, key) {
        Some(ConfigValue::EnumIndex(i)) => i,
        _ => 0,
    }
}

fn config_tags(config: &[ConfigValue]) -> Vec<String> {
    match field_value(config, "tags") {
        Some(ConfigValue::StringList(tags)) => tags,
        _ => Vec::new(),
    }
}

const HELLO_BEHIND_THE_SCENES: &str = "这个插件按需提供书目和正文，行为由配置驱动：\n\n- site-name 改变书名与正文；\n- mode 切换正文变体；\n- verbose 让插件记录宿主日志；\n- tags 附加到描述中。";

fn books(config: &[ConfigValue]) -> [BookEntry; 2] {
    let site = config_string(config, "site-name", "Mandara 示例库");
    let tags = config_tags(config);
    let tail = if tags.is_empty() {
        String::new()
    } else {
        format!("（{}）", tags.join("、"))
    };
    let book1 = BookEntry {
        id: "hello-1".into(),
        title: format!("Hello Mandara（{site}）"),
        authors: vec!["Mandara Team".into()],
        description: Some(format!(
            "这是一本由 wasm 插件依据配置生成的示例书。当前配置：站点={site}，版本=default。{tail}"
        )),
        cover_url: None,
        extra: None,
        series: None,
        volume_no: 0,
    };
    let book2 = BookEntry {
            id: "hello-2".into(),
            title: "Hello Mandara·幕后".into(),
            authors: vec!["Mandara Team".into()],
            description: Some("示例插件内部机制的说明。".into()),
            cover_url: None,
            // Extended-metadata demo: known keys validate against BookExt,
            // unknown keys round-trip verbatim.
            extra: Some(
                r#"{"publisher":"Mandara Press","pub_date":"2026-08","pages":42,"future_key":{"nested":true}}"#.into(),
            ),
            series: None,
            volume_no: 0,
        };
    [book1, book2]
}

/// The plugin implementation. `Guest` is the generated trait for the
/// world-level exports.
struct HelloPlugin;

impl Guest for HelloPlugin {
    fn name() -> String {
        "hello".into()
    }

    fn source_info() -> SourceInfo {
        SourceInfo {
            kind: "search".into(),
            id_kind: "free".into(),
            id_hint: Some("示例书号：hello-1 或 hello-2".into()),
            search_hint: Some("搜索示例书名或作者".into()),
        }
    }

    /// Schema of per-instance configuration. The host renders this schema
    /// as an admin form and injects the values at the start of every business call.
    fn config_schema() -> Vec<ConfigField> {
        vec![
            ConfigField {
                key: "site-name".into(),
                label: "站点名称".into(),
                kind: mandara::plugin::types::ConfigKind::Text,
                default: Some("Mandara 示例库".into()),
                required: true,
                hint: Some("出现在推荐书目和识别提示里".into()),
            },
            ConfigField {
                key: "mode".into(),
                label: "内容版本".into(),
                kind: mandara::plugin::types::ConfigKind::EnumOptions(vec![
                    "default".into(),
                    "alt".into(),
                ]),
                default: Some("0".into()),
                required: false,
                hint: Some("章节正文的变体".into()),
            },
            ConfigField {
                key: "verbose".into(),
                label: "详细日志".into(),
                kind: mandara::plugin::types::ConfigKind::Boolean,
                default: Some("false".into()),
                required: false,
                hint: Some("每次取章时写一条宿主日志".into()),
            },
            ConfigField {
                key: "spin".into(),
                label: "死循环测试(不要开启)".into(),
                kind: mandara::plugin::types::ConfigKind::Boolean,
                default: Some("false".into()),
                required: false,
                hint: Some("开启后取章会陷入死循环，用于演示宿主超时保护".into()),
            },
            ConfigField {
                key: "tags".into(),
                label: "额外标签".into(),
                kind: mandara::plugin::types::ConfigKind::ListOfString,
                default: Some("[]".into()),
                required: false,
                hint: Some("逗号分隔，会附在书目描述中".into()),
            },
        ]
    }

    fn capabilities() -> Vec<Capability> {
        vec![
            Capability::Search,
            Capability::Lookup,
            Capability::Content,
            Capability::ContentList,
        ]
    }

    fn search_books(
        config: Vec<ConfigValue>,
        _state: &State,
        query: String,
        offset: u32,
        limit: u32,
    ) -> SearchResult {
        let query = query.trim().to_lowercase();
        let matches: Vec<_> = books(&config)
            .into_iter()
            .filter(|book| {
                book.id.contains(&query)
                    || book.title.to_lowercase().contains(&query)
                    || book
                        .authors
                        .iter()
                        .any(|author| author.to_lowercase().contains(&query))
            })
            .collect();
        SearchResult {
            total: matches.len() as u64,
            items: matches
                .into_iter()
                .skip(offset as usize)
                .take(limit as usize)
                .map(CatalogEntry::Single)
                .collect(),
        }
    }

    fn get_book(config: Vec<ConfigValue>, _state: &State, book_id: String) -> Option<BookEntry> {
        books(&config).into_iter().find(|book| book.id == book_id)
    }

    fn list_content(
        config: Vec<ConfigValue>,
        _state: &State,
        reference: String,
    ) -> Option<Vec<ContentOption>> {
        let id = match reference.as_str() {
            "hello-1" => "hello-content-1",
            "hello-2" => "hello-content-2",
            _ => return None,
        };
        let book = books(&config)
            .into_iter()
            .find(|book| book.id == reference)?;
        Some(vec![ContentOption {
            id: id.into(),
            title: book.title,
            available: true,
        }])
    }

    fn get_content(
        _config: Vec<ConfigValue>,
        _state: &State,
        content_id: String,
    ) -> Option<DeclaredContent> {
        // Accept historical aliases, but always declare the stable content ID.
        let (id, titles): (_, &[_]) = match content_id.as_str() {
            "hello-1" | "hello-content-1" => {
                ("hello-content-1", &["第一章 你好，书架", "第二章 世界很大"])
            }
            "hello-2" | "hello-content-2" => ("hello-content-2", &["幕后", "延迟加载", "空章节"]),
            _ => return None,
        };
        let chapters = titles
            .iter()
            .copied()
            .enumerate()
            .map(|(index, title)| DeclaredChapter {
                title: title.into(),
                format: "text".into(),
                content: match (id, index) {
                    ("hello-content-2", 0) => Some(HELLO_BEHIND_THE_SCENES.into()),
                    ("hello-content-2", 2) => Some(String::new()),
                    _ => None,
                },
            })
            .collect();
        Some(DeclaredContent {
            id: id.into(),
            mode: ContentMode::Chapters,
            chapters,
        })
    }

    fn get_chapter(
        config: Vec<ConfigValue>,
        state: &State,
        book_id: String,
        index: u32,
    ) -> Option<Chapter> {
        // An undeclared probe used by host tests and state API examples.
        if let Some(key) = book_id.strip_prefix("state:") {
            let content = match index {
                0 => format!("{:?}", state.get(key)),
                1 => format!(
                    "{:?}",
                    state.set(
                        key,
                        config_string(&config, "site-name", "Mandara 示例库").as_bytes(),
                    )
                ),
                2 => format!("{:?}", state.delete(key)),
                3 => format!("{:?}", state.set(key, &vec![0; 256 * 1024 + 1])),
                4 => format!("{:?}", state.set(key, &[])),
                _ => return None,
            };
            return Some(Chapter {
                title: "状态接口示例".into(),
                content,
                format: "text".into(),
            });
        }
        if config_bool(&config, "spin", false) {
            // Deliberate infinite loop: the host's epoch deadline must
            // trap this call ("Plugin timeout").
            let mut x: u64 = 0;
            loop {
                x = x.wrapping_add(1);
                if x == 0 {
                    x = 1;
                }
            }
        }
        if config_bool(&config, "verbose", false) {
            mandara::plugin::store::log(&format!("get_chapter({book_id}, {index})"));
        }
        let mode = config_enum_index(&config, "mode");
        let alt = mode == 1;
        match (book_id.as_str(), index, alt) {
            ("hello-content-1", 0, false) => Some(Chapter {
                title: "第一章 你好，书架".into(),
                content: format!(
                    "你成功加载了一个 wasm 插件！\n\n当前站点名称由配置注入：{}。\n\n这本书由 Rust 编写、以 WebAssembly 组件的形式运行在服务器上。",
                    config_string(&config, "site-name", "Mandara 示例库")
                ),
                format: "text".into(),
            }),
            ("hello-content-1", 0, true) => Some(Chapter {
                title: "第一章 你好，书架（变体）".into(),
                content: "配置里选择了 alt 版本：这一章的正文与 default 版本不同。\n\n你成功加载了一个 wasm 插件，并且配置注入生效了！".into(),
                format: "text".into(),
            }),
            ("hello-content-1", 1, false) => Some(Chapter {
                title: "第二章 世界很大".into(),
                content: "你可以用同样的方式写出自己的书籍来源插件：实现 capabilities、search-books、get-book、get-content 和 get-chapter 即可。\n\n参考 docs/plugins.md。".into(),
                format: "text".into(),
            }),
            ("hello-content-1", 1, true) => Some(Chapter {
                title: "第二章 世界很大（变体）".into(),
                content: "（alt 变体）不同配置实例可以指向同一个 wasm 文件：实例 id 是源 id，配置归属实例。".into(),
                format: "text".into(),
            }),
            ("hello-content-2", 0, _) => Some(Chapter {
                title: "幕后".into(),
                content: HELLO_BEHIND_THE_SCENES.into(),
                format: "text".into(),
            }),
            ("hello-content-2", 1, _) => Some(Chapter {
                title: "延迟加载".into(),
                content: "章节目录只提供了标题，这段正文由宿主单独下载。".into(),
                format: "text".into(),
            }),
            ("hello-content-2", 2, _) => Some(Chapter {
                title: "空章节".into(),
                content: String::new(),
                format: "text".into(),
            }),
            _ => None,
        }
    }

    fn get_series(
        _config: Vec<ConfigValue>,
        _state: &State,
        _series_id: String,
    ) -> Option<SeriesResult> {
        None
    }

    fn get_book_file(
        _config: Vec<ConfigValue>,
        _state: &State,
        _book_id: String,
    ) -> Option<BookFile> {
        // No `book-file` capability: the host never calls this. Stub.
        None
    }
}

export!(HelloPlugin);
