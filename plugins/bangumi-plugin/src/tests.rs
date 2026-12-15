use super::*;

/// Only distinct book subjects linked to the series become volumes; exclude the series itself.
#[test]
fn discovers_real_member_subjects_without_inventing_volumes() {
    let links = serde_json::from_value(serde_json::json!([
        {"id": 10, "type": 1, "relation": "单行本", "name": "第一卷"},
        {"id": 11, "type": 1, "relation": "单行本", "name": "第二卷"},
        {"id": 10, "type": 1, "relation": "单行本"},
        {"id": 20, "type": 2, "relation": "单行本"},
        {"id": 1, "type": 1, "relation": "单行本"}
    ]))
    .unwrap();
    let members = linked_books(links, 1);
    assert_eq!(members.iter().map(|m| m.id).collect::<Vec<_>>(), [10, 11]);
}
