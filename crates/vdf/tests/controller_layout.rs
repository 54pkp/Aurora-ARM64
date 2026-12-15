use vdf::controller::{LayoutDocument, MAX_ACTIONS_PER_INPUT};

#[test]
fn preserves_unknown_fields_and_ordered_duplicates() {
    let doc = LayoutDocument::parse(r#""controller_mappings" { "unknown" "a" "unknown" "b" "group" { "id" "1" } "group" { "id" "2" } }"#).unwrap();
    assert_eq!(LayoutDocument::parse(&doc.write()).unwrap(), doc);
    assert_eq!(doc.mappings().iter().filter(|(key, _)| *key == "unknown").count(), 2);
}

#[test]
fn rejects_action_amplification_through_repeated_preset_references() {
    let binding = r#""binding" "game_action Example jump""#;
    let bindings = binding.repeat(MAX_ACTIONS_PER_INPUT);
    let cfg = format!(
        r#""controller_mappings" {{ "group" {{ "id" "1" "inputs" {{ "button_a" {{ "activators" {{ "Full_Press" {{ "bindings" {{ {bindings} }} }} }} }} }} }} "preset" {{ "name" "Example" "group_source_bindings" {{ "1" "button_diamond active" "1" "button_diamond active" }} }} }}"#
    );
    assert!(LayoutDocument::parse(&cfg).is_err());
}

#[test]
fn localized_title_skips_blank_values_without_changing_ordered_bindings() {
    let cfg = r##""controller_mappings" {
        "title" "#Title_Demo"
        "localization" {
            "english" { "Title_Demo" "   " }
            "schinese" { "#Title_Demo" "  手持预设  " }
        }
        "group" { "id" "1" "inputs" { "button_a" { "activators" { "Full_Press" { "bindings" {
            "binding" "xinput_button B" "binding" "xinput_button A"
        } } } } } }
    }"##;
    let doc = LayoutDocument::parse(cfg).unwrap();
    let before = doc.write();
    assert_eq!(doc.title(), Some("手持预设"));
    let input = doc.mappings().path(&["group", "inputs", "button_a"]).unwrap();
    assert_eq!(vdf::controller::commands(input).collect::<Vec<_>>(), ["xinput_button B", "xinput_button A"]);
    assert_eq!(doc.write(), before);
    assert_eq!(LayoutDocument::parse(&before).unwrap(), doc);
}

#[test]
fn localized_title_keeps_the_existing_language_and_key_priority() {
    let cfg = r##""controller_mappings" {
        "title" " #Pad "
        "localization" {
            "schinese" { "Pad" "Other" }
            "english" { "#Pad" "Alternate" "Pad" " Primary " }
        }
    }"##;
    assert_eq!(LayoutDocument::parse(cfg).unwrap().title(), Some("Primary"));
    for name in [" ", "#", "#missing"] {
        let text = format!(r##""controller_mappings" {{ "title" "{name}" }}"##);
        assert!(LayoutDocument::parse(&text).unwrap().title().is_none());
    }
}
