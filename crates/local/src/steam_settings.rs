//! A few of Steam's own switches that live in `config/config.vdf`, read and
//! changed in place (Steam reads them at start; Valve's engine on the
//! headless host too).
//!
//! Edits touch one line only (or add it) and are checked by parsing the
//! result before it replaces the file. Steam must not be running: it
//! rewrites the file from memory.

use std::path::Path;

const STEAM: &[&str] = &["InstallConfigStore", "Software", "Valve", "Steam"];
const SHADERS: &[&str] = &["InstallConfigStore", "Software", "Valve", "Steam", "ShaderCacheManager"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    /// Settings > Downloads > Allow downloads during gameplay. With it on,
    /// the engine keeps starting and suspending game updates and shader
    /// downloads while a game runs.
    DownloadsDuringGameplay,
    /// Settings > Downloads > Shader Pre-Caching: download shaders other
    /// players' games compiled for the same GPU and driver.
    ShaderPreCaching,
    /// Settings > Downloads > Allow background processing of Vulkan shaders.
    ShaderBackgroundProcessing,
}

impl Setting {
    fn place(self) -> (&'static [&'static str], &'static str) {
        match self {
            Setting::DownloadsDuringGameplay => (STEAM, "AllowDownloadsDuringGameplay"),
            Setting::ShaderPreCaching => (SHADERS, "EnableShaderManagement"),
            Setting::ShaderBackgroundProcessing => (SHADERS, "EnableShaderBackgroundProcessing"),
        }
    }

    /// Steam's value when the key isn't in the file.
    fn default(self) -> bool {
        !matches!(self, Setting::DownloadsDuringGameplay)
    }
}

fn config(root: &Path) -> std::path::PathBuf {
    root.join("config").join("config.vdf")
}

fn decode_vdf_lossy(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Some(String::from_utf8_lossy(rest).into_owned());
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        if rest.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return Some(String::from_utf16_lossy(&units));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        if rest.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return Some(String::from_utf16_lossy(&units));
    }
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn parse_bool(raw: &str) -> Option<bool> {
    let v = raw.trim();
    if v.is_empty() {
        return None;
    }
    if let Ok(n) = v.parse::<i64>() {
        return Some(n != 0);
    }
    if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("on") {
        return Some(true);
    }
    if v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("off") {
        return Some(false);
    }
    None
}

fn get_from_str(text: &str, s: Setting) -> Option<bool> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let doc = vdf::parse(body).ok()?;
    let (section, key) = s.place();
    let raw = doc.path(section).and_then(|sec| sec.str(key));
    Some(raw.and_then(parse_bool).unwrap_or_else(|| s.default()))
}

fn get_from_bytes(bytes: &[u8], s: Setting) -> Option<bool> {
    let text = decode_vdf_lossy(bytes)?;
    get_from_str(&text, s)
}

/// The setting's value, `None` if Steam's config can't be read.
pub fn get(root: &Path, s: Setting) -> Option<bool> {
    let bytes = std::fs::read(config(root)).ok()?;
    get_from_bytes(&bytes, s)
}

/// Change the setting. `Ok(false)` if it already had that value.
pub fn set(root: &Path, s: Setting, on: bool) -> Result<bool, String> {
    let path = config(root);
    let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{}: refusing to overwrite symlink", path.display()));
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let current = get_from_str(&text, s).ok_or_else(|| format!("{}: unreadable config.vdf", path.display()))?;
    if current == on {
        return Ok(false);
    }
    let (section, key) = s.place();
    let new = with_value(&text, section, key, if on { "1" } else { "0" })?;
    write_vdf_atomic(&path, new.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(true)
}

pub(crate) fn write_vdf_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::hash::{BuildHasher, Hasher};
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent directory"))?;
    if std::fs::symlink_metadata(dir)?.file_type().is_symlink() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "parent directory is a symlink"));
    }
    let base_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("config.vdf");
    let pid = std::process::id();

    let (mut f, tmp) = 'open: {
        for _ in 0..32 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u32(pid);
            h.write_u64(seq);
            let tag = h.finish();
            let candidate = dir.join(format!(".{base_name}.{pid}-{seq}-{tag:016x}.steaminrust-tmp"));
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(file) => break 'open (file, candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "could not create unique temporary file"));
    };

    let write_res = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    drop(f);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn value(text: &str, section: &[&str], key: &str) -> Option<String> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    vdf::parse(body).ok()?.path(section)?.str(key).map(String::from)
}

