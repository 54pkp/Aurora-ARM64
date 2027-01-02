//! Inspect Decky metadata only. Never import a plugin, start its backend or open its settings.

#[cfg(test)]
use super::loader::Loaded;
use serde::Deserialize;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub(super) const MAX_METADATA: u64 = 128 * 1024;
pub(super) const MAX_PLUGINS: usize = 256;
pub(super) const MAX_SAVED_ORDER: usize = MAX_PLUGINS * 2;
// Bound discovery even when a directory contains only ignored dot entries.
// Do not publish a prefix as a complete set of manifest identities.
const MAX_DISCOVERY_ENTRIES: usize = MAX_PLUGINS * 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Status {
    Unknown,
    Loaded,
    Disabled,
    Missing,
}

#[derive(Debug, Clone)]
pub(super) struct Plugin {
    pub name: String,
    pub version: Option<String>,
    pub api_version: Option<u32>,
    pub root: bool,
    pub status: Status,
    pub loaded_version: Option<String>,
}

#[derive(Default)]
pub(super) struct Inventory {
    pub version: Option<String>,
    pub loader_installed: bool,
    pub plugins: Vec<Plugin>,
    // Display only. Never use a manifest's author for identity or permissions.
    pub(super) authors: std::collections::HashMap<String, String>,
    // Positively observed ambiguous names can be retired even if another
    // directory failed to read. A generic read failure cannot prove absence.
    pub(super) ambiguous_names: std::collections::HashSet<String>,
    pub hidden_count: usize,
    pub unreadable: usize,
    pub truncated: bool,
    pub unavailable: bool,
}

#[derive(Deserialize)]
struct Manifest {
    name: String,
    api_version: Option<u32>,
    #[serde(default)]
    flags: Vec<String>,
}

#[derive(Deserialize)]
struct Package {
    version: String,
}

// Avoid oversized files, links into unrelated directories, and blocking on a FIFO.
fn metadata(path: &Path) -> Option<Vec<u8>> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file() || info.len() > MAX_METADATA {
        return None;
    }
    let mut data = Vec::new();
    file.take(MAX_METADATA + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= MAX_METADATA).then_some(data)
}

pub(super) fn valid_label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 192 && !value.chars().any(char::is_control)
}

