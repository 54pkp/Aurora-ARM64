//! Aurora-local virtual controller face-label preferences shared by Settings
//! and launch. Target or unrelated preference fields do not set face labels.

use super::emulation::FaceButtonLayout;
use model::AppId;
use std::path::Path;

pub const FILENAME: &str = "game_virtual_controllers.json";
pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_BYTES: usize = 256 * 1024;

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct SavedVirtualControllerGame {
    face_layout: Option<FaceButtonLayout>,
}

#[derive(serde::Deserialize)]
#[serde(default)]
struct SavedVirtualControllerStore {
    schema_version: u32,
    global_face_layout: FaceButtonLayout,
    games: std::collections::BTreeMap<AppId, SavedVirtualControllerGame>,
}

impl Default for SavedVirtualControllerStore {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            global_face_layout: FaceButtonLayout::default(),
            games: std::collections::BTreeMap::new(),
        }
    }
}

/// No per-title value means inheritance; a saved Xbox value is just as
/// explicit as a saved Nintendo value (including older files).
pub fn resolve_face_layout(explicit: Option<FaceButtonLayout>, global: FaceButtonLayout) -> FaceButtonLayout {
    explicit.unwrap_or(global)
}

/// Read the saved face-button label preference without opening any game or device
/// from Aurora's `game_virtual_controllers.json` (per-game entry first, falling back to
/// `global_face_layout`). Returns `None` when the file is absent, invalid, or unreadable.
pub fn load_saved_face_layout_from_path(
    path: &Path,
    app_id: AppId,
) -> Option<FaceButtonLayout> {
    if app_id == 0 {
        return None;
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink()
        || !meta.file_type().is_file()
        || meta.len() > MAX_BYTES as u64
    {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let store = serde_json::from_str::<SavedVirtualControllerStore>(&raw).ok()?;
    if store.schema_version != SCHEMA_VERSION {
        return None;
    }
    let explicit = store.games.get(&app_id).and_then(|game| game.face_layout);
    Some(resolve_face_layout(explicit, store.global_face_layout))
}

#[cfg(test)]
mod tests {
    use super::*;
    use FaceButtonLayout::{NintendoABXY, XboxABXY};

    #[test]
    fn w53_m29e_virtual_face_layout_resolves_swaps_and_fails_closed_on_invalid_store() {
        assert_eq!(resolve_face_layout(None, XboxABXY), XboxABXY);
        assert_eq!(resolve_face_layout(None, NintendoABXY), NintendoABXY);
        assert_eq!(resolve_face_layout(Some(XboxABXY), NintendoABXY), XboxABXY);
        assert_eq!(resolve_face_layout(Some(NintendoABXY), XboxABXY), NintendoABXY);

        let dir = tempfile::tempdir().expect("synthetic virtual controller face dir");
        let path = dir.path().join(FILENAME);
        assert_eq!(load_saved_face_layout_from_path(&path, 42), None);
        assert_eq!(load_saved_face_layout_from_path(dir.path(), 42), None);

        // Global Xbox -> Nintendo swap updates target-only and unconfigured games
        // while keeping explicit per-game overrides intact.
        std::fs::write(
            &path,
            r#"{"schema_version":1,"global_face_layout":"XboxABXY","games":{"10":{"target":"xbox_series"},"42":{"face_layout":"XboxABXY"},"77":{"face_layout":null}}}"#,
        )
        .unwrap();
        assert_eq!(load_saved_face_layout_from_path(&path, 10), Some(XboxABXY));
        assert_eq!(load_saved_face_layout_from_path(&path, 42), Some(XboxABXY));
        assert_eq!(load_saved_face_layout_from_path(&path, 77), Some(XboxABXY));
        assert_eq!(load_saved_face_layout_from_path(&path, 99), Some(XboxABXY));
        assert_eq!(load_saved_face_layout_from_path(&path, 0), None);

        std::fs::write(
            &path,
            r#"{"schema_version":1,"global_face_layout":"NintendoABXY","games":{"10":{"target":"xbox_series"},"42":{"face_layout":"XboxABXY"},"77":{"face_layout":null}}}"#,
        )
        .unwrap();
        assert_eq!(load_saved_face_layout_from_path(&path, 10), Some(NintendoABXY));
        assert_eq!(load_saved_face_layout_from_path(&path, 42), Some(XboxABXY));
        assert_eq!(load_saved_face_layout_from_path(&path, 77), Some(NintendoABXY));
        assert_eq!(load_saved_face_layout_from_path(&path, 99), Some(NintendoABXY));

        // Fail-closed on bad schema, malformed JSON, unknown enum, and oversized files.
        for bad in [
            "{",
            r#"{"schema_version":0,"global_face_layout":"NintendoABXY"}"#,
            r#"{"schema_version":2,"global_face_layout":"NintendoABXY"}"#,
            r#"{"schema_version":1,"global_face_layout":"UnknownLayout"}"#,
            r#"{"schema_version":1,"global_face_layout":"XboxABXY","games":{"42":{"face_layout":"UnknownLayout"}}}"#,
        ] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(load_saved_face_layout_from_path(&path, 42), None);
        }

        std::fs::write(&path, vec![b' '; MAX_BYTES + 1]).unwrap();
        assert_eq!(load_saved_face_layout_from_path(&path, 42), None);
    }
    #[test]
    fn w53_m49d_target_switch_preserves_explicit_face_labels_across_recovery() {
        use super::super::emulation::FaceButton::{East, North, South, West};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILENAME);
        let before = r#"{"schema_version":1,"global_face_layout":"NintendoABXY","games":{"101":{"target":"xbox_360","face_layout":"XboxABXY"},"202":{"target":"deck"}}}"#;
        let after = r#"{"schema_version":1,"global_face_layout":"NintendoABXY","games":{"101":{"target":"deck","face_layout":"XboxABXY"},"202":{"target":"xbox_360"}}}"#;
        let physical = [South, East, West, North];

        std::fs::write(&path, before).unwrap();
        let explicit = load_saved_face_layout_from_path(&path, 101).unwrap();
        let inherited = load_saved_face_layout_from_path(&path, 202).unwrap();
        assert_eq!(physical.map(|button| explicit.remap_face(button)), physical);
        assert_eq!(physical.map(|button| inherited.remap_face(button)), [East, South, North, West]);

        // Unreadable transient content must not look like either layout.
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(load_saved_face_layout_from_path(&path, 101), None);
        assert_eq!(load_saved_face_layout_from_path(&path, 202), None);

        std::fs::write(&path, after).unwrap();
        assert_eq!(load_saved_face_layout_from_path(&path, 101), Some(explicit));
        assert_eq!(load_saved_face_layout_from_path(&path, 202), Some(inherited));
        let physical_mask = 0x1000 | 0x4000 | 0x0400 | 0x0001;
        assert_eq!(explicit.remap_xinput_mask(physical_mask), physical_mask);
        assert_eq!(inherited.remap_xinput_mask(physical_mask), 0x2000 | 0x8000 | 0x0400 | 0x0001);
    }
    #[test]
    fn m57f_saved_face_switch_keeps_prompts_and_distinct_manual_and_missing_bindings() {
        use super::super::emulation::{EmulatedDevice, EmulationProfile, FaceButton, GlyphSet};
        use crate::{Control, LayoutDocument, Output};
        use FaceButton::{South, East, West, North};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILENAME);
        let mut doc = LayoutDocument::automatic();
        doc.set_binding(Control::A, &Output::Pad(Control::LB));
        doc.set_binding(Control::B, &Output::Unassigned);
        doc.set_binding(Control::X, &Output::Pad(Control::RB));
        // Y is genuinely absent (not an explicit Unassigned). Do not invent a
        // binding or use the face-label preference to rewrite manual outputs.
        let saved_doc = doc.write();
        let faces = [South, East, West, North];
        let bits = [0x1000, 0x2000, 0x4000, 0x8000];
        let controls = [Control::A, Control::B, Control::X, Control::Y];
        for global in [XboxABXY, NintendoABXY, XboxABXY] {
            let source = serde_json::json!({
                "schema_version":1, "global_face_layout":global,
                "games":{
                    "101":{"target":"xbox_series","face_layout":"XboxABXY"},
                    "202":{"target":"xbox_360","face_layout":null},
                    "303":{"target":"xbox_360","face_layout":"NintendoABXY"}
                }
            });
            std::fs::write(&path, serde_json::to_vec(&source).unwrap()).unwrap();
            for (app, expected) in [(101, XboxABXY), (202, global), (303, NintendoABXY), (404, global)] {
                let layout = load_saved_face_layout_from_path(&path, app).unwrap();
                assert_eq!(layout, expected);
                let swapped = expected == NintendoABXY;
                let indices = if swapped { [1,0,3,2] } else { [0,1,2,3] };
                let labels = if swapped { ["B","A","Y","X"] } else { ["A","B","X","Y"] };
                for target in [EmulatedDevice::Xbox360, EmulatedDevice::XboxSeries, EmulatedDevice::Xbox360] {
                    let profile = EmulationProfile::for_device(target)
                        .with_nintendo_face_swap(layout.is_swapped());
                    let glyph = profile.effective_glyph_labels();
                    let descriptor = profile.to_inputplumber_descriptor().unwrap();
                    assert_eq!([glyph.south,glyph.east,glyph.west,glyph.north], labels);
                    assert_eq!(profile.effective_glyph_set(), if swapped {GlyphSet::Nintendo} else {GlyphSet::Xbox});
                    assert_eq!(descriptor.face_layout_swapped, swapped);
                    assert_eq!(descriptor.button_mappings.len(), if swapped {4} else {0});
                    let restored = LayoutDocument::parse(&saved_doc).unwrap();
                    let map = restored.legacy_map();
                    let outputs = [Some(Output::Pad(Control::LB)),Some(Output::Unassigned),
                        Some(Output::Pad(Control::RB)),None];
                    for (i, face) in faces.into_iter().enumerate() {
                        let destination = indices[i];
                        let actual = profile.face_layout.remap_face(face);
                        assert_eq!(actual, faces[destination]);
                        assert_eq!(profile.face_layout.remap_xinput_mask(bits[i] | 0x0401),
                            bits[destination] | 0x0401);
                        if swapped {
                            let mapping = &descriptor.button_mappings[i];
                            assert_eq!(mapping.source, face.inputplumber_name());
                            assert_eq!(mapping.target, actual.inputplumber_name());
                        }
                        assert_eq!(map.0.get(&controls[destination]).map(|v| v.as_slice()),
                            outputs[destination].as_ref().map(std::slice::from_ref));
                    }
                    assert_eq!(restored.write(), saved_doc);
                    assert_eq!(doc.write(), saved_doc);
                }
            }
        }
        assert_eq!(load_saved_face_layout_from_path(&path, 0), None);
    }
}
