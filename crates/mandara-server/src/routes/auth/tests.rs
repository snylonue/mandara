use super::*;

#[test]
fn username_validates_characters_without_length_bounds() {
    for name in ["a", "_-", &"x".repeat(128)] {
        assert_eq!(name.parse::<Username>().unwrap().as_ref(), name);
    }
    for invalid in ["", "a b", "a@b"] {
        assert!(invalid.parse::<Username>().is_err());
    }
}
