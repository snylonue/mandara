use super::ContentPreview;
use mandara_core::model::ContentMode;
use mandara_core::source::{SourceDeclaredChapter, SourceDeclaredContent};

/// Chapter and file previews expose only content ID, mode
/// and count, even when the guest supplies prose.
#[test]
fn content_preview_excludes_bodies_and_preserves_independent_identity() {
    let preview = ContentPreview::from(SourceDeclaredContent {
        id: "content-only-id".into(),
        mode: ContentMode::Chapters,
        chapters: vec![SourceDeclaredChapter {
            title: "第一章".into(),
            format: "text".into(),
            content: Some("正文".into()),
        }],
    });
    assert_eq!(
        serde_json::to_value(preview).unwrap(),
        serde_json::json!({
            "id": "content-only-id", "mode": "chapters", "chapter_count": 1
        })
    );
    // File-mode content has no chapters to count.
    let file = ContentPreview::from(SourceDeclaredContent {
        id: "download".into(),
        mode: ContentMode::File,
        chapters: vec![],
    });
    assert_eq!(
        serde_json::to_value(file).unwrap(),
        serde_json::json!({
            "id": "download", "mode": "file", "chapter_count": 0
        })
    );
}