fn line_has_key(line: &str, indent: &str, key: &str) -> bool {
    let Some(rest) = line.strip_prefix(indent).and_then(|s| s.strip_prefix('"')) else { return false };
    let Some((found, after)) = rest.split_once('"') else { return false };
    found.eq_ignore_ascii_case(key) && after.chars().next().is_some_and(|c| c == '\t' || c == ' ')
}

fn find_section_span(lines: &[&str], section: &[&str]) -> Result<(usize, usize), String> {
    let mut start = 0;
    let mut end = lines.len();
    let mut found = None;
    for (depth, &seg) in section.iter().enumerate() {
        let indent = "\t".repeat(depth);
        let header = format!("{indent}\"{seg}\"");
        let open_brace = format!("{indent}{{");
        let close_brace = format!("{indent}}}");
        let opens: Vec<usize> = (start..end)
            .filter(|&i| lines[i].trim_end().eq_ignore_ascii_case(&header))
            .collect();
        let [open] = opens[..] else {
            return Err(format!("config.vdf: can't find the {seg} section"));
        };
        if lines.get(open + 1).map(|l| l.trim_end()) != Some(open_brace.as_str()) {
            return Err("config.vdf: unexpected layout".into());
        }
        let close = (open + 2..end)
            .find(|&i| lines[i].trim_end() == close_brace)
            .ok_or("config.vdf: unexpected layout")?;
        start = open + 2;
        end = close;
        found = Some((open, close));
    }
    found.ok_or_else(|| "config.vdf: unexpected layout".into())
}

/// The file with `section/key` set to `val`, or an error if it doesn't have
/// the shape we know how to edit safely.
fn with_value(text: &str, section: &[&str], key: &str, val: &str) -> Result<String, String> {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let parsed = vdf::parse(body).map_err(|e| format!("config.vdf: {e}"))?;
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    let target = parsed.path(section).ok_or_else(|| format!("config.vdf: no {} section", section.last().unwrap()))?;
    let (open, close) = find_section_span(&lines, section)?;
    let indent = "\t".repeat(section.len());
    let quoted = format!("{indent}\"{key}\"");
    let keyed: Vec<usize> = (open + 2..close).filter(|&i| line_has_key(lines[i], &indent, key)).collect();
    let matches = target.iter().filter(|(k, _)| k.eq_ignore_ascii_case(key)).count();
    if matches != keyed.len() || matches > 1 {
        return Err(format!("config.vdf: ambiguous {key} layout"));
    }
    let line = |nl: &str| format!("{quoted}\t\t\"{val}\"{nl}");
    if let Some(&i) = keyed.first() {
        // A single physical line can contain another key, including a game's
        // language or launch options. Only edit a standalone scalar line.
        let after_key = lines[i][quoted.len()..].trim();
        let scalar = after_key.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
        if scalar.is_none_or(|v| v.contains('"') || Some(v) != target.str(key)) {
            return Err("config.vdf: unexpected setting layout".into());
        }
        out[i] = line(eol(lines[i]));
    } else {
        out.insert(open + 2, line(eol(lines[open + 1])));
    }
    let new = format!("{bom}{}", out.concat());
    // Never write something Steam would read differently from what we meant.
    if value(&new, section, key).as_deref() != Some(val) {
        return Err("config.vdf: edit didn't take".into());
    }
    Ok(new)
}

