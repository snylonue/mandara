use super::*;
use mandara_plugin::{CatalogEntry, SeriesEntry};

impl PluginService<'_> {
    pub async fn register_fixture(
        &self,
        id: &str,
        wasm_file: &str,
    ) -> Result<InstanceInfo, ApiError> {
        self.insert_instance(id, wasm_file, id).await
    }
}

#[test]
fn declarations_require_an_identity_and_a_directory_only_for_chapter_mode() {
    let empty = |id: &str, mode| SourceDeclaredContent {
        id: id.into(),
        mode,
        chapters: vec![],
    };
    assert!(validate_declaration(empty(" \t", ContentMode::File)).is_err());
    assert!(validate_declaration(empty("volume", ContentMode::Chapters)).is_err());
    assert!(validate_declaration(empty("volume", ContentMode::File)).is_ok());
}

fn book() -> BookEntry {
    BookEntry {
        id: "external".into(),
        title: "书籍".into(),
        authors: vec!["作者".into()],
        description: Some("简介".into()),
        cover_url: None,
        extra: None,
        series: None,
        volume_no: 0,
    }
}

fn series() -> SeriesEntry {
    SeriesEntry {
        id: "series".into(),
        title: "系列".into(),
        authors: vec![],
        description: None,
        cover_url: None,
        extra: None,
    }
}

/// Mixed search hits retain catalog order and duplicates, and even an empty page retains the total.
#[test]
fn search_boundary_returns_the_final_read_model_in_catalog_order() {
    let result = SearchResponse::try_from(mandara_plugin::SearchResult {
        total: 100,
        items: vec![
            CatalogEntry::Single(book()),
            CatalogEntry::Series(series()),
            CatalogEntry::Single(book()),
        ],
    })
    .unwrap();
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        serde_json::json!({
            "total": 100,
            "items": [
                {"kind": "book", "id": "external", "title": "书籍", "authors": ["作者"], "description": "简介", "cover_url": null, "book_id": null},
                {"kind": "series", "id": "series", "title": "系列", "authors": [], "description": null, "cover_url": null, "book_id": null},
                {"kind": "book", "id": "external", "title": "书籍", "authors": ["作者"], "description": "简介", "cover_url": null, "book_id": null}
            ]
        })
    );
    let empty = SearchResponse::try_from(mandara_plugin::SearchResult {
        total: 100,
        items: vec![],
    })
    .unwrap();
    assert_eq!(empty.total, 100);
    assert!(empty.items.is_empty());
}

/// Reject malformed book and series entries before attaching any local library identifiers.
#[test]
fn search_boundary_rejects_invalid_entries_before_library_annotation() {
    let mut empty_book = book();
    empty_book.id.clear();
    let mut bad_volume = book();
    bad_volume.volume_no = 1;
    let mut bad_extra = book();
    bad_extra.extra = Some("[]".into());
    let mut bad_parent = book();
    bad_parent.series = Some(series());
    let mut empty_series = series();
    empty_series.id.clear();
    let mut bad_series_extra = series();
    bad_series_extra.extra = Some("[]".into());
    for invalid in [
        CatalogEntry::Single(empty_book),
        CatalogEntry::Single(bad_volume),
        CatalogEntry::Single(bad_extra),
        CatalogEntry::Single(bad_parent),
        CatalogEntry::Series(empty_series),
        CatalogEntry::Series(bad_series_extra),
    ] {
        assert!(
            SearchResponse::try_from(mandara_plugin::SearchResult {
                total: 2,
                items: vec![CatalogEntry::Single(book()), invalid],
            })
            .is_err()
        );
    }
}