pub(super) fn displayable(s: &str) -> bool {
    fn invisible(c: char) -> bool {
        matches!(
            c,
            '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        )
    }
    valid_label(s) && s.trim() == s && !s.chars().any(invisible)
}

// Parse optional credit separately from the security-relevant fields. A bad
// author must not cause an otherwise valid plugin to disappear or change API.
fn declared_author(bytes: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Credit {
        author: String,
    }
    let value = serde_json::from_slice::<Credit>(bytes).ok()?.author;
    displayable(&value).then_some(value)
}

impl Plugin {
    pub(super) fn parse(manifest: &[u8], package: Option<&[u8]>) -> Option<Self> {
        let Manifest {
            name,
            api_version,
            flags,
        } = serde_json::from_slice(manifest).ok()?;
        if !displayable(&name) {
            return None;
        }
        let version = package
            .and_then(|b| serde_json::from_slice::<Package>(b).ok())
            .map(|p| p.version)
            .filter(|v| displayable(v));
        Some(Self {
            name,
            version,
            api_version,
            root: flags.iter().any(|flag| flag == "root"),
            status: Status::Unknown,
            loaded_version: None,
        })
    }

    fn from_dir(dir: &Path) -> Option<(Self, Option<String>)> {
        let manifest = metadata(&dir.join("plugin.json"))?;
        let plugin = Self::parse(&manifest, metadata(&dir.join("package.json")).as_deref())?;
        Some((plugin, declared_author(&manifest)))
    }
}

/// Deduplicate and sanitize a persisted Aurora plugin order list.
pub(super) fn sanitize_saved_order(saved_order: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(saved_order.len().min(MAX_SAVED_ORDER));
    for name in saved_order {
        if out.len() >= MAX_SAVED_ORDER {
            break;
        }
        if displayable(name) && !out.iter().any(|existing| existing == name) {
            out.push(name.clone());
        }
    }
    out
}

/// Sort `items` according to Aurora's persisted `saved_order`, merging any
/// newly installed plugins gracefully at the end in case-insensitive
/// alphabetical order. Does not mutate Decky Loader's own `settings.json`.
pub(super) fn apply_saved_order<T>(items: &mut [T], saved_order: &[String], name_of: impl Fn(&T) -> &str) {
    let clean = sanitize_saved_order(saved_order);
    let rank: std::collections::HashMap<&str, usize> = clean
        .iter()
        .enumerate()
        .map(|(idx, name)| (name.as_str(), idx))
        .collect();
    items.sort_by_cached_key(|item| {
        let name = name_of(item);
        match rank.get(name) {
            Some(&pos) => (0u8, pos, String::new(), String::new()),
            None => (1u8, usize::MAX, name.to_lowercase(), name.to_owned()),
        }
    });
}

/// Compute the next persisted Aurora plugin order when moving the item at
/// `index` up or down within `current_names`. Preserves temporarily absent
/// entries from `saved_order` and merges newly installed plugins at the end.
pub(super) fn reorder_saved_order(
    saved_order: &[String],
    current_names: &[&str],
    index: usize,
    move_up: bool,
) -> Option<Vec<String>> {
    let other = if move_up {
        index.checked_sub(1)?
    } else {
        index.checked_add(1)?
    };
    let name = *current_names.get(index)?;
    let neighbor = *current_names.get(other)?;
    if !displayable(name) || !displayable(neighbor) || name == neighbor {
        return None;
    }
    let mut seen = std::collections::HashSet::with_capacity(current_names.len());
    if current_names.iter().any(|&present| displayable(present) && !seen.insert(present)) {
        return None;
    }
    let mut merged = sanitize_saved_order(saved_order);
    for &present in current_names {
        if displayable(present) && !merged.iter().any(|existing| existing == present) {
            if merged.len() >= MAX_SAVED_ORDER {
                return None;
            }
            merged.push(present.to_owned());
        }
    }
    let pos_a = merged.iter().position(|n| n == name)?;
    let pos_b = merged.iter().position(|n| n == neighbor)?;
    merged.swap(pos_a, pos_b);
    Some(merged)
}

impl Inventory {
    /// Order local plugins according to Aurora's persisted `saved_order`,
    /// merging any newly installed plugins gracefully at the end.
    pub(super) fn apply_order(&mut self, saved_order: &[String]) {
        apply_saved_order(&mut self.plugins, saved_order, |p| p.name.as_str());
    }

    pub fn scan() -> Self {
        let Some(home) = directories::BaseDirs::new() else {
            return Self {
                unavailable: true,
                ..Default::default()
            };
        };
        Self::scan_at(home.home_dir())
    }

    pub(super) fn scan_at(home: &Path) -> Self {
        let root = home.join("homebrew");
        // The bundle reader only trusts ordinary local installation roots.
        if !fs::symlink_metadata(&root).is_ok_and(|m| m.is_dir()) {
            return Self {
                unavailable: true,
                ..Default::default()
            };
        }
        let version = metadata(&root.join("services/.loader.version"))
            .and_then(|b| String::from_utf8(b).ok())
            .map(|s| s.trim().to_owned())
            .filter(|v| valid_label(v));
        let loader_installed = version.is_some()
            || fs::symlink_metadata(root.join("services/PluginLoader")).is_ok_and(|m| m.is_file());
        let mut result = Self {
            version,
            loader_installed,
            ..Default::default()
        };
        let plugins_root = root.join("plugins");
        if !fs::symlink_metadata(&plugins_root).is_ok_and(|m| m.is_dir()) {
            result.unavailable = true;
            return result;
        }
        let Ok(entries) = fs::read_dir(plugins_root) else {
            result.unavailable = true;
            return result;
        };
        let mut dirs = Vec::new();
        for (i, entry) in entries.enumerate() {
            if i >= MAX_DISCOVERY_ENTRIES {
                result.truncated = true;
                result.unavailable = true;
                return result;
            }
            let Ok(entry) = entry else {
                result.unreadable += 1;
                continue;
            };
            if entry.file_name().as_encoded_bytes().starts_with(b".") {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                result.unreadable += 1;
                continue;
            };
            if !kind.is_dir() {
                result.unreadable += usize::from(kind.is_symlink());
                continue;
            }
            dirs.push(entry.path());
        }
        // Never pair one directory's credit with another's runtime identity.
        // Ambiguous names are hidden, not resolved by whichever entry won a race.
        let mut parsed = std::collections::BTreeMap::new();
        for dir in dirs {
            if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
                result.unreadable += 1;
                continue;
            }
            let Some((plugin, author)) = Plugin::from_dir(&dir) else {
                result.unreadable += 1;
                continue;
            };
            use std::collections::btree_map::Entry;
            match parsed.entry(plugin.name.clone()) {
                Entry::Vacant(e) => { e.insert(Some((plugin, author))); }
                Entry::Occupied(mut e) => {
                    result.unreadable += 1 + usize::from(e.get().is_some());
                    result.ambiguous_names.insert(e.key().clone());
                    e.insert(None);
                }
            }
        }
        let mut valid: Vec<_> = parsed.into_values().flatten().collect();
        valid.sort_by_cached_key(|(p, _)| (p.name.to_lowercase(), p.name.clone()));
        result.truncated |= valid.len() > MAX_PLUGINS;
        for (plugin, author) in valid.into_iter().take(MAX_PLUGINS) {
            if let Some(author) = author { result.authors.insert(plugin.name.clone(), author); }
            result.plugins.push(plugin);
        }
        result
    }

    // A same-root Loader refresh failure may retain previously verified rows
    // as read-only. The disk scan can only retire old rows, never admit a
    // new row, replace its identity, reorder it, or certify its runtime status.
    pub(super) fn prune_stale_picker_rows(&mut self, observed: &Self) -> bool {
        if observed.unavailable {
            return false;
        }
        let mut retired = Vec::new();
        self.plugins.retain(|old| {
            let stale = if observed.ambiguous_names.contains(&old.name) {
                // Discovery found this conflict before the display cap was
                // applied. Truncation cannot make either manifest unique.
                true
            } else {
                let mut matches = observed.plugins.iter().filter(|p| p.name == old.name);
                let current = matches.next();
                matches.next().is_some() || match current {
                    Some(current) => {
                        // A bad/missing package.json produces no version.
                        // That is not affirmative evidence of replacement.
                        current.api_version != old.api_version
                            || current.root != old.root
                            || (current.version.is_some() && current.version != old.version)
                    }
                    // An observed mismatch is evidence even in a capped list.
                    // Absence from its display prefix is not.
                    None => !observed.truncated && observed.unreadable == 0,
                }
            };
            if stale {
                retired.push(old.name.clone());
            }
            !stale
        });
        for name in &retired {
            self.authors.remove(name);
        }
        !retired.is_empty()
    }

    // This is the disk half of an opening receipt, not a Loaded status or
    // permission. The Loader independently verifies enabled/name/version/API.
    pub(super) fn selection_is_current(&self, selected: &Plugin) -> bool {
        if self.unavailable || self.truncated || selected.version.is_none() {
            return false;
        }
        let mut found = self.plugins.iter().filter(|p| p.name == selected.name);
        found.next().is_some_and(|p| {
            p.version == selected.version
                && p.api_version == selected.api_version
                && p.root == selected.root
        }) && found.next().is_none()
    }

    // Decky identifies plugins by manifest name, never by the directory name.
    // Only a matched, successful Loader reply can assign a runtime status.
    #[cfg(test)]
    pub fn match_loaded(&mut self, list: &[Loaded]) {
        for plugin in &mut self.plugins {
            let found = list.iter().find(|p| p.name == plugin.name);
            plugin.loaded_version = found.and_then(|p| p.version.clone());
            plugin.status = match found {
                Some(p) if p.disabled => Status::Disabled,
                Some(_) => Status::Loaded,
                None => Status::Missing,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_order_is_total_even_without_a_saved_order() {
        for mut names in [vec!["z", "alpha", "Alpha"], vec!["Alpha", "z", "alpha"]] {
            apply_saved_order(&mut names, &[], |name| name);
            assert_eq!(names, ["Alpha", "alpha", "z"]);
            apply_saved_order(&mut names, &["z".to_owned()], |name| name);
            assert_eq!(names, ["z", "Alpha", "alpha"]);
        }
    }

    #[test]
    fn broken_and_ambiguous_manifests_do_not_hide_other_plugins() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("homebrew/plugins");
        for (dir, bytes) in [("a", r#"{"name":"Okay"}"#), ("b", "{"),
            ("c", r#"{"name":"Conflict","author":"One"}"#),
            ("d", r#"{"name":"Conflict","author":"Two"}"#)] {
            let p = root.join(dir);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("plugin.json"), bytes).unwrap();
        }
        let inv = Inventory::scan_at(tmp.path());
        assert_eq!(inv.plugins.len(), 1);
        assert_eq!(inv.plugins[0].name, "Okay");
        assert_eq!(inv.unreadable, 3);
        assert!(!inv.authors.contains_key("Conflict"));
        assert!(inv.ambiguous_names.contains("Conflict"));
        assert!(!inv.ambiguous_names.contains("Okay"));
    }

    #[test]
    fn duplicate_after_old_directory_prefix_does_not_look_unique() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("homebrew/plugins");
        for n in 0..MAX_SAVED_ORDER {
            fs::create_dir_all(plugins.join(format!("middle-{n:04}"))).unwrap();
        }
        for (leaf, name) in [("a-first", "Duplicate"), ("z-last", "Duplicate"), ("z-other", "Other")] {
            let dir = plugins.join(leaf);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("plugin.json"), format!(r#"{{"name":"{name}"}}"#)).unwrap();
        }
        let list = Inventory::scan_at(tmp.path());
        assert!(!list.unavailable);
        assert!(!list.truncated);
        assert_eq!(list.plugins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Other"]);
    }

    #[test]
    fn discovery_cap_returns_unavailable_not_a_partially_trusted_inventory() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("homebrew/plugins");
        fs::create_dir_all(&plugins).unwrap();
        for n in 0..=MAX_DISCOVERY_ENTRIES {
            fs::create_dir(plugins.join(format!(".ignored-{n}"))).unwrap();
        }
        let list = Inventory::scan_at(tmp.path());
        assert!(list.unavailable && list.truncated && list.plugins.is_empty());
    }

    #[test]
    fn local_opening_identity_survives_reorder_but_not_replacement_or_removal() {
        let mk = |name: &str, version: &str| {
            Plugin::parse(
                format!(r#"{{"name":"{name}","api_version":1}}"#).as_bytes(),
                Some(format!(r#"{{"version":"{version}"}}"#).as_bytes()),
            ).unwrap()
        };
        let target = mk("Wine Cellar", "0.1.7");
        let mut list = Inventory {
            plugins: vec![target.clone(), mk("Wine cellar", "0.1.7"), mk("Vela", "1.0")],
            ..Default::default()
        };
        list.apply_order(&["Vela".into()]);
        assert!(list.selection_is_current(&target));
        list.plugins.push(target.clone());
        assert!(!list.selection_is_current(&target));
        list.plugins.pop();
        let index = list.plugins.iter().position(|p| p.name == target.name).unwrap();
        list.plugins[index].root = true;
        assert!(!list.selection_is_current(&target));
        list.plugins[index] = mk("Wine Cellar", "0.1.8");
        assert!(!list.selection_is_current(&target));
        list.plugins.remove(index);
        assert!(!list.selection_is_current(&target));
    }

    #[test]
    fn failed_runtime_refresh_retires_only_stale_local_identities() {
        let mk = |name: &str, version: &str| {
            Plugin::parse(
                format!(r#"{{"name":"{name}","api_version":1}}"#).as_bytes(),
                Some(format!(r#"{{"version":"{version}"}}"#).as_bytes()),
            ).unwrap()
        };
        let keep = mk("Zulu", "1.0");
        let mut disabled = mk("Alpha", "1.0");
        disabled.status = Status::Disabled;
        let replaced = mk("Twin", "1.0");
        let removed = mk("Removed", "1.0");
        let ambiguous = mk("Ambiguous", "1.0");
        let fresh = || Inventory {
            plugins: vec![
                disabled.clone(), mk("New", "2.0"), mk("Twin", "2.0"),
                Plugin { version: None, ..keep.clone() },
            ],
            ambiguous_names: ["Ambiguous".into()].into_iter().collect(),
            ..Default::default()
        };
        let old = || Inventory {
            plugins: vec![keep.clone(), disabled.clone(), replaced.clone(), removed.clone(), ambiguous.clone()],
            authors: [
                ("Zulu".into(), "Keeper".into()),
                ("Removed".into(), "Old".into()),
                ("Ambiguous".into(), "Conflicted".into()),
            ].into_iter().collect(),
            hidden_count: 3,
            ..Default::default()
        };

        // Partial directory errors do not prove removal, but the specific
        // replacement and duplicate are positive evidence. No other rows vanish.
        let mut retained = old();
        assert!(retained.prune_stale_picker_rows(&Inventory { unreadable: 3, ..fresh() }));
        assert_eq!(retained.plugins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["Zulu", "Alpha", "Removed"]);
        assert_eq!(retained.plugins[1].status, Status::Disabled);
        assert_eq!(retained.hidden_count, 3);
        assert!(!retained.authors.contains_key("Ambiguous"));
        assert!(retained.authors.contains_key("Zulu"));

        let fully_read = Inventory {
            plugins: vec![disabled.clone(), mk("New", "2.0"), keep.clone()],
            ..Default::default()
        };
        assert!(retained.prune_stale_picker_rows(&fully_read));
        assert_eq!(retained.plugins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Zulu", "Alpha"]);
        assert!(!retained.authors.contains_key("Removed"));
        assert!(!retained.prune_stale_picker_rows(&fully_read));

        let mut retained = old();
        assert!(!retained.prune_stale_picker_rows(&Inventory {
            unavailable: true,
            ..fresh()
        }));
        assert_eq!(retained.plugins.len(), 5);
    }

    #[test]
    fn failed_refresh_retires_proven_duplicate_even_past_the_display_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("homebrew/plugins");
        let install = |dir: &str, name: &str, author: &str| {
            let dir = root.join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("plugin.json"),
                format!(r#"{{"name":"{name}","api_version":1,"author":"{author}"}}"#),
            )
            .unwrap();
            fs::write(dir.join("package.json"), br#"{"version":"1.0"}"#).unwrap();
        };
        install("zip-a", "Echo", "First");
        install("zip-b", "echo", "Second");
        install("zip-z", "Zulu", "Last");
        let mut retained = Inventory::scan_at(tmp.path());
        retained.apply_order(&["Zulu".into(), "echo".into(), "Echo".into()]);
        retained.match_loaded(&[
            Loaded { name: "Echo".into(), version: Some("1.0".into()), disabled: false },
            Loaded { name: "echo".into(), version: Some("1.0".into()), disabled: true },
        ]);
        assert_eq!(retained.authors.get("Echo").map(String::as_str), Some("First"));
        assert_eq!(retained.authors.get("echo").map(String::as_str), Some("Second"));

        install("zip-duplicate", "Echo", "Replacement");
        for n in 0..MAX_PLUGINS {
            let item = format!("Fixture {n:03}");
            install(&format!("extra-{n:03}"), &item, "Synthetic");
        }
        fs::create_dir(root.join("broken")).unwrap();
        fs::write(root.join("broken/plugin.json"), b"{").unwrap();
        let observed = Inventory::scan_at(tmp.path());
        assert!(!observed.unavailable && observed.truncated);
        assert_eq!(observed.unreadable, 3);
        assert_eq!(observed.plugins.len(), MAX_PLUGINS);
        assert!(observed.ambiguous_names.contains("Echo"));
        assert!(!observed.plugins.iter().any(|p| p.name == "Zulu"));

        assert!(retained.prune_stale_picker_rows(&observed));
        assert_eq!(
            retained.plugins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["Zulu", "echo"],
        );
        assert_eq!(retained.plugins[1].status, Status::Disabled);
        assert!(!retained.authors.contains_key("Echo"));
        assert_eq!(retained.authors.get("echo").map(String::as_str), Some("Second"));
        assert_eq!(retained.authors.get("Zulu").map(String::as_str), Some("Last"));
        assert!(!retained.prune_stale_picker_rows(&observed));
    }

    #[test]
    fn failed_refresh_with_capped_inventory_retires_only_observed_replacements() {
        let plugin = |name: &str, version: Option<&str>| Plugin {
            name: name.into(),
            version: version.map(str::to_owned),
            api_version: Some(1),
            root: false,
            status: Status::Unknown,
            loaded_version: None,
        };
        let mut retained = Inventory {
            plugins: vec![
                plugin("Beta", Some("1")),
                plugin("Delta", Some("1")),
                plugin("Gamma", Some("1")),
                plugin("Twin", Some("1")),
                plugin("twin", Some("1")),
                plugin("Zulu", Some("1")),
            ],
            authors: [
                ("Beta".into(), "Old Beta".into()),
                ("Twin".into(), "Old Twin".into()),
                ("twin".into(), "Distinct author".into()),
            ]
            .into_iter()
            .collect(),
            hidden_count: 2,
            ..Default::default()
        };
        retained.apply_order(&["Zulu".into(), "Twin".into(), "twin".into()]);
        let mut observed = Inventory {
            plugins: vec![
                Plugin { root: true, ..plugin("Beta", Some("1")) },
                plugin("Delta", Some("1")),
                plugin("Gamma", None),
                plugin("New", Some("1")),
                plugin("Twin", Some("2")),
            ],
            truncated: true,
            ..Default::default()
        };
        for n in 0..(MAX_PLUGINS - observed.plugins.len()) {
            observed.plugins.push(plugin(&format!("Fixture {n:03}"), Some("1")));
        }
        observed.apply_order(&[]);
        assert_eq!(observed.plugins.len(), MAX_PLUGINS);
        assert_eq!(observed.plugins.last().unwrap().name, "Twin");
        assert!(retained.prune_stale_picker_rows(&observed));
        assert_eq!(
            retained.plugins.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            ["Zulu", "twin", "Delta", "Gamma"],
        );
        assert_eq!(retained.plugins.last().unwrap().version.as_deref(), Some("1"));
        assert_eq!(retained.hidden_count, 2);
        assert!(!retained.authors.contains_key("Twin"));
        assert!(!retained.authors.contains_key("Beta"));
        assert_eq!(retained.authors.get("twin").map(String::as_str), Some("Distinct author"));
        assert!(!retained.prune_stale_picker_rows(&observed));
    }

    #[test]
    fn failed_refresh_then_retry_does_not_recycle_a_removed_picker_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("homebrew/plugins");
        let install = |dir: &str, name: &str, version: &str, api: u32, author: &str| {
            let dir = root.join(dir);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("plugin.json"),
                serde_json::json!({"name": name, "api_version": api, "author": author})
                    .to_string(),
            )
            .unwrap();
            fs::write(
                dir.join("package.json"),
                serde_json::json!({"version": version}).to_string(),
            )
            .unwrap();
        };
        for (dir, name, author) in [
            ("package-1", "Echo", "Original"),
            ("package-2", "echo", "Survivor"),
            ("package-3", "Gone", "Removed"),
        ] {
            install(dir, name, "1", 1, author);
        }
        let mut retained = Inventory::scan_at(tmp.path());
        let order = ["Gone".to_owned(), "echo".to_owned(), "Echo".to_owned()];
        retained.apply_order(&order);
        let gone = retained.plugins[0].clone();
        let old = retained.plugins[2].clone();
        retained.plugins[1].status = Status::Disabled;
        assert!(retained.selection_is_current(&old));
        assert!(retained.selection_is_current(&gone));
        // A malformed entry makes absence inconclusive. The old installed
        // row is retained, while two complete manifests with the same exact
        // name still prove ambiguity. A case-distinct plugin is unaffected.
        fs::rename(root.join("package-3"), root.join(".hold-3")).unwrap();
        install("package-4", "Echo", "1", 1, "Different manifest");
        fs::create_dir(root.join("broken")).unwrap();
        fs::write(root.join("broken/plugin.json"), b"{").unwrap();
        let incomplete = Inventory::scan_at(tmp.path());
        assert!(incomplete.ambiguous_names.contains("Echo"));
        assert_eq!(incomplete.unreadable, 3);
        assert!(retained.prune_stale_picker_rows(&incomplete));
        assert_eq!(
            retained.plugins.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["Gone", "echo"],
        );
        assert!(!retained.selection_is_current(&old));
        assert_eq!(retained.plugins[1].status, Status::Disabled);
        assert_eq!(retained.authors.get("echo").map(String::as_str), Some("Survivor"));
        // A second failed Loader refresh sees a clean scan with a new
        // same-name API identity. The installed-only retention may discard
        // proven removals but it must never admit the replacement.
        fs::rename(root.join("package-1"), root.join(".hold-1")).unwrap();
        fs::rename(root.join("broken"), root.join(".hold-broken")).unwrap();
        install("package-4", "Echo", "1", 2, "Different manifest");
        let mut retry = Inventory::scan_at(tmp.path());
        assert_eq!(retry.unreadable, 0);
        assert!(retained.prune_stale_picker_rows(&retry));
        assert!(!retained.selection_is_current(&old));
        assert!(!retained.selection_is_current(&gone));
        assert_eq!(retained.plugins.len(), 1);
        assert_eq!(retained.plugins[0].status, Status::Disabled);
        assert!(!retained.authors.contains_key("Echo"));
        assert!(!retained.authors.contains_key("Gone"));
        // A fresh snapshot can show the replacement if it supplies its own
        // identity. The old selection must not attach to it by name alone.
        retry.apply_order(&order);
        assert_eq!(retry.plugins[0].name, "echo");
        let replacement = &retry.plugins[1];
        assert_eq!(replacement.name, "Echo");
        assert!(retry.selection_is_current(replacement));
        assert!(!retry.selection_is_current(&old));
        assert_eq!(replacement.status, Status::Unknown);
    }
    #[test]
    fn authors_are_optional_untrusted_plain_text() {
        let ok = r#"{"name":"A","author":"小明 & Emma"}"#;
        assert_eq!(declared_author(ok.as_bytes()).as_deref(), Some("小明 & Emma"));
        for value in ["null", "1", "{}", "[]", r#""\n""#, r#"" a""#, r#""\u202eabc""#, r#""\u200b""#] {
            let bytes = format!(r#"{{"name":"A","flags":["root"],"author":{value}}}"#);
            assert!(declared_author(bytes.as_bytes()).is_none());
            assert!(Plugin::parse(bytes.as_bytes(), None).unwrap().root);
        }
        assert!(declared_author(br#"{"name":"A","author":"a","author":"b"}"#).is_none());
        assert!(!displayable(&"x".repeat(193)));
    }

    #[test]
    fn manifest_is_not_evidence_of_a_running_backend() {
        let plugin = Plugin::parse(
            br#"{"name":"LSFG-VK + SGSR","flags":["root"],"api_version":1}"#,
            Some(br#"{"version":"dev.1"}"#),
        )
        .unwrap();
        assert!(plugin.root);
        assert_eq!(plugin.version.as_deref(), Some("dev.1"));
        assert_eq!(plugin.status, Status::Unknown);
        let mut inv = Inventory {
            plugins: vec![plugin],
            ..Default::default()
        };
        inv.match_loaded(&[Loaded {
            name: "lsfg-vk-sgsr".into(),
            version: None,
            disabled: false,
        }]);
        assert_eq!(inv.plugins[0].status, Status::Missing);
        let mut loaded = Loaded {
            name: "LSFG-VK + SGSR".into(),
            version: Some("dev.0".into()),
            disabled: true,
        };
        inv.match_loaded(std::slice::from_ref(&loaded));
        assert_eq!(inv.plugins[0].status, Status::Disabled);
        loaded.disabled = false;
        inv.match_loaded(&[loaded]);
        assert_eq!(inv.plugins[0].status, Status::Loaded);
        assert_eq!(inv.plugins[0].loaded_version.as_deref(), Some("dev.0"));
        assert_eq!(inv.plugins[0].version.as_deref(), Some("dev.1"));
    }

    #[test]
    fn malformed_manifests_are_rejected_and_missing_versions_are_not_guessed() {
        for bad in [b"{}".as_slice(), br#"{"name":"   "}"#, br#"{"name":"a\nb"}"#] {
            assert!(Plugin::parse(bad, None).is_none());
        }
        // Bidi/zero-width metadata must not reach the trusted consent sheet.
        assert!(Plugin::parse(br#"{"name":"Bad\u202eName"}"#, None).is_none());
        assert!(Plugin::parse(br#"{"name":"Zero\u200bWidth"}"#, None).is_none());
        let p = Plugin::parse(br#"{"name":"Vela"}"#, Some(b"not-json")).unwrap();
        assert_eq!(p.version, None);
        assert!(!p.root);
        let p = Plugin::parse(
            br#"{"name":"Vela"}"#,
            Some(br#"{"version":"1.0\u202e"}"#),
        )
        .unwrap();
        assert_eq!(p.version, None);
    }

    #[test]
    fn saved_order_persists_user_order_and_merges_new_plugins_at_end() {
        let mk = |name: &str| Plugin {
            name: name.into(),
            version: Some("1.0.0".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        };
        let mut inv = Inventory {
            plugins: vec![mk("Alpha"), mk("Beta"), mk("Gamma"), mk("00-BrandNew"), mk("Zeta")],
            ..Default::default()
        };
        let saved = vec!["Gamma".into(), "AbsentPlugin".into(), "Alpha".into()];
        inv.apply_order(&saved);
        let names: Vec<&str> = inv.plugins.iter().map(|p| p.name.as_str()).collect();
        // Known plugins keep exact saved order; newly installed plugins merge at the end alphabetically.
        assert_eq!(names, ["Gamma", "Alpha", "00-BrandNew", "Beta", "Zeta"]);
    }

    #[test]
    fn reorder_saved_order_swaps_neighbors_preserves_absent_and_merges_new_at_end() {
        // First move with empty saved order seeds from current displayed order.
        let current = ["Beta", "Alpha", "Gamma"];
        let order = reorder_saved_order(&[], &current, 2, true).unwrap();
        assert_eq!(order, ["Beta", "Gamma", "Alpha"]);

        // Out-of-bounds moves are rejected.
        assert!(reorder_saved_order(&order, &current, 0, true).is_none());
        assert!(reorder_saved_order(&order, &current, 2, false).is_none());

        // Preserves temporarily absent plugins while merging newly installed ones at the end.
        let saved = vec!["Beta".into(), "Absent".into(), "Alpha".into()];
        let with_new = ["Beta", "Alpha", "NewPlugin"];
        let next = reorder_saved_order(&saved, &with_new, 2, true).unwrap();
        assert_eq!(next, ["Beta", "Absent", "NewPlugin", "Alpha"]);

        // Applying that order back displays ["Beta", "NewPlugin", "Alpha"] and keeps "Absent" for later.
        let mut displayed = vec!["Alpha", "Beta", "NewPlugin"];
        apply_saved_order(&mut displayed, &next, |s| s);
        assert_eq!(displayed, ["Beta", "NewPlugin", "Alpha"]);

        // Reinstalling "Absent" restores its preserved slot.
        let mut reinstalled = vec!["Alpha", "Absent", "Beta", "NewPlugin"];
        apply_saved_order(&mut reinstalled, &next, |s| s);
        assert_eq!(reinstalled, ["Beta", "Absent", "NewPlugin", "Alpha"]);
    }

    #[test]
    fn sanitize_saved_order_deduplicates_and_rejects_untrusted_entries() {
        let dirty = vec![
            "Alpha".into(),
            "   ".into(),
            "Bad\u{202e}Name".into(),
            "Alpha".into(),
            "Beta".into(),
            "Line\nBreak".into(),
        ];
        assert_eq!(sanitize_saved_order(&dirty), ["Alpha", "Beta"]);
    }

    #[test]
    fn reorder_saved_order_rejects_duplicate_plugin_names() {
        let duplicated = ["Alpha", "Beta", "Alpha"];
        assert!(reorder_saved_order(&[], &duplicated, 1, true).is_none());
        assert!(reorder_saved_order(&[], &duplicated, 0, false).is_none());
        let same_neighbors = ["Alpha", "Alpha", "Beta"];
        assert!(reorder_saved_order(&[], &same_neighbors, 2, true).is_none());
    }
}