fn eol(line: &str) -> &'static str {
    if line.ends_with("\r\n") { "\r\n" } else if line.ends_with('\n') { "\n" } else { "" }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "AllowDownloadsDuringGameplay";
    const FILE: &str = "\"InstallConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"ShaderCacheManager\"\n\t\t\t\t{\n\t\t\t\t\t\"App\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"EnableShaderBackgroundProcessing\"\t\t\"7\"\n\t\t\t\t\t}\n\t\t\t\t\t\"EnableShaderBackgroundProcessing\"\t\t\"1\"\n\t\t\t\t}\n\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n\t\t\t\t\"CurrentCellID\"\t\t\"14\"\n\t\t\t}\n\t\t}\n\t}\n}\n";

    #[test]
    fn changes_one_line_in_place() {
        let new = with_value(FILE, STEAM, KEY, "0").unwrap();
        assert_eq!(new, FILE.replace("Gameplay\"\t\t\"1\"", "Gameplay\"\t\t\"0\""));
    }

    #[test]
    fn adds_a_missing_key_to_its_section() {
        let absent = FILE.replace("\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n", "");
        let new = with_value(&absent, STEAM, KEY, "0").unwrap();
        assert_eq!(value(&new, STEAM, KEY).as_deref(), Some("0"));
        assert_eq!(new.lines().count(), absent.lines().count() + 1);
        assert_eq!(value(&new, STEAM, "CurrentCellID").as_deref(), Some("14"));
        let shaders = with_value(FILE, SHADERS, "EnableShaderManagement", "0").unwrap();
        assert_eq!(value(&shaders, SHADERS, "EnableShaderManagement").as_deref(), Some("0"));
    }

    #[test]
    fn edits_the_direct_child_not_a_nested_one() {
        let new = with_value(FILE, SHADERS, "EnableShaderBackgroundProcessing", "0").unwrap();
        assert!(new.contains("\t\t\t\t\t\t\"EnableShaderBackgroundProcessing\"\t\t\"7\""));
        assert_eq!(value(&new, SHADERS, "EnableShaderBackgroundProcessing").as_deref(), Some("0"));
    }

    #[test]
    fn keeps_crlf() {
        let crlf = FILE.replace('\n', "\r\n");
        let new = with_value(&crlf, STEAM, KEY, "0").unwrap();
        assert_eq!(new, crlf.replace("Gameplay\"\t\t\"1\"", "Gameplay\"\t\t\"0\""));
    }

    #[test]
    fn refuses_odd_files() {
        let twice = FILE.replace("\t\t\t\t\"CurrentCellID\"", "\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n\t\t\t\t\"CurrentCellID\"");
        assert!(with_value(&twice, STEAM, KEY, "0").is_err());
        assert!(with_value("\"x\"\n{\n}\n", STEAM, KEY, "0").is_err());
    }

    #[test]
    fn preserves_settings_and_defaults_with_incomplete_metadata_or_unexpected_encoding() {
        // Missing ShaderCacheManager section keeps explicit Steam setting and shader defaults.
        let partial = "\"InstallConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n\t\t\t}\n\t\t}\n\t}\n}\n";
        assert_eq!(get_from_bytes(partial.as_bytes(), Setting::DownloadsDuringGameplay), Some(true));
        assert_eq!(get_from_bytes(partial.as_bytes(), Setting::ShaderPreCaching), Some(true));
        assert_eq!(get_from_bytes(partial.as_bytes(), Setting::ShaderBackgroundProcessing), Some(true));

        // Empty or invalid boolean falls back to setting default; explicit "false" is honored.
        let weird_bools = FILE
            .replace("\"AllowDownloadsDuringGameplay\"\t\t\"1\"", "\"AllowDownloadsDuringGameplay\"\t\t\"\"")
            .replace("\"EnableShaderBackgroundProcessing\"\t\t\"1\"", "\"EnableShaderBackgroundProcessing\"\t\t\"false\"");
        assert_eq!(get_from_bytes(weird_bools.as_bytes(), Setting::DownloadsDuringGameplay), Some(false));
        assert_eq!(get_from_bytes(weird_bools.as_bytes(), Setting::ShaderBackgroundProcessing), Some(false));
        assert_eq!(get_from_bytes(weird_bools.as_bytes(), Setting::ShaderPreCaching), Some(true));

        // UTF-8 BOM, UTF-16 LE BOM, UTF-16 BE BOM, and non-UTF-8 bytes in unrelated keys still read cleanly.
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(FILE.as_bytes());
        assert_eq!(get_from_bytes(&utf8_bom, Setting::DownloadsDuringGameplay), Some(true));

        let mut utf16_le = vec![0xFF, 0xFE];
        for u in FILE.encode_utf16() {
            utf16_le.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(get_from_bytes(&utf16_le, Setting::DownloadsDuringGameplay), Some(true));
        assert_eq!(get_from_bytes(&utf16_le, Setting::ShaderBackgroundProcessing), Some(true));

        let mut utf16_be = vec![0xFE, 0xFF];
        for u in FILE.encode_utf16() {
            utf16_be.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(get_from_bytes(&utf16_be, Setting::DownloadsDuringGameplay), Some(true));

        let mut mixed_bytes = FILE.replace("\"CurrentCellID\"\t\t\"14\"", "\"PersonaName\"\t\t\"X\"").into_bytes();
        let pos = mixed_bytes.iter().position(|&b| b == b'X').unwrap();
        mixed_bytes.splice(pos..=pos, [0xB0, 0xA1]); // non-UTF-8 GBK bytes in unrelated key
        assert_eq!(get_from_bytes(&mixed_bytes, Setting::DownloadsDuringGameplay), Some(true));
        assert_eq!(get_from_bytes(&mixed_bytes, Setting::ShaderPreCaching), Some(true));

        // Corrupt/truncated VDF and odd-length UTF-16 BOM return None instead of fabricating defaults.
        assert_eq!(get_from_bytes(b"\"InstallConfigStore\" { broken", Setting::DownloadsDuringGameplay), None);
        assert_eq!(get_from_bytes(&[0xFF, 0xFE, 0x22], Setting::DownloadsDuringGameplay), None);

        // UTF-8 BOM and case-insensitive key editing preserve BOM and do not duplicate keys.
        let bom_str = format!("\u{feff}{}", FILE.replace("AllowDownloadsDuringGameplay", "allowdownloadsduringgameplay"));
        let edited = with_value(&bom_str, STEAM, KEY, "0").unwrap();
        assert!(edited.starts_with('\u{feff}'));
        assert_eq!(get_from_str(&edited, Setting::DownloadsDuringGameplay), Some(false));
        assert_eq!(edited.matches("DownloadsDuringGameplay").count(), 1);
    }

    #[test]
    fn scoped_edit_preserves_game_options_percent_language_and_sibling_sections() {
        let with_apps_and_sibling = concat!(
            "\"InstallConfigStore\"\n{\n\t\"Software\"\n\t{\n",
            "\t\t\"OtherVendor\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n\t\t\t}\n\t\t}\n",
            "\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n",
            "\t\t\t\t\"apps\"\n\t\t\t\t{\n\t\t\t\t\t\"440\"\n\t\t\t\t\t{\n",
            "\t\t\t\t\t\t\"LaunchOptions\"\t\t\"MANGOHUD=1 %command% --fmt=100% --lang=\\\"zh-CN\\\"\"\n",
            "\t\t\t\t\t\t\"language\"\t\t\"schinese\"\n",
            "\t\t\t\t\t}\n\t\t\t\t}\n",
            "\t\t\t\t\"AllowDownloadsDuringGameplay\"\t\t\"1\"\n",
            "\t\t\t}\n\t\t}\n\t}\n}\n"
        );
        let edited = with_value(with_apps_and_sibling, STEAM, KEY, "0").unwrap();
        assert_eq!(get_from_str(&edited, Setting::DownloadsDuringGameplay), Some(false));
        assert!(edited.contains("\"LaunchOptions\"\t\t\"MANGOHUD=1 %command% --fmt=100% --lang=\\\"zh-CN\\\"\""));
        assert!(edited.contains("\"language\"\t\t\"schinese\""));
        // Unrelated sibling OtherVendor/Steam setting stays untouched.
        assert_eq!(value(&edited, &["InstallConfigStore", "Software", "OtherVendor", "Steam"], KEY).as_deref(), Some("1"));
    }

    #[test]
    fn refuses_to_erase_a_language_on_the_same_line_or_create_missing_sections() {
        let same_line = FILE.replace(
            "\"AllowDownloadsDuringGameplay\"\t\t\"1\"",
            "\"AllowDownloadsDuringGameplay\"\t\t\"1\" \"language\" \"schinese\"",
        );
        assert!(with_value(&same_line, STEAM, KEY, "0").is_err());
        let mixed = FILE.replace("\"AllowDownloadsDuringGameplay\"", "  \"AllowDownloadsDuringGameplay\"");
        assert!(with_value(&mixed, STEAM, KEY, "0").is_err());
        let missing = FILE.replace("ShaderCacheManager", "Other");
        assert!(with_value(&missing, SHADERS, "EnableShaderManagement", "0").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn set_uses_excl_temp_and_never_follows_planted_tmp_symlink() {
        let dir = std::env::temp_dir().join(format!("sir-steam-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg_dir = dir.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let vdf_path = cfg_dir.join("config.vdf");
        std::fs::write(&vdf_path, FILE).unwrap();

        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "keep-me").unwrap();
        // Plant the old predictable `.vdf.steaminrust-tmp` symlink!
        let planted = vdf_path.with_extension("vdf.steaminrust-tmp");
        std::os::unix::fs::symlink(&victim, &planted).unwrap();

        assert_eq!(set(&dir, Setting::DownloadsDuringGameplay, false), Ok(true));
        assert_eq!(get(&dir, Setting::DownloadsDuringGameplay), Some(false));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep-me", "planted temp symlink was followed!");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
