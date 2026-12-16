use super::*;

/// Racing source deletion and reference creation cannot leave
/// dangling links regardless of commit order.
#[tokio::test]
async fn independent_writers_cannot_orphan_references_in_either_commit_order() {
    use diesel_async::SimpleAsyncConnection as _;
    let dir = tempdir("mandara-source-writers-");
    let path = dir.path().join("library.db");
    run_migrations(&path).await.unwrap();
    let pool = connect_diesel(&path).unwrap();
    let mut importer = pool.get().await.unwrap();
    let mut remover = pool.get().await.unwrap();
    importer.batch_execute("INSERT INTO sources(id,kind,wasm_file) VALUES ('a','plugin','a.wasm'), ('b','plugin','b.wasm');
        INSERT INTO plugin_state VALUES ('a','key',X'00'),('b','key',X'01');
        INSERT INTO books(id,title,meta_source) VALUES ('v','书','a');").await.unwrap();
    assert!(
        remover
            .batch_execute("DELETE FROM sources WHERE id='a'")
            .await
            .is_err()
    );
    assert!(
        remover
            .batch_execute("UPDATE sources SET id='changed' WHERE id='b'")
            .await
            .is_err()
    );
    remover
        .batch_execute("DELETE FROM sources WHERE id='b'")
        .await
        .unwrap();
    for stale in [
        "INSERT INTO book_files(id, book_id, source, external_id) VALUES ('f','v','b','ext')",
        "INSERT INTO series(id,title,meta_source) VALUES ('s','系列','b')",
        "UPDATE books SET meta_source='b'",
        "INSERT INTO plugin_state VALUES ('b','key',X'02')",
    ] {
        assert!(importer.batch_execute(stale).await.is_err(), "{stale}");
    }
    let mut conn = open(&path).await;
    let valid: bool = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM plugin_state)=1
        AND EXISTS (SELECT 1 FROM plugin_state WHERE instance_id='a' AND value=X'00')
        AND NOT EXISTS (SELECT 1 FROM pragma_foreign_key_check)",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert!(valid);
}
