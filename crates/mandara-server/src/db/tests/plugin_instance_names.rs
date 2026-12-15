use diesel::connection::SimpleConnection;
use diesel::prelude::*;

use crate::schema::{book_files, books, plugin_state, series};

diesel::table! {
    plugin_instances (id) {
        id -> Text,
        name -> Text,
        config -> Text,
        enabled -> BigInt,
    }
}

/// Replacing instance names with UUIDs keeps metadata, content
/// and state attached to the right sources.
#[test]
fn upgrade_preserves_independent_sources_state_and_local_uploads() {
    let conn = &mut SqliteConnection::establish(":memory:").unwrap();
    conn.batch_execute("PRAGMA foreign_keys = ON;").unwrap();
    for migration in sqlx::migrate!("./migrations")
        .iter()
        .take_while(|m| m.version < 29)
    {
        conn.batch_execute(migration.sql.as_ref()).unwrap();
    }
    conn.batch_execute(
        "INSERT INTO plugin_instances (id, wasm_file, config, enabled) VALUES
           ('目录 / #1', 'demo.wasm', '{}', 1), ('正文', 'demo.wasm', '{\"mode\":1}', 0),
           ('local', 'missing.wasm', '{}', 1);
         INSERT INTO plugin_state VALUES ('正文', 'key', X'00FF');
         INSERT INTO series (id, title, meta_source, meta_external_id) VALUES ('s', '系列', '目录 / #1', 'upstream');
         INSERT INTO books (id, title, series_id, meta_source, meta_external_id) VALUES ('b', '书', 's', '目录 / #1', 'vol');
         INSERT INTO book_files (id, book_id, source, external_id, label, visibility) VALUES
           ('a', 'b', '正文', 'one', '正文 虚拟', 'public'),
           ('b', 'b', '正文', 'two', '校对版', 'public'),
           ('c', 'b', 'local', 'c', '上传', 'private'),
           ('d', 'b', 'local', 'd', '公开上传', 'public');",
    ).unwrap();
    conn.batch_execute(include_str!(
        "../../../migrations/0029_plugin_instance_names.sql"
    ))
    .unwrap();
    let id_for = |conn: &mut SqliteConnection, name: &str| {
        let id = plugin_instances::table
            .filter(plugin_instances::name.eq(name))
            .select(plugin_instances::id)
            .first::<String>(conn)
            .unwrap();
        let uuid = uuid::Uuid::parse_str(&id).unwrap();
        assert_eq!(uuid.get_version_num(), 4);
        assert_eq!(uuid.get_variant(), uuid::Variant::RFC4122);
        assert_eq!(uuid.simple().to_string(), id);
        id
    };
    let meta = id_for(conn, "目录 / #1");
    let content = id_for(conn, "正文");
    assert_ne!(meta, content);
    id_for(conn, "local");
    assert_eq!(
        books::table
            .select(books::meta_source)
            .first::<Option<String>>(conn)
            .unwrap()
            .unwrap(),
        meta
    );
    assert_eq!(
        series::table
            .select(series::meta_source)
            .first::<Option<String>>(conn)
            .unwrap()
            .unwrap(),
        meta
    );
    assert_eq!(
        plugin_instances::table
            .find(&content)
            .select((plugin_instances::config, plugin_instances::enabled))
            .first::<(String, i64)>(conn)
            .unwrap(),
        ("{\"mode\":1}".into(), 0)
    );
    assert_eq!(
        plugin_state::table
            .find((&content, "key"))
            .select(plugin_state::value)
            .first::<Vec<u8>>(conn)
            .unwrap(),
        [0, 255]
    );
    let files = book_files::table
        .order(book_files::id)
        .select((book_files::source, book_files::label))
        .load::<(String, String)>(conn)
        .unwrap();
    assert_eq!(
        files,
        vec![
            (content.clone(), String::new()),
            (content, "校对版".into()),
            ("local".into(), "上传".into()),
            ("local".into(), "公开上传".into()),
        ]
    );
}
