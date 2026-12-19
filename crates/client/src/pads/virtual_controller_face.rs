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

/// Read the saved face-button label preference without opening any game or device.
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
        || meta.len() as usize > MAX_BYTES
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
