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

impl Inventory {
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
        let Ok(entries) = fs::read_dir(root.join("plugins")) else {
            result.unavailable = true;
            return result;
        };
        for entry in entries {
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
            if result.plugins.len() == MAX_PLUGINS {
                result.truncated = true;
                break;
            }
            match Plugin::from_dir(&entry.path()) {
                Some((plugin, author)) if !result.plugins.iter().any(|p| p.name == plugin.name) => {
                    if let Some(author) = author {
                        result.authors.insert(plugin.name.clone(), author);
                    }
                    result.plugins.push(plugin);
                }
                _ => result.unreadable += 1,
            }
        }
        result.plugins.sort_by_cached_key(|p| p.name.to_lowercase());
        result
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
}
