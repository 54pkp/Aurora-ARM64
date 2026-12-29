//! Captured Steam detail-gear vocabulary. Restrict it to this surface: "Developer"
//! elsewhere in Steam describes a game's publisher/development studio.
pub(super) fn caption(native_zh: bool, key: &str, fallback: &'static str) -> &'static str {
    if !native_zh { return fallback; }
    match key {
        "favorite" => "添加至收藏夹",
        "remove_favorite" => "从收藏夹中移除",
        "back" => "返回",
        "unhide" => "从隐藏中删除",
        "unprivate" => "取消私密标记",
        "collections" => "添加至",
        "remove_collections" => "移除出",
        "developer" => "开发者",
        _ => fallback,
    }
}

/// The real local backend may have an empty membership list. Opening that
/// list is not a removal. Never invent a member or permit a Steam VDF write.
pub(super) fn show_remove(detail: bool, editable_member: bool, local_backend: bool, steam_member: bool) -> bool {
    editable_member || (detail && (local_backend || steam_member))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w201_official_g12_lexicon_is_contextual() {
        for (k, label) in [("favorite", "添加至收藏夹"), ("collections", "添加至"),
            ("remove_collections", "移除出"), ("developer", "开发者")] {
            assert_eq!(caption(true, k, "fallback"), label);
            assert_eq!(caption(false, k, "fallback"), "fallback");
        }
        assert_eq!(caption(true, "cancel", "取消"), "取消");
    }

    #[test]
    fn w201_root_gate_truth_table_does_not_invent_remove_capability() {
        for detail in [false, true] { for local in [false, true] { for steam in [false, true] {
            assert_eq!(show_remove(detail, false, local, steam), detail && (local || steam));
            assert!(show_remove(detail, true, local, steam));
        } } }
    }
}
