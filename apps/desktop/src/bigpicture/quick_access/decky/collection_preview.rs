//! One native, read-only projection per authorized view. Never serialize a
//! Shelf, its owner, or a key used by Aurora's library UI.
use super::context::{MAX_BYTES, title};
use serde_json::{Value, json};
use std::collections::{BTreeSet, hash_map::RandomState};
use std::hash::BuildHasher;
use std::sync::OnceLock;

pub(super) struct Preview {
    owner: u64,
    scope: String,
}

impl Preview {
    /// approved_owner must come from a native decision for this exact view.
    /// A public method, manifest flag or dataset permission is insufficient.
    pub(super) fn for_view(owner: u64, approved_owner: Option<u64>, plugin: &str) -> Option<Self> {
        if owner == 0 || approved_owner != Some(owner) || plugin.is_empty() {
            return None;
        }
        // Process-local pseudonym for a plugin's ephemeral WebView. It is
        // neither a persistent account identifier nor a permission token.
        static KEY: OnceLock<RandomState> = OnceLock::new();
        let tag = KEY.get_or_init(RandomState::new).hash_one((plugin, owner));
        Some(Self {
            owner,
            scope: format!("local-{tag:016x}"),
        })
    }

    /// Run only inside the existing blocking worker. No polling or writes.
    #[cfg(target_arch = "aarch64")]
    pub(super) fn extend(self, info: &mut Value) {
        if info["syntheticOnly"] == true || !info["apps"].is_array() {
            return;
        }
        let Ok(shelf) = client::collections::local::Shelf::load(self.owner) else {
            return;
        };
        let groups = shelf
            .groups()
            .iter()
            .enumerate()
            .map(|(i, entry)| (shelf.id(i), entry.name.as_str(), &entry.games));
        self.project(info, groups, MAX_BYTES);
    }

    #[cfg(not(target_arch = "aarch64"))]
    pub(super) fn extend(self, _info: &mut Value) {}

    fn project<'a>(
        self,
        info: &mut Value,
        groups: impl Iterator<Item = (u64, &'a str, &'a BTreeSet<u32>)>,
        limit: usize,
    ) -> Option<()> {
        if info["syntheticOnly"] == true || info.get("accountScope").is_some() || info.get("collections").is_some() {
            return None;
        }
        let mut visible = BTreeSet::new();
        for app in info.get("apps")?.as_array()? {
            let id = u32::try_from(app.get("appid")?.as_u64()?).ok()?;
            if id == 0
                || !visible.insert(id)
                || app.get("hidden").is_some_and(|v| v != false)
                || app.get("private").is_some_and(|v| v != false)
                || title(app.get("display_name")?.as_str()?).is_none()
            {
                return None;
            }
        }
        let mut rows = Vec::new();
        let owner = self.owner.to_string();
        let mut remaining = limit
            .min(MAX_BYTES)
            .checked_sub(serde_json::to_vec(&*info).ok()?.len())?;
        remaining = remaining.checked_sub(br#","accountScope":"","collections":[]"#.len() + self.scope.len())?;
        for (id, name, games) in groups {
            // Shelf::load validates uniqueness, IDs and lengths. Refuse a
            // partial snapshot rather than publish an incomplete group.
            if title(name)? != name
                || name.split(|c: char| !c.is_ascii_digit()).any(|s| s == owner)
                || games.len() > remaining
                || !games.is_subset(&visible)
            {
                return None;
            }
            let row = json!({"id":id.to_string(),"name":name,"appids":games});
            remaining = remaining.checked_sub(serde_json::to_vec(&row).ok()?.len() + usize::from(!rows.is_empty()))?;
            rows.push(row);
        }
        info["accountScope"] = Value::String(self.scope);
        info["collections"] = Value::Array(rows);
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> Preview {
        Preview::for_view(718, Some(718), "Fixture").unwrap()
    }

    #[test]
    fn requires_same_account_and_separates_plugins() {
        assert!(Preview::for_view(0, Some(0), "Fixture").is_none());
        assert!(Preview::for_view(718, None, "Fixture").is_none());
        assert!(Preview::for_view(718, Some(719), "Fixture").is_none());
        assert_eq!(view().scope, view().scope);
        assert_ne!(
            view().scope,
            Preview::for_view(719, Some(719), "Fixture").unwrap().scope
        );
        assert_ne!(view().scope, Preview::for_view(718, Some(718), "Other").unwrap().scope);
    }

    #[test]
    fn full_projection_or_nothing_at_exact_json_budget() {
        let base = json!({"apps":[{"appid":1,"display_name":"Example"}]});
        let mut info = base.clone();
        let games = BTreeSet::from([1]);
        let groups = [(0, "收藏", &games), (9007199254740993, "A \"B\"", &games)];
        view().project(&mut info, groups.into_iter(), MAX_BYTES).unwrap();
        assert_eq!(info["collections"][1]["id"], "9007199254740993");
        let len = serde_json::to_vec(&info).unwrap().len();
        let mut exact = base.clone();
        view().project(&mut exact, groups.into_iter(), len).unwrap();
        assert_eq!(exact, info);
        let mut short = base.clone();
        assert!(view().project(&mut short, groups.into_iter(), len - 1).is_none());
        assert_eq!(short, base);
    }

    #[test]
    fn reject_partial_private_or_conflicting_data() {
        let public = BTreeSet::from([1]);
        let hidden = BTreeSet::from([2]);
        for (name, members) in [("Private", &hidden), ("user@example", &public), ("Shelf 718", &public)] {
            let mut info = json!({"apps":[{"appid":1,"display_name":"Example"}]});
            let base = info.clone();
            let rows = [(0, "OK", &public), (1, name, members)];
            assert!(view().project(&mut info, rows.into_iter(), MAX_BYTES).is_none());
            assert_eq!(info, base);
        }
        for mut info in [
            json!({}),
            json!({"apps":[],"syntheticOnly":true}),
            json!({"apps":[],"accountScope":"old"}),
            json!({"apps":[{"appid":1,"display_name":"Hidden","hidden":true}]}),
            json!({"apps":[{"appid":1,"display_name":"Private","private":true}]}),
        ] {
            let before = info.clone();
            assert!(view().project(&mut info, std::iter::empty(), MAX_BYTES).is_none());
            assert_eq!(info, before);
        }
    }
}
