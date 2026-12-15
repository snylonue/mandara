use super::*;

/// A brief is the metadata flattened into the top level plus a
/// sibling `volume_count`; publication status stays inside `ext`.
#[test]
fn series_brief_flattens_metadata_and_adds_a_volume_count() {
    let brief = serde_json::to_value(SeriesBrief {
        metadata: SeriesMeta {
            id: "series".into(),
            title: "系列".into(),
            authors: mandara_core::Authors(vec!["作者".into()]),
            description: None,
            cover_url: None,
            ext: SeriesExt::from_value(serde_json::json!({"status": "ongoing"})).unwrap(),
            created_at: chrono::Utc::now(),
        },
        volume_count: 3,
    })
    .unwrap();
    assert_eq!(brief["id"], "series");
    assert_eq!(brief["authors"], serde_json::json!(["作者"]));
    assert_eq!(brief["volume_count"], 3);
    assert_eq!(brief["ext"]["status"], "ongoing");
    assert!(brief.get("metadata").is_none(), "metadata fields are flat");
    assert!(brief.get("status").is_none(), "status stays inside ext");
}
