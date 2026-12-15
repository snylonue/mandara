use super::*;

/// Concurrent writes of identical bytes yield the same digest and one complete object on disk.
#[tokio::test]
async fn concurrent_puts_publish_a_single_complete_object() {
    let dir = crate::test_support::tempdir("mandara-objects-");
    let store = BlobStore::new(dir.path().join("files"));
    let bytes = vec![42; 1024 * 1024];
    let (a, b) = tokio::join!(store.put(&bytes), store.put(&bytes));
    let digest = a.unwrap();
    assert_eq!(b.unwrap(), digest);
    assert_eq!(store.get(&digest).await.unwrap().unwrap(), bytes);
    let path = store.path(&digest);
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1
    );
}
