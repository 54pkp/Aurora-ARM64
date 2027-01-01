//! Non-Steam games added in the official client ("Add a Non-Steam Game"),
//! from `userdata/<account>/config/shortcuts.vdf` (binary KeyValues).

use std::path::{Path, PathBuf};

/// Private Aurora launch facts, never Steam playtime or VDF metadata.
/// The caller must first observe a successful, owner-scoped native launch.
pub mod launch_history {
    use serde::{Deserialize, Serialize};
    use std::io;

    const FORMAT: u32 = 1;
    const MAX_ROWS: usize = 4_096;
    const MAX_BYTES: u64 = 2 * 1024 * 1024;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
    pub enum Source {
        UserImport,
        Plugin,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct Identity {
        source: Source,
        app_id: u32,
        entity: String,
    }

    impl Identity {
        pub fn new(source: Source, app_id: u32, entity: String) -> Option<Self> {
            let id = Self { source, app_id, entity };
            id.valid().then_some(id)
        }

        fn valid(&self) -> bool {
            self.app_id != 0 && self.entity.len() == 64
                && self.entity.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }
    }

    pub type Definition = [u8; 32];

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Row {
        id: Identity,
        definition: Definition,
        launched_unix: u64,
    }

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct Book {
        version: u32,
        owner: u64,
        rows: Vec<Row>,
    }

    fn invalid() -> io::Error { io::ErrorKind::InvalidData.into() }

    impl Book {
        fn empty(owner: u64) -> io::Result<Self> {
            if owner == 0 { return Err(invalid()); }
            Ok(Self { version: FORMAT, owner, rows: Vec::new() })
        }

        fn decode(owner: u64, bytes: &[u8]) -> io::Result<Self> {
            if owner == 0 || bytes.len() as u64 > MAX_BYTES { return Err(invalid()); }
            let book: Self = serde_json::from_slice(bytes).map_err(|_| invalid())?;
            if book.version != FORMAT || book.owner != owner || book.rows.len() > MAX_ROWS
                || book.rows.windows(2).any(|w| w[0].id >= w[1].id)
                || book.rows.iter().any(|r| !r.id.valid() || r.launched_unix == 0)
            {
                return Err(invalid());
            }
            Ok(book)
        }

        fn index(&self, id: &Identity) -> Result<usize, usize> {
            self.rows.binary_search_by(|row| row.id.cmp(id))
        }

        pub fn has_entry(&self, id: &Identity) -> bool { self.index(id).is_ok() }

        pub fn last_launch(&self, id: &Identity, definition: &Definition) -> Option<u64> {
            let row = &self.rows[self.index(id).ok()?];
            (&row.definition == definition).then_some(row.launched_unix)
        }

        fn remember(&mut self, id: Identity, definition: Definition, launched_unix: u64) -> io::Result<bool> {
            if !id.valid() || launched_unix == 0 { return Err(invalid()); }
            let row = Row { id, definition, launched_unix };
            match self.index(&row.id) {
                Ok(i) if self.rows[i] == row || self.rows[i].launched_unix > launched_unix => Ok(false),
                Ok(i) => { self.rows[i] = row; Ok(true) }
                Err(i) if self.rows.len() < MAX_ROWS => { self.rows.insert(i, row); Ok(true) }
                Err(_) => Err(invalid()),
            }
        }
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mod native {
        use super::*;
        use super::super::private_plugin_store::{pin_dir, uid, verify_dir};
        use rustix::fs::{AtFlags, Mode, OFlags, openat, renameat, unlinkat};
        use std::fs::File;
        use std::io::{Read, Write};
        use std::os::unix::fs::MetadataExt;
        use std::path::Path;
        use std::sync::atomic::{AtomicU64, Ordering};

        fn dir(path: &Path) -> io::Result<File> {
            let pinned = pin_dir(path)?;
            verify_dir(&pinned, 0o077)?;
            // Reopen only the pinned directory so we can fsync after replacement.
            Ok(openat(&pinned, ".", OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty()).map(File::from)?)
        }

        fn stem(owner: u64) -> String { format!("nonsteam-launch-v1-{owner:016x}") }

        fn open_private(dir: &File, name: &str, flags: OFlags) -> io::Result<File> {
            let file = openat(dir, name, flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR).map(File::from)?;
            let meta = file.metadata()?;
            if !meta.is_file() || meta.uid() != uid() || meta.nlink() != 1 || meta.mode() & 0o077 != 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(file)
        }

        fn read_at(dir: &File, owner: u64, name: &str) -> io::Result<Book> {
            let file = match open_private(dir, name, OFlags::RDONLY) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Book::empty(owner),
                Err(e) => return Err(e),
            };
            if file.metadata()?.len() > MAX_BYTES { return Err(invalid()); }
            let mut bytes = Vec::new();
            file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
            Book::decode(owner, &bytes)
        }

        struct Temp<'a> { dir: &'a File, name: String, armed: bool }
        impl Drop for Temp<'_> {
            fn drop(&mut self) {
                if self.armed { let _ = unlinkat(self.dir, self.name.as_str(), AtFlags::empty()); }
            }
        }

        impl Book {
            /// Load only the requested owner's private snapshot. An absent file
            /// is an empty LOCAL history; corruption or a foreign owner is unknown.
            pub fn read(root: &Path, owner: u64) -> io::Result<Self> {
                if owner == 0 { return Err(invalid()); }
                read_at(&dir(root)?, owner, &format!("{}.json", stem(owner)))
            }

            /// Commit an already verified launch under the owner-local lock.
            /// Persist only opaque catalog identity, opaque version and timestamp.
            pub fn record_confirmed(root: &Path, owner: u64, id: Identity, definition: Definition,
                launched_unix: u64) -> io::Result<()> {
                if owner == 0 || !id.valid() || launched_unix == 0 { return Err(invalid()); }
                let dir = dir(root)?;
                let stem = stem(owner);
                let name = format!("{stem}.json");
                let lock = open_private(&dir, &format!("{stem}.lock"), OFlags::RDWR | OFlags::CREATE)?;
                lock.try_lock().map_err(|_| io::ErrorKind::WouldBlock)?;
                let before = read_at(&dir, owner, &name)?;
                let mut next = before.clone();
                if !next.remember(id, definition, launched_unix)? { return Ok(()); }
                let bytes = serde_json::to_vec(&next).map_err(|_| invalid())?;
                if Book::decode(owner, &bytes)? != next { return Err(invalid()); }

                static SERIAL: AtomicU64 = AtomicU64::new(0);
                let (mut stage, mut temp) = 'allocate: {
                    for _ in 0..32 {
                        let seq = SERIAL.fetch_add(1, Ordering::Relaxed);
                        let tmp = format!(".{stem}-{}-{seq:x}.tmp", std::process::id());
                        match open_private(&dir, &tmp, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL) {
                            Ok(file) => break 'allocate (file, Temp { dir: &dir, name: tmp, armed: true }),
                            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                            Err(e) => return Err(e),
                        }
                    }
                    return Err(io::ErrorKind::AlreadyExists.into());
                };
                stage.write_all(&bytes)?;
                stage.sync_all()?;
                drop(stage);
                if read_at(&dir, owner, &name)? != before { return Err(io::ErrorKind::AlreadyExists.into()); }
                renameat(&dir, temp.name.as_str(), &dir, name.as_str())?;
                temp.armed = false;
                dir.sync_all()?;
                if read_at(&dir, owner, &name)? != next { return Err(invalid()); }
                Ok(())
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn w35_nonsteam_history_round_trip_only_same_owner_source_entity_and_definition() {
            let user = Identity::new(Source::UserImport, 4, "a".repeat(64)).unwrap();
            let plugin = Identity::new(Source::Plugin, 4, "a".repeat(64)).unwrap();
            let replacement = Identity::new(Source::UserImport, 4, "b".repeat(64)).unwrap();
            let mut book = Book::empty(41).unwrap();
            assert!(!book.has_entry(&user));
            assert!(book.remember(user.clone(), [1; 32], 100).unwrap());
            assert!(!book.remember(user.clone(), [1; 32], 100).unwrap());
            assert!(!book.remember(user.clone(), [1; 32], 99).unwrap());
            assert!(book.remember(plugin.clone(), [1; 32], 101).unwrap());
            let bytes = serde_json::to_vec(&book).unwrap();
            let loaded = Book::decode(41, &bytes).unwrap();
            assert_eq!(loaded.last_launch(&user, &[1; 32]), Some(100));
            assert_eq!(loaded.last_launch(&plugin, &[1; 32]), Some(101));
            assert_eq!(loaded.last_launch(&replacement, &[1; 32]), None);
            assert_eq!(loaded.last_launch(&user, &[2; 32]), None);
            assert!(Book::decode(42, &bytes).is_err());
            assert!(Book::decode(0, &bytes).is_err());
        }

        #[test]
        fn w35_nonsteam_history_rejects_corruption_duplicate_and_unsupported_version() {
            let mut book = Book::empty(41).unwrap();
            let id = Identity::new(Source::UserImport, 4, "a".repeat(64)).unwrap();
            assert!(book.remember(id.clone(), [1; 32], 0).is_err());
            assert!(book.remember(id, [1; 32], 100).unwrap());
            let bytes = serde_json::to_vec(&book).unwrap();
            assert!(Book::decode(41, &bytes[..bytes.len() - 1]).is_err());
            book.rows.push(book.rows[0].clone());
            assert!(Book::decode(41, &serde_json::to_vec(&book).unwrap()).is_err());
            book.rows.pop();
            book.version += 1;
            assert!(Book::decode(41, &serde_json::to_vec(&book).unwrap()).is_err());
        }
    }
}

// Import only bounded, regular files under the selected Steam userdata tree.
const MAX_SHORTCUT_VDF_BYTES: u64 = 16 * 1024 * 1024;

fn read_shortcut_vdf(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    // The trusted library root may itself be an alias. Do not follow redirects
    // introduced by userdata, a profile/config directory, or the VDF entry.
    for dir in path.ancestors().skip(1).take(3) {
        let meta = std::fs::symlink_metadata(dir).ok()?;
        if !meta.is_dir() || crate::is_symlink_or_reparse(&meta) { return None; }
    }
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || crate::is_symlink_or_reparse(&meta) || meta.len() > MAX_SHORTCUT_VDF_BYTES {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let file_meta = file.metadata().ok()?;
    if !file_meta.is_file() || crate::is_symlink_or_reparse(&file_meta) {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (file_meta.dev(), file_meta.ino()) != (meta.dev(), meta.ino()) {
            return None;
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_SHORTCUT_VDF_BYTES + 1).read_to_end(&mut bytes).ok()?;
    ((bytes.len() as u64) <= MAX_SHORTCUT_VDF_BYTES).then_some(bytes)
}

/// Metadata attribution only. Neither ownership nor a matching row authorizes
/// executing its target. A Steam/VDF row remains user-controlled even when
/// a plugin publishes the same title, path or numeric id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutOrigin {
    UserCreated,
    Unattributed,
    Plugin { source_plugin: String, desktop_entry: String },
}

impl ShortcutOrigin {
    pub fn owned_by(&self, plugin: &str) -> bool {
        !plugin.is_empty()
            && matches!(self, Self::Plugin { source_plugin, .. } if source_plugin == plugin)
    }
}

/// Update a library projection, never a VDF. In particular, a row which could
/// not be attributed to its publisher is not eligible for cleanup.
pub fn retain_after_plugin_removal<T>(
    rows: &mut Vec<T>, plugin: &str, origin_of: impl Fn(&T) -> ShortcutOrigin,
) -> usize {
    let before = rows.len();
    rows.retain(|row| !origin_of(row).owned_by(plugin));
    before - rows.len()
}

/// Replace one publisher's *metadata* snapshot on reload. All other sources
/// retain their rows and display order; an absent or mismatched tag grants
/// neither ownership nor an executable launch capability.
pub fn refresh_plugin_metadata<T>(
    view: &mut Vec<(T, ShortcutOrigin)>, plugin: &str,
    snapshot: impl IntoIterator<Item = (T, ShortcutOrigin)>,
) {
    retain_after_plugin_removal(view, plugin, |(_, origin)| origin.clone());
    view.extend(snapshot.into_iter().filter(|(_, origin)| origin.owned_by(plugin)));
}

/// Subscriber and publisher use identical path and argument validation; this
/// is metadata validation only, not permission to run a program.
pub mod plugin_fields {
    pub const MAX_PATH_BYTES: usize = 1024;
    pub const MAX_ARGS_BYTES: usize = 1024;
    pub const MAX_ARGS_TOKENS: usize = 64;

    const FORBIDDEN_ROOTS: &[&str] = &["/proc", "/sys", "/dev", "/etc", "/boot", "/root"];
    const FORBIDDEN_BINARIES: &[&str] = &[
        "/bin/su",
        "/bin/sh",
        "/bin/bash",
        "/bin/dash",
        "/bin/zsh",
        "/usr/bin/su",
        "/usr/bin/sudo",
        "/usr/bin/pkexec",
        "/usr/bin/doas",
        "/usr/bin/env",
        "/usr/bin/sh",
        "/usr/bin/bash",
        "/usr/bin/dash",
        "/usr/bin/zsh",
    ];
    const ALLOWED_ICON_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "ico"];

    pub fn has_invisible(s: &str) -> bool {
        s.chars().any(|c| {
            c.is_control()
                || (c.is_whitespace() && c != ' ')
                || matches!(
                    c,
                    '\u{00ad}'
                        | '\u{061c}'
                        | '\u{180e}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2060}'..='\u{206f}'
                        | '\u{feff}'
                )
        })
    }

    fn validate_posix_path(raw: &str, allow_trailing_slash: bool) -> Option<String> {
        if raw.is_empty()
            || raw.len() > MAX_PATH_BYTES
            || raw.contains('\0')
            || raw.trim() != raw
            || has_invisible(raw)
        {
            return None;
        }
        if raw
            .chars()
            .any(|c| {
                matches!(
                    c,
                    '\\' | '"' | '\'' | '`' | ';' | '|' | '&' | '$' | '<' | '>' | '*' | '?' | '%' | '{' | '}' | '!' | '#'
                )
            })
        {
            return None;
        }
        if !raw.starts_with('/') {
            return None;
        }
        let path = if allow_trailing_slash && raw.len() > 1 && raw.ends_with('/') {
            &raw[..raw.len() - 1]
        } else {
            raw
        };
        if path == "/" || path.ends_with('/') {
            return None;
        }
        let mut segments = path[1..].split('/');
        let first = segments.next()?;
        if first.is_empty() || matches!(first, "." | "..") {
            return None;
        }
        for seg in segments {
            if seg.is_empty() || matches!(seg, "." | "..") {
                return None;
            }
        }
        if FORBIDDEN_ROOTS
            .iter()
            .any(|root| path == *root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with('/')))
        {
            return None;
        }
        Some(path.to_owned())
    }

    pub fn validate_exe(raw: &str) -> Option<String> {
        let path = validate_posix_path(raw, false)?;
        if FORBIDDEN_BINARIES.contains(&path.as_str()) {
            return None;
        }
        Some(path)
    }

    pub fn validate_start_dir(raw: &str) -> Option<String> {
        if raw.is_empty() {
            return Some(String::new());
        }
        validate_posix_path(raw, true)
    }

    pub fn validate_icon(raw: &str) -> Option<String> {
        if raw.is_empty() {
            return Some(String::new());
        }
        let path = validate_posix_path(raw, false)?;
        let file_name = path.rsplit('/').next()?;
        let (stem, ext) = file_name.rsplit_once('.')?;
        if stem.is_empty() || !ALLOWED_ICON_EXTS.iter().any(|allowed| ext.eq_ignore_ascii_case(allowed)) {
            return None;
        }
        Some(path)
    }

    pub fn validate_desktop_entry(raw: &str) -> Option<String> {
        if raw.is_empty() {
            return Some(String::new());
        }
        if raw.len() > MAX_PATH_BYTES || raw.contains('\0') || raw.trim() != raw || has_invisible(raw) {
            return None;
        }
        if raw.starts_with('/') {
            let path = validate_posix_path(raw, false)?;
            let file_name = path.rsplit('/').next()?;
            let (stem, ext) = file_name.rsplit_once('.')?;
            if stem.is_empty() || !ext.eq_ignore_ascii_case("desktop") {
                return None;
            }
            return Some(path);
        }
        if raw.contains("..")
            || !raw
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return None;
        }
        let (stem, ext) = raw.rsplit_once('.')?;
        if stem.is_empty() || !ext.eq_ignore_ascii_case("desktop") {
            return None;
        }
        Some(raw.to_owned())
    }

    /// Collision key for *validated metadata*, not authority to open or launch
    /// a file. Keep exact validated argument spelling, including quote boundaries.
    pub fn desktop_profile_key<'a>(plugin: &'a str, entry: &'a str, args: &'a str)
        -> Option<(&'a str, &'a str, &'a str)>
    {
        let name = entry.rsplit('/').next()?;
        (!name.is_empty()).then_some((plugin, name, args))
    }

    pub fn strict_consent_from_setting(value: Option<&std::ffi::OsStr>) -> bool {
        value.is_some_and(|v| v != std::ffi::OsStr::new("0") && v != std::ffi::OsStr::new("false"))
    }

    pub fn strict_consent_enabled() -> bool {
        strict_consent_from_setting(std::env::var_os("AURORA_DECKY_STRICT_CONSENT").as_deref())
    }

    fn has_traversal_segment(s: &str) -> bool {
        s.split(['/', '\\']).any(|seg| seg == "..")
    }

    fn is_env_name(name: &str) -> bool {
        let mut bytes = name.bytes();
        let Some(first) = bytes.next() else { return false };
        (first.is_ascii_alphabetic() || first == b'_')
            && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
    }

    fn is_steam_wrapper_token(token: &str) -> bool {
        if token.split_once('=').is_some_and(|(key, _)| is_env_name(key)) {
            return false;
        }
        let base = token
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        matches!(
            base.as_str(),
            "steam" | "steam.exe" | "steam.sh" | "steamwebhelper" | "steamhost" | "steam-jupiter"
        )
    }

    fn valid_launch_token(token: &str, strict_consent: bool) -> bool {
        if has_traversal_segment(token) {
            return false;
        }
        if token.to_ascii_lowercase().contains("%command%")
            && (strict_consent || !token.eq_ignore_ascii_case("%command%"))
        {
            return false;
        }
        if let Some((key, val)) = token.split_once('=')
            && (has_traversal_segment(key) || has_traversal_segment(val))
        {
            return false;
        }
        true
    }

    pub fn validate_launch_options_for_mode(raw: &str, strict_consent: bool) -> Option<String> {
        if raw.len() > MAX_ARGS_BYTES || raw.contains('\0') || has_invisible(raw) {
            return None;
        }
        if raw.is_empty() {
            return Some(String::new());
        }
        if raw.contains('`') || raw.contains('$') || raw.contains('\\') {
            return None;
        }
        if strict_consent && raw.to_ascii_lowercase().contains("%command%") {
            return None;
        }
        let mut quote: Option<char> = None;
        let mut token = String::new();
        let mut has_token = false;
        let mut tokens: Vec<String> = Vec::new();
        let mut command_index: Option<usize> = None;
        for c in raw.chars().chain(std::iter::once(' ')) {
            match quote {
                Some(q) if c == q => {
                    quote = None;
                    has_token = true;
                }
                Some(_) => {
                    token.push(c);
                    has_token = true;
                }
                None if c == '"' || c == '\'' => {
                    quote = Some(c);
                    has_token = true;
                }
                None
                    if matches!(
                        c,
                        ';' | '|' | '&' | '<' | '>' | '(' | ')' | '{' | '}' | '[' | ']' | '!' | '#' | '*' | '?' | '~'
                    ) =>
                {
                    return None;
                }
                None if c.is_whitespace() => {
                    if has_token {
                        if tokens.len() >= MAX_ARGS_TOKENS
                            || !valid_launch_token(&token, strict_consent)
                        {
                            return None;
                        }
                        if token.eq_ignore_ascii_case("%command%") {
                            if command_index.is_some() {
                                return None;
                            }
                            command_index = Some(tokens.len());
                        }
                        tokens.push(std::mem::take(&mut token));
                        has_token = false;
                    }
                }
                None => {
                    token.push(c);
                    has_token = true;
                }
            }
        }
        if quote.is_some() {
            return None;
        }
        if let Some(cmd_idx) = command_index
            && tokens[..cmd_idx].iter().any(|tok| is_steam_wrapper_token(tok))
        {
            return None;
        }
        Some(raw.trim().to_owned())
    }

    pub fn validate_launch_options_strict(raw: &str) -> Option<String> {
        validate_launch_options_for_mode(raw, true)
    }

    pub fn validate_launch_options(raw: &str) -> Option<String> {
        validate_launch_options_for_mode(raw, strict_consent_enabled())
    }
}

/// Bounds and filename are shared with the Aurora-private Decky metadata writer.
pub const MAX_PLUGIN_FILE_BYTES: u64 = 512 * 1024;

pub fn plugin_shortcut_owner_tag(owner: u64) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"aurora.decky.shortcuts.owner.v1\0");
    hash.update(owner.to_le_bytes());
    format!("{:x}", hash.finalize())
}

/// Return existing user-owned desktop metadata only, never its contents or
/// permission to launch it. Unsupported platforms return None (Decky is Linux).
pub fn validate_user_desktop_entry(home: &Path, desktop_entry: &str) -> Option<PathBuf> {
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
    { private_plugin_store::desktop(home, desktop_entry) }
    #[cfg(not(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64"))))]
    { let _ = (home, desktop_entry); None }
}

/// Filter plugin-projected shortcuts against Steam/user `shortcuts.vdf` rows so
/// duplicate `app_id` collisions are resolved deterministically in favor of
/// Steam/user rows, without ever mutating `vdf_shortcuts` or any file on disk.
///
/// Unattributed rows, non-shortcut IDs (`<= 0x8000_0000`), empty names/exes,
/// and duplicate plugin `app_id`s (after the first valid entry) are dropped.
pub fn filter_plugin_shortcuts_against_vdf(
    vdf_shortcuts: &[Shortcut],
    plugin_shortcuts: Vec<(Shortcut, ShortcutOrigin)>,
) -> Vec<(Shortcut, ShortcutOrigin)> {
    let vdf_ids: std::collections::HashSet<u32> = vdf_shortcuts
        .iter()
        .filter_map(|s| (s.app_id != 0).then_some(s.app_id))
        .collect();
    let mut seen_plugin_ids = std::collections::HashSet::new();
    plugin_shortcuts
        .into_iter()
        .filter(|(shortcut, origin)| {
            let valid_origin = matches!(
                origin,
                ShortcutOrigin::Plugin { source_plugin, .. } if !source_plugin.is_empty()
            );
            valid_origin
                && shortcut.app_id > 0x8000_0000
                && !shortcut.name.trim().is_empty()
                && !shortcut.exe.trim().is_empty()
                && !vdf_ids.contains(&shortcut.app_id)
                && seen_plugin_ids.insert(shortcut.app_id)
        })
        .collect()
}

/// Read one account's private, metadata-only projection. No VDF discovery, no
/// account enumeration, no store creation, no fallback to another account.
pub fn load_plugin_shortcuts(config_root: &Path, owner_steam_id: u64) -> Vec<(Shortcut, ShortcutOrigin)> {
    let dirs = directories::BaseDirs::new();
    try_load_plugin_shortcuts(config_root, owner_steam_id, dirs.as_ref().map(|d| d.home_dir()))
        .unwrap_or_default()
}

/// Fallible variant for a host that must distinguish an empty snapshot from
/// broken storage. The home directory is supplied by the host, never an RPC.
pub fn try_load_plugin_shortcuts(
    config_root: &Path, owner_steam_id: u64, home: Option<&Path>,
) -> std::io::Result<Vec<(Shortcut, ShortcutOrigin)>> {
    try_load_plugin_shortcuts_for_mode(
        config_root,
        owner_steam_id,
        home,
        plugin_fields::strict_consent_enabled(),
    )
}

/// Fallible plugin-shortcut loader with an explicit consent mode so callers
/// and tests can exercise both default Steam-parity and strict-consent paths
/// deterministically without mutating process environment variables.
pub fn try_load_plugin_shortcuts_for_mode(
    config_root: &Path, owner_steam_id: u64, home: Option<&Path>, strict_consent: bool,
) -> std::io::Result<Vec<(Shortcut, ShortcutOrigin)>> {
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
    { private_plugin_store::load(config_root, owner_steam_id, home, strict_consent) }
    #[cfg(not(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64"))))]
    { let _ = (config_root, owner_steam_id, home, strict_consent); Err(std::io::ErrorKind::Unsupported.into()) }
}

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
mod private_plugin_store {
    use super::*;
    use serde::Deserialize;
    use std::collections::{HashMap, HashSet};
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::{self, Read};
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;

    unsafe extern "C" { fn geteuid() -> u32; }
    pub(super) fn uid() -> u32 { unsafe { geteuid() } }
    fn bad() -> io::Error { io::ErrorKind::InvalidData.into() }

    #[derive(Clone, Copy)]
    enum Kind { Directory, Metadata }

    // Every untrusted component is a single basename, relative to a pinned
    // directory. The metadata-only open never reads a .desktop file or device.
    #[cfg(target_arch = "aarch64")]
    fn child(dir: &File, name: &OsStr, kind: Kind) -> io::Result<File> {
        use rustix::fs::{Mode, OFlags, openat};
        let flags = OFlags::NOFOLLOW | OFlags::CLOEXEC | match kind {
            Kind::Directory => OFlags::PATH | OFlags::DIRECTORY,
            Kind::Metadata => OFlags::PATH,
        };
        openat(dir, name, flags, Mode::empty()).map(File::from).map_err(Into::into)
    }

    // The local crate links rustix on ARM64 only. On Linux x86_64 use its
    // native openat ABI directly. Do not use these ABI values on other targets.
    #[cfg(target_arch = "x86_64")]
    fn child(dir: &File, name: &OsStr, kind: Kind) -> io::Result<File> {
        use std::ffi::{CString, c_char, c_int};
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::ffi::OsStrExt;
        unsafe extern "C" { fn openat(dirfd: c_int, path: *const c_char, flags: c_int, ...) -> c_int; }
        let name = CString::new(name.as_bytes()).map_err(|_| bad())?;
        const NOFOLLOW: c_int = 0o400000;
        const CLOEXEC: c_int = 0o2000000;
        const PATH: c_int = 0o10000000;
        const DIRECTORY: c_int = 0o200000;
        let flags = NOFOLLOW | CLOEXEC | match kind {
            Kind::Directory => PATH | DIRECTORY, Kind::Metadata => PATH,
        };
        let fd = unsafe { openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { File::from_raw_fd(fd) }) }
    }

    pub(super) fn pin_dir(path: &Path) -> io::Result<File> {
        if !path.is_absolute() || path.parent().is_none() { return Err(bad()); }
        let mut dir = File::open("/")?;
        for component in path.components() {
            match component {
                Component::RootDir => (),
                Component::Normal(name) => dir = child(&dir, name, Kind::Directory)?,
                _ => return Err(bad()),
            }
        }
        Ok(dir)
    }

    pub(super) fn verify_dir(dir: &File, forbidden_mode: u32) -> io::Result<()> {
        let m = dir.metadata()?;
        if !m.is_dir() || m.uid() != uid() || m.mode() & forbidden_mode != 0 { return Err(bad()); }
        Ok(())
    }

    pub(super) fn desktop(home: &Path, entry: &str) -> Option<PathBuf> {
        if entry.is_empty() || entry.len() > plugin_fields::MAX_PATH_BYTES || entry.contains("..")
            || entry.split('/').any(|p| p == ".") || entry.contains("//")
            || ["/proc","/dev","/sys","/boot","/etc","/root"].iter().any(|p| home.starts_with(p))
        { return None; }
        let applications = home.join(".local/share/applications");
        let raw = Path::new(entry);
        let name = raw.file_name()?.to_str()?;
        if entry != name && !raw.is_absolute() { return None; }
        if raw.is_absolute() && raw != applications.join(name) { return None; }
        if raw.as_os_str().as_encoded_bytes().ends_with(b"/") { return None; }
        if !name.strip_suffix(".desktop").is_some_and(|stem| !stem.is_empty()
            && stem.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
        { return None; }
        let mut dir = pin_dir(home).ok()?;
        verify_dir(&dir, 0o022).ok()?;
        for segment in [".local", "share", "applications"] {
            dir = child(&dir, segment.as_ref(), Kind::Directory).ok()?;
            verify_dir(&dir, 0o022).ok()?;
        }
        let m = child(&dir, name.as_ref(), Kind::Metadata).ok()?.metadata().ok()?;
        (m.is_file() && m.nlink() == 1 && m.uid() == uid() && m.mode() & 0o022 == 0)
            .then(|| applications.join(name))
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Store { format: u32, owner_tag: String, records: Vec<Row> }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Row {
        appid: u32, plugin: String, #[serde(default)] source_plugin: String, name: String,
        exe: String, start_dir: String, launch_options: String, icon: String,
        #[serde(default)] desktop_entry: String,
    }

    fn data(root: &Path, tag: &str) -> io::Result<Vec<u8>> {
        let root = pin_dir(root)?;
        verify_dir(&root, 0o077)?;
        let dir = child(&root, "decky-shortcuts".as_ref(), Kind::Directory)?;
        verify_dir(&dir, 0o077)?;
        let name = format!("{tag}.json");
        let entry = child(&dir, name.as_ref(), Kind::Metadata)?;
        let m = entry.metadata()?;
        if !m.is_file() || m.uid() != uid() || m.nlink() != 1 || m.mode() & 0o077 != 0
            || m.len() > MAX_PLUGIN_FILE_BYTES { return Err(bad()); }
        use std::os::fd::AsRawFd;
        // Only the trusted procfs handle for our pinned, verified regular file
        // is reopened for reading; no RPC/path component enters this string.
        let file = File::open(format!("/proc/self/fd/{}", entry.as_raw_fd()))?;
        let actual = file.metadata()?;
        if actual.dev() != m.dev() || actual.ino() != m.ino() || actual.uid() != uid()
            || actual.nlink() != 1 || actual.mode() & 0o077 != 0 || !actual.is_file()
            || actual.len() != m.len() { return Err(bad()); }
        let mut bytes = Vec::new();
        file.take(MAX_PLUGIN_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != m.len() { return Err(bad()); }
        Ok(bytes)
    }

    pub(super) fn load(
        root: &Path, owner: u64, home: Option<&Path>, strict_consent: bool,
    ) -> io::Result<Vec<(Shortcut, ShortcutOrigin)>> {
        if owner == 0 { return Err(bad()); }
        let tag = plugin_shortcut_owner_tag(owner);
        let bytes = match data(root, &tag) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            result => result?,
        };
        let rows: Store = serde_json::from_slice(&bytes).map_err(|_| bad())?;
        if rows.format != 1 || rows.owner_tag != tag || rows.records.len() > 1024 { return Err(bad()); }
        let mut ids = HashSet::new();
        let mut entries = HashSet::new();
        let mut counts = HashMap::new();
        let mut projected = Vec::new();
        for r in rows.records {
            if r.appid <= 0x8000_0000 || !ids.insert(r.appid) || r.plugin.is_empty()
                || (!r.source_plugin.is_empty() && r.source_plugin != r.plugin)
                || r.plugin.len() > 192 || r.plugin.trim() != r.plugin || plugin_fields::has_invisible(&r.plugin)
            { return Err(bad()); }
            let count = counts.entry(r.plugin.clone()).or_insert(0usize);
            *count += 1;
            if *count > 256 { return Err(bad()); }
            if !matches!(r.plugin.as_str(), "Armada Emulation" | "Armada Store")
                || r.source_plugin.is_empty() { continue; }
            if r.name.trim().is_empty() || r.name.trim() != r.name || r.name.len() > 256
                || plugin_fields::has_invisible(&r.name)
                || plugin_fields::validate_exe(&r.exe).as_deref() != Some(r.exe.as_str())
                || plugin_fields::validate_start_dir(&r.start_dir).as_deref() != Some(r.start_dir.as_str())
                || plugin_fields::validate_icon(&r.icon).as_deref() != Some(r.icon.as_str())
                || plugin_fields::validate_launch_options_for_mode(&r.launch_options, strict_consent).as_deref()
                    != Some(r.launch_options.as_str())
            { return Err(bad()); }
            let desktop_entry = if r.desktop_entry.is_empty() { String::new() } else {
                // A stale/uninstalled desktop file is not currently projectable.
                let Some(path) = home.and_then(|h| desktop(h, &r.desktop_entry)) else { continue };
                let name = path.file_name().and_then(OsStr::to_str).ok_or_else(bad)?.to_owned();
                // The file has just been pinned and verified; never deduplicate
                // by display name or normalized whitespace across argv boundaries.
                let (plugin, entry, args) = plugin_fields::desktop_profile_key(
                    &r.plugin, &name, &r.launch_options,
                ).ok_or_else(bad)?;
                if !entries.insert((plugin.to_owned(), entry.to_owned(), args.to_owned())) { return Err(bad()); }
                name
            };
            projected.push((Shortcut { name: r.name, exe: r.exe, start_dir: r.start_dir,
                launch_options: r.launch_options, icon: r.icon, hidden: false, app_id: r.appid },
                ShortcutOrigin::Plugin { source_plugin: r.source_plugin, desktop_entry }));
        }
        Ok(projected)
    }
}

/// One non-Steam game from Steam's list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shortcut {
    pub name: String,
    /// The program, without Steam's quotes.
    pub exe: String,
    pub start_dir: String,
    pub launch_options: String,
    pub icon: String,
    pub hidden: bool,
    /// Steam's id for it (a 32-bit app id of its own).
    pub app_id: u32,
}

impl Shortcut {
    /// Canonical deduplication key `(exe, start_dir, normalized_launch_options)`.
    /// Two shortcuts sharing the same executable with different launch options
    /// always produce distinct keys.
    pub fn dedup_key(&self) -> (String, String, String) {
        dedup_key(&self.exe, &self.start_dir, &self.launch_options)
    }

    /// Compare the visible choice and the exact import payload. An icon
    /// refresh alone does not change the program the player selected.
    pub fn same_import(&self, current: &Self) -> bool {
        self.app_id == current.app_id && self.name == current.name
            && self.hidden == current.hidden && self.exe == current.exe
            && self.start_dir == current.start_dir && self.launch_options == current.launch_options
    }

    /// The name to show: Steam names games added from a file after the
    /// file (`Game.exe`), so the extension goes.
    pub fn display_name(&self) -> String {
        let n = self.name.trim();
        let n = if n.is_empty() { exe_file_name(&self.exe).to_string() } else { n.to_string() };
        match n.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() && ["exe", "bat", "cmd", "lnk", "sh", "appimage", "x86_64"].contains(&ext.to_lowercase().as_str()) => stem.to_string(),
            _ => n,
        }
    }
}

fn exe_file_name(exe: &str) -> &str {
    exe.trim().trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("")
}

/// Steam keeps paths in double quotes.
fn unquote(s: &str) -> String {
    let s = s.trim();
    path_payload(s).to_owned()
}

// A delimiter is syntax only when paired. Quotes inside a bare POSIX
// filename are data, as are Windows path separators.
fn path_payload(s: &str) -> &str {
    for q in ['"', '\''] {
        if let Some(inner) = s.strip_prefix(q).and_then(|rest| rest.strip_suffix(q)) {
            return inner;
        }
    }
    s
}

/// Keep unquoted paths intact. Only an explicitly closed quote followed by
/// whitespace can delimit inline arguments. Do not repair malformed targets.
fn split_exe(raw: &str) -> Option<(&str, &str)> {
    let s = raw.trim();
    let q = s.chars().next()?;
    if !matches!(q, '"' | '\'') {
        return Some((s, ""));
    }
    let (path, rest) = s.strip_prefix(q)?.split_once(q)?;
    if path.is_empty() || path.trim() != path || !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some((path, rest.trim()))
}

fn norm_dir(s: &str) -> &str {
    // A backslash is a valid filename character on Linux. Do not collapse
    // Windows drive roots or turn an absolute root into an empty directory.
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() || trimmed.ends_with(':') { s } else { trimmed }
}

/// Collapse redundant `/` and `/./` segments in a single-slash absolute POSIX
/// path for canonical deduplication, without ever resolving `..` traversal or
/// altering Windows/UNC paths or backslashes.
fn norm_posix_path(s: &str) -> String {
    if !s.starts_with('/') || s.starts_with("//") || s.contains("..") || s.ends_with('/') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    for seg in s[1..].split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        out.push('/');
        out.push_str(seg);
    }
    if out.is_empty() { "/".to_owned() } else { out }
}

/// Normalize launch options for deduplication: trim outer whitespace and
/// collapse runs of whitespace outside single/double quotes into a single
/// space, while preserving quoted arguments and escaped quotes verbatim.
pub fn normalize_launch_options(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut quote: Option<char> = None;
    let mut escaped_in_dq = false;
    let mut pending_space = false;
    for c in raw.trim().chars() {
        match (quote, c) {
            (Some('"'), c) if escaped_in_dq => {
                out.push(c);
                escaped_in_dq = false;
            }
            (Some('"'), '\\') => {
                out.push('\\');
                escaped_in_dq = true;
            }
            (Some(q), c) if c == q => {
                out.push(c);
                quote = None;
            }
            (Some(_), c) => out.push(c),
            (None, '"' | '\'') => {
                if pending_space && !out.is_empty() {
                    out.push(' ');
                }
                pending_space = false;
                quote = Some(c);
                out.push(c);
            }
            (None, c) if c.is_whitespace() => {
                pending_space = true;
            }
            (None, c) => {
                if pending_space && !out.is_empty() {
                    out.push(' ');
                }
                pending_space = false;
                out.push(c);
            }
        }
    }
    out
}

/// Canonical deduplication key `(exe, start_dir, normalized_launch_options)`
/// so shortcuts sharing the same executable path with different launch options
/// are always treated as distinct entries, while quoted inline arguments,
/// redundant POSIX path separators, trailing `start_dir` slashes, and extra
/// unquoted whitespace match canonically.
pub fn dedup_key(exe: &str, start_dir: &str, launch_options: &str) -> (String, String, String) {
    let trimmed_opts = launch_options.trim();
    let (canonical_exe, merged_opts) = match split_exe(exe) {
        Some((path, inline)) if !inline.is_empty() => {
            if let Some(merged) = merge_launch_options(inline, trimmed_opts) {
                (path, merged)
            } else {
                (path_payload(exe.trim()), trimmed_opts.to_owned())
            }
        }
        Some((path, _)) => (path, trimmed_opts.to_owned()),
        None => (path_payload(exe.trim()), trimmed_opts.to_owned()),
    };
    let exe = norm_posix_path(canonical_exe);
    let start_dir = norm_posix_path(norm_dir(path_payload(start_dir.trim())));
    let launch_options = normalize_launch_options(&merged_opts);
    (exe, start_dir, launch_options)
}

fn same_launch(a: &Shortcut, b: &Shortcut) -> bool {
    a.dedup_key() == b.dedup_key()
}

fn distinct_launches(items: Vec<Shortcut>) -> Vec<Shortcut> {
    let mut out: Vec<Shortcut> = Vec::new();
    for s in items {
        if let Some(existing) = out.iter_mut().find(|o| o.app_id == s.app_id && same_launch(o, &s)) {
            // Never upgrade a missing app ID or visibility from another record.
            existing.hidden |= s.hidden || existing.name.is_empty() != s.name.is_empty();
            if existing.icon.is_empty() {
                existing.icon = s.icon;
            }
        } else {
            out.push(s);
        }
    }
    out
}

fn normalize_shortcuts(items: Vec<Shortcut>) -> Vec<Shortcut> {
    let mut out = distinct_launches(items);
    let mut id_counts = std::collections::HashMap::<u32, usize>::new();
    for s in &out {
        if s.app_id != 0 {
            *id_counts.entry(s.app_id).or_insert(0) += 1;
        }
    }
    if id_counts.values().all(|&count| count == 1) {
        return out;
    }
    for s in &mut out {
        if s.app_id != 0 && id_counts.get(&s.app_id).copied().unwrap_or(0) > 1 {
            s.app_id = 0;
        }
    }
    // Clearing a reused ID can create another copy of an ID-less row.
    // Keep distinct launcher profiles and combine visibility conservatively.
    distinct_launches(out)
}

/// Match launch::shell_words and UserOptions::parse. Only a complete word
/// is a wrapper placeholder, including when quoted or written in upper case.
/// Retain the original byte offsets so no other option is reformatted.
fn command_end(s: &str) -> Result<Option<usize>, ()> {
    let mut quote = None;
    let mut escaped_in_dq = false;
    let mut word = String::new();
    let mut found = None;
    for (at, c) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        match quote {
            Some('"') if escaped_in_dq => {
                word.push(c);
                escaped_in_dq = false;
            }
            Some('"') if c == '\\' => {
                escaped_in_dq = true;
            }
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() => {
                if found.is_none() && word.eq_ignore_ascii_case("%command%") {
                    found = Some(at);
                }
                word.clear();
            }
            None => word.push(c),
        }
    }
    if quote.is_some() || escaped_in_dq { Err(()) } else { Ok(found) }
}

fn merge_launch_options(inline: &str, options: &str) -> Option<String> {
    let placeholder = command_end(options).ok()?;
    if inline.is_empty() {
        return Some(options.to_owned());
    }
    // A placeholder from Exe would turn its arguments into a wrapper command.
    if command_end(inline).ok()?.is_some() {
        return None;
    }
    match placeholder {
        Some(end) => Some(format!("{} {inline}{}", &options[..end], &options[end..])),
        None if options.is_empty() => Some(inline.to_string()),
        None => Some(format!("{inline} {options}")),
    }
}

fn parse_raw(data: &[u8]) -> Vec<Shortcut> {
    parse_raw_checked(data).unwrap_or_default()
}

fn parse_raw_checked(data: &[u8]) -> Option<Vec<Shortcut>> {
    let root = vdf::binary::parse(data).ok()?;
    let list = root.obj("shortcuts")?;
    Some(list.iter()
        .filter_map(|(_, v)| v.as_obj())
        .filter_map(|o| {
            // The VDF reader already matches key names case-insensitively.
            let (exe, inline) = split_exe(o.str("Exe")?)?;
            // spawn_non_steam strips edge double quotes. Refuse an ambiguous
            // filename or control-corrupted payload rather than opening a different executable.
            if exe.starts_with('"')
                || exe.ends_with('"')
                || exe.chars().any(char::is_control)
                || inline.chars().any(|c| c.is_control() && c != '\t')
            {
                return None;
            }
            let options = o.str("LaunchOptions").unwrap_or_default().trim();
            if options.chars().any(|c| c.is_control() && c != '\t') {
                return None;
            }
            let start_dir = unquote(o.str("StartDir").unwrap_or_default());
            if start_dir.trim() != start_dir
                || start_dir.starts_with('"')
                || start_dir.ends_with('"')
                || start_dir.chars().any(char::is_control)
            {
                return None;
            }
            Some(Shortcut {
                name: o.str("AppName").unwrap_or_default().trim().to_string(),
                exe: exe.to_owned(),
                start_dir,
                launch_options: merge_launch_options(inline, options)?,
                icon: unquote(o.str("icon").unwrap_or_default()),
                hidden: o.str("IsHidden").is_some_and(|h| {
                    let h = h.trim();
                    !h.is_empty() && h != "0" && !h.eq_ignore_ascii_case("false")
                }),
                // Binary KeyValues encodes signed i32. Some writers emit u32 text.
                // Never truncate a corrupt wider value to another game's ID.
                app_id: o
                    .str("appid")
                    .and_then(|a| {
                        let a = a.trim();
                        a.parse::<u32>().ok().or_else(|| a.parse::<i32>().ok().map(|id| id as u32))
                    })
                    .unwrap_or(0),
            })
        })
        .collect())
}

/// Parse a `shortcuts.vdf`.
pub fn parse(data: &[u8]) -> Vec<Shortcut> {
    if data.len() as u64 > MAX_SHORTCUT_VDF_BYTES {
        return Vec::new();
    }
    normalize_shortcuts(parse_raw(data))
}

fn account_shortcut_file(userdata: &Path, id: u32) -> Option<PathBuf> {
    (id != 0).then(|| userdata.join(id.to_string()).join("config").join("shortcuts.vdf"))
}

fn is_account_dir_name(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|s| s.parse::<u32>().is_ok_and(|id| id != 0 && id.to_string() == s))
}

fn select_files(
    userdata: &Path,
    account_id: Option<u32>,
    is_file: impl Fn(&Path) -> bool,
    account_dirs: impl FnOnce(&Path) -> Vec<PathBuf>,
) -> Vec<PathBuf> {
    if let Some(id) = account_id {
        return account_shortcut_file(userdata, id).filter(|f| is_file(f)).into_iter().collect();
    }
    let mut out: Vec<PathBuf> = account_dirs(userdata)
        .into_iter()
        .filter(|d| d.file_name().is_some_and(is_account_dir_name))
        .map(|d| d.join("config").join("shortcuts.vdf"))
        .filter(|f| is_file(f))
        .collect();
    out.sort();
    out
}

/// The `shortcuts.vdf` files of a Steam install: only this account's when
/// `account_id` is `Some`, else every numeric account's on this PC.
pub fn files(steam_root: &Path, account_id: Option<u32>) -> Vec<PathBuf> {
    if steam_root.as_os_str().is_empty() {
        return Vec::new();
    }
    let userdata = steam_root.join("userdata");
    let plain_dir = |path: &Path| std::fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.is_dir() && !crate::is_symlink_or_reparse(&meta));
    if !plain_dir(&userdata) { return Vec::new(); }
    select_files(
        &userdata,
        account_id,
        |file| file.parent().is_some_and(|config| {
            config.parent().is_some_and(&plain_dir) && plain_dir(config)
        }) && std::fs::symlink_metadata(file)
            .is_ok_and(|meta| meta.is_file() && !crate::is_symlink_or_reparse(&meta)),
        |dir| std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default(),
    )
}

/// Read a *single* account's display discovery source. A genuinely absent
/// file is an empty list; inaccessible, redirected, oversized or malformed
/// data is a failed refresh, not evidence that the account has no shortcuts.
/// The legacy import/launch readers keep their existing fail-closed behavior.
pub fn load_account_discovery(steam_root: &Path, account_id: u32) -> Result<Vec<Shortcut>, ()> {
    use std::io::ErrorKind;
    if steam_root.as_os_str().is_empty() || account_id == 0 {
        return Err(());
    }
    // The selected Steam root may itself be a trusted alias. Descendants may not.
    if !std::fs::metadata(steam_root).map_err(|_| ())?.is_dir() {
        return Err(());
    }
    let userdata = steam_root.join("userdata");
    let account = userdata.join(account_id.to_string());
    let config = account.join("config");
    for dir in [&userdata, &account, &config] {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() && !crate::is_symlink_or_reparse(&meta) => (),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            _ => return Err(()),
        }
    }
    let path = config.join("shortcuts.vdf");
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && !crate::is_symlink_or_reparse(&meta) => (),
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        _ => return Err(()),
    }
    let data = read_shortcut_vdf(&path).ok_or(())?;
    Ok(normalize_shortcuts(parse_raw_checked(&data).ok_or(())?))
}

/// Every non-Steam game in a Steam install (see [`files`]), without
/// duplicates. A shared launcher may serve multiple game profiles or start directories.
pub fn load(steam_root: &Path, account_id: Option<u32>) -> Vec<Shortcut> {
    let mut raw = Vec::new();
    for f in files(steam_root, account_id) {
        let Some(data) = read_shortcut_vdf(&f) else { continue };
        raw.extend(parse_raw(&data));
    }
    normalize_shortcuts(raw)
}

fn unique_app_id_for_exe(shortcuts: &[Shortcut], exe: &Path) -> Option<u32> {
    if exe.as_os_str().is_empty() {
        return None;
    }
    let mut matched = shortcuts.iter().filter(|s| Path::new(&s.exe) == exe);
    let first = matched.next()?;
    if matched.next().is_some() || first.app_id == 0 {
        return None;
    }
    Some(first.app_id)
}

/// Look up Steam's non-Steam shortcut app id for `exe` (if uniquely registered in
/// `shortcuts.vdf` with a non-zero id), so Aurora can reuse Steam's Proton prefix.
pub fn app_id_for_exe(steam_root: &Path, account_id: Option<u32>, exe: &Path) -> Option<u32> {
    if steam_root.as_os_str().is_empty() {
        return None;
    }
    unique_app_id_for_exe(&load(steam_root, account_id), exe)
}

/// Supported raster image extensions for Aurora-managed custom shortcut covers.
/// Stored strictly in Aurora's local metadata; Steam's `shortcuts.vdf` is never mutated.
pub const CUSTOM_COVER_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif"];

/// Validate a user-supplied custom cover image path for a non-Steam shortcut.
///
/// - Empty or whitespace-only input returns `Ok(None)` (clears the custom cover).
/// - Balanced outer double quotes (e.g. from "Copy as path") are stripped.
/// - Rejects control characters, relative paths, `..` traversal segments,
///   unsupported extensions, and missing or non-file targets.
pub fn validate_cover_path(raw: &str) -> Result<Option<PathBuf>, &'static str> {
    if raw.chars().any(char::is_control) {
        return Err("Invalid cover image path.");
    }
    let cleaned = unquote(raw);
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(cleaned);
    if !path.is_absolute() {
        return Err("Cover image path must be an absolute file path.");
    }
    #[cfg(windows)]
    if !matches!(path.components().next(),
        Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err("Cover image path must be on a local drive.");
    }
    if path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err("Cover image path must not contain parent directory traversal.");
    }
    let ext_ok = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| CUSTOM_COVER_EXTENSIONS.iter().any(|allowed| allowed.eq_ignore_ascii_case(e)));
    if !ext_ok {
        return Err("Unsupported cover image format. Choose a PNG, JPG, WebP, BMP, or GIF file.");
    }
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() => Ok(Some(path)),
        Ok(_) => Err("Cover image path must point to an image file."),
        Err(_) => Err("Cover image file not found."),
    }
}

/// Convert a validated local image path to a `file://` URI suitable for UI cover loading.
fn path_to_file_url(path: &Path) -> String {
    // Backslashes are ordinary filename bytes on Unix, not path separators.
    #[cfg(windows)]
    let raw = path.to_string_lossy().replace('\\', "/");
    #[cfg(not(windows))]
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    let raw = raw.strip_prefix("//?/").unwrap_or(&raw);
    let mut encoded = String::with_capacity(raw.len() + 16);
    encoded.push_str("file://");
    if !raw.starts_with('/') {
        encoded.push('/');
    }
    for byte in raw.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b':' => {
                encoded.push(*byte as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

/// Resolve a stored custom cover path to a `file://` URL if the path is still
/// valid and the image file exists on disk. Returns `None` as a safe fallback
/// when unset, invalid, or missing.
pub fn resolve_cover_url(stored: Option<&str>) -> Option<String> {
    let path = validate_cover_path(stored?).ok()??;
    Some(path_to_file_url(&path))
}

/// Read-only, symlink-safe lookup of Steam's per-account custom grid cover art
/// under `<steam_root>/userdata/<account_id>/config/grid/` for `app_id`.
///
/// Prefers portrait capsule art (`{app_id}p.{png,jpg,jpeg,webp}`) and falls
/// back to standard grid art (`{app_id}.{png,jpg,jpeg,webp}`). Never mutates
/// Steam's `userdata/` or `shortcuts.vdf`.
pub fn resolve_grid_cover_url(steam_root: &Path, account_id: u32, app_id: u32) -> Option<String> {
    if account_id == 0 || app_id == 0 || steam_root.as_os_str().is_empty() {
        return None;
    }
    let plain_dir = |path: &Path| {
        std::fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.is_dir() && !crate::is_symlink_or_reparse(&meta))
    };
    let userdata = steam_root.join("userdata");
    let account = userdata.join(account_id.to_string());
    let config = account.join("config");
    let grid = config.join("grid");
    if !plain_dir(&userdata) || !plain_dir(&account) || !plain_dir(&config) || !plain_dir(&grid) {
        return None;
    }
    const GRID_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp"];
    for suffix in ["p", ""] {
        for ext in GRID_EXTS {
            let candidate = grid.join(format!("{app_id}{suffix}.{ext}"));
            let Ok(meta) = std::fs::symlink_metadata(&candidate) else { continue };
            if meta.is_file() && !crate::is_symlink_or_reparse(&meta) {
                return Some(path_to_file_url(&candidate));
            }
        }
    }
    None
}

/// Outcome of an idempotent non-Steam / APK shortcut upsert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertOutcome {
    /// A genuinely new shortcut entry was appended at `index`.
    Inserted { index: usize, app_id: u32 },
    /// An existing canonically matching shortcut at `index` had missing metadata
    /// (empty icon/name, zero app_id, or new tags) backfilled in place without
    /// altering entry order or existing tags/icons.
    Updated { index: usize, app_id: u32 },
    /// An identical shortcut already existed at `index`; zero mutations applied.
    Unchanged { index: usize, app_id: u32 },
}

/// Idempotently upsert `incoming` into an in-memory `Shortcut` list using
/// canonical [`dedup_key`] matching.
///
/// Re-adding an identical APK / non-Steam shortcut preserves entry order,
/// existing non-zero `app_id`, existing non-empty `name` and `icon`, and never
/// duplicates entries.
pub fn upsert_shortcut(shortcuts: &mut Vec<Shortcut>, incoming: Shortcut) -> UpsertOutcome {
    let target_key = incoming.dedup_key();
    let id_in_use_elsewhere = |id: u32, skip_idx: usize, list: &[Shortcut]| {
        id != 0
            && list
                .iter()
                .enumerate()
                .any(|(i, s)| i != skip_idx && s.app_id == id)
    };
    if let Some(index) = shortcuts.iter().position(|s| s.dedup_key() == target_key) {
        let mut changed = false;
        let can_fill_id = shortcuts[index].app_id == 0
            && incoming.app_id != 0
            && !id_in_use_elsewhere(incoming.app_id, index, shortcuts);
        let existing = &mut shortcuts[index];
        if can_fill_id {
            existing.app_id = incoming.app_id;
            changed = true;
        }
        if existing.name.trim().is_empty() && !incoming.name.trim().is_empty() {
            existing.name = incoming.name.trim().to_owned();
            changed = true;
        }
        if existing.icon.is_empty() && !incoming.icon.is_empty() {
            existing.icon = unquote(&incoming.icon);
            changed = true;
        }
        let app_id = existing.app_id;
        return if changed {
            UpsertOutcome::Updated { index, app_id }
        } else {
            UpsertOutcome::Unchanged { index, app_id }
        };
    }
    let index = shortcuts.len();
    let app_id = incoming.app_id;
    shortcuts.push(incoming);
    UpsertOutcome::Inserted { index, app_id }
}

const BIN_OBJECT: u8 = 0x00;
const BIN_STRING: u8 = 0x01;
const BIN_INT32: u8 = 0x02;
const BIN_FLOAT32: u8 = 0x03;
const BIN_POINTER: u8 = 0x04;
const BIN_COLOR: u8 = 0x06;
const BIN_UINT64: u8 = 0x07;
const BIN_END: u8 = 0x08;
const BIN_INT64: u8 = 0x0A;
const BIN_END_ALT: u8 = 0x0B;

#[derive(Debug, Clone, PartialEq, Eq)]
struct BinaryKvField {
    key: Vec<u8>,
    value: BinaryKvValue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BinaryKvValue {
    Object { fields: Vec<BinaryKvField>, end_tag: u8 },
    String(Vec<u8>),
    Int32(i32),
    Float32([u8; 4]),
    Pointer([u8; 4]),
    Color([u8; 4]),
    Uint64(u64),
    Int64(i64),
}

fn kv_read_cstr(data: &[u8], pos: &mut usize) -> Result<Vec<u8>, &'static str> {
    let rest = data.get(*pos..).ok_or("unexpected EOF in binary VDF string")?;
    let end = rest.iter().position(|&b| b == 0).ok_or("unterminated binary VDF string")?;
    *pos += end + 1;
    Ok(rest[..end].to_vec())
}

fn kv_read_bytes<const N: usize>(data: &[u8], pos: &mut usize) -> Result<[u8; N], &'static str> {
    let end = pos.checked_add(N).ok_or("binary VDF offset overflow")?;
    let slice = data.get(*pos..end).ok_or("truncated binary VDF scalar")?;
    *pos = end;
    slice.try_into().map_err(|_| "truncated binary VDF scalar")
}

fn kv_read_object(
    data: &[u8],
    pos: &mut usize,
    depth: usize,
) -> Result<(Vec<BinaryKvField>, Option<u8>), &'static str> {
    if depth >= vdf::MAX_DEPTH {
        return Err("binary VDF nesting depth exceeded");
    }
    let mut fields = Vec::new();
    loop {
        let Some(&kind) = data.get(*pos) else {
            return if depth == 0 {
                Ok((fields, None))
            } else {
                Err("unexpected EOF inside binary VDF object")
            };
        };
        *pos += 1;
        if kind == BIN_END || kind == BIN_END_ALT {
            return Ok((fields, Some(kind)));
        }
        let key = kv_read_cstr(data, pos)?;
        let value = match kind {
            BIN_OBJECT => {
                let (children, end_tag) = kv_read_object(data, pos, depth + 1)?;
                let end_tag = end_tag.ok_or("unterminated nested binary VDF object")?;
                BinaryKvValue::Object { fields: children, end_tag }
            }
            BIN_STRING => BinaryKvValue::String(kv_read_cstr(data, pos)?),
            BIN_INT32 => BinaryKvValue::Int32(i32::from_le_bytes(kv_read_bytes::<4>(data, pos)?)),
            BIN_FLOAT32 => BinaryKvValue::Float32(kv_read_bytes::<4>(data, pos)?),
            BIN_POINTER => BinaryKvValue::Pointer(kv_read_bytes::<4>(data, pos)?),
            BIN_COLOR => BinaryKvValue::Color(kv_read_bytes::<4>(data, pos)?),
            BIN_UINT64 => BinaryKvValue::Uint64(u64::from_le_bytes(kv_read_bytes::<8>(data, pos)?)),
            BIN_INT64 => BinaryKvValue::Int64(i64::from_le_bytes(kv_read_bytes::<8>(data, pos)?)),
            _ => return Err("unsupported binary VDF type byte"),
        };
        fields.push(BinaryKvField { key, value });
    }
}

fn kv_write_field(out: &mut Vec<u8>, field: &BinaryKvField, depth: usize) {
    if depth >= vdf::MAX_DEPTH {
        return;
    }
    match &field.value {
        BinaryKvValue::Object { fields, end_tag } => {
            out.push(BIN_OBJECT);
            out.extend_from_slice(&field.key);
            out.push(0);
            for child in fields {
                kv_write_field(out, child, depth + 1);
            }
            out.push(*end_tag);
        }
        BinaryKvValue::String(bytes) => {
            out.push(BIN_STRING);
            out.extend_from_slice(&field.key);
            out.push(0);
            out.extend_from_slice(bytes);
            out.push(0);
        }
        BinaryKvValue::Int32(val) => {
            out.push(BIN_INT32);
            out.extend_from_slice(&field.key);
            out.push(0);
            out.extend_from_slice(&val.to_le_bytes());
        }
        BinaryKvValue::Float32(raw) => {
            out.push(BIN_FLOAT32);
            out.extend_from_slice(&field.key);
            out.push(0);
            out.extend_from_slice(raw);
        }
        BinaryKvValue::Pointer(raw) => {
            out.push(BIN_POINTER);
            out.extend_from_slice(&field.key);
            out.push(0);
            out.extend_from_slice(raw);
        }
        BinaryKvValue::Color(raw) => {
            out.push(BIN_COLOR);
            out.extend_from_slice(&field.key);
            out.push(0);
            out.extend_from_slice(raw);
        }
        BinaryKvValue::Uint64(val) => {
            out.push(BIN_UINT64);
            out.extend_from_slice(&field.key);
            out.push(0);
            out.extend_from_slice(&val.to_le_bytes());
        }
        BinaryKvValue::Int64(val) => {
            out.push(BIN_INT64);
            out.extend_from_slice(&field.key);
            out.push(0);
            out.extend_from_slice(&val.to_le_bytes());
        }
    }
}

fn validate_vdf_text_field(s: &str, allow_tab: bool) -> Result<(), &'static str> {
    if s.contains('\0') {
        return Err("binary VDF string contains NUL byte");
    }
    if s.chars().any(|c| c.is_control() && !(allow_tab && c == '\t')) {
        return Err("binary VDF string contains forbidden control character");
    }
    Ok(())
}

/// One lossless binary KeyValues entry inside `shortcuts.vdf`.
///
/// Preserves exact field order, key casing, binary scalar types, `tags`, and
/// any Steam/third-party fields (`LastPlayTime`, `AllowDesktopConfig`,
/// `AllowOverlay`, `OpenVR`, `Devkit`, etc.) verbatim across read/write cycles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutVdfEntry {
    key: Vec<u8>,
    fields: Vec<BinaryKvField>,
    end_tag: u8,
}

impl ShortcutVdfEntry {
    fn find_field(&self, name: &str) -> Option<&BinaryKvField> {
        self.fields
            .iter()
            .find(|f| std::str::from_utf8(&f.key).is_ok_and(|k| k.eq_ignore_ascii_case(name)))
    }

    fn find_field_mut(&mut self, name: &str) -> Option<&mut BinaryKvField> {
        self.fields
            .iter_mut()
            .find(|f| std::str::from_utf8(&f.key).is_ok_and(|k| k.eq_ignore_ascii_case(name)))
    }

    fn str_field(&self, name: &str) -> Option<String> {
        match &self.find_field(name)?.value {
            BinaryKvValue::String(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
            BinaryKvValue::Int32(n) => Some(n.to_string()),
            BinaryKvValue::Uint64(n) => Some(n.to_string()),
            BinaryKvValue::Int64(n) => Some(n.to_string()),
            _ => None,
        }
    }

    /// The entry's Steam non-Steam app ID (0 if missing or out of range).
    pub fn app_id(&self) -> u32 {
        match self.find_field("appid").map(|f| &f.value) {
            Some(BinaryKvValue::Int32(id)) => *id as u32,
            Some(BinaryKvValue::String(bytes)) => {
                let s = String::from_utf8_lossy(bytes);
                let a = s.trim();
                a.parse::<u32>()
                    .ok()
                    .or_else(|| a.parse::<i32>().ok().map(|id| id as u32))
                    .unwrap_or(0)
            }
            _ => 0,
        }
    }

    /// Display name (`AppName`), trimmed.
    pub fn name(&self) -> String {
        self.str_field("AppName").unwrap_or_default().trim().to_owned()
    }

    /// Raw `Exe` string from VDF (may include Steam's outer quotes / inline args).
    pub fn raw_exe(&self) -> Option<String> {
        self.str_field("Exe")
    }

    /// Parsed executable path (unquoted, without inline args), if valid.
    pub fn exe(&self) -> Option<String> {
        let raw = self.raw_exe()?;
        let (exe, _) = split_exe(&raw)?;
        Some(exe.to_owned())
    }

    /// Parsed `StartDir` (unquoted).
    pub fn start_dir(&self) -> String {
        unquote(&self.str_field("StartDir").unwrap_or_default())
    }

    /// Effective `LaunchOptions` (merging any inline arguments from `Exe`).
    pub fn launch_options(&self) -> String {
        let options = self.str_field("LaunchOptions").unwrap_or_default();
        let options = options.trim();
        let raw_exe = self.raw_exe();
        let inline = raw_exe
            .as_deref()
            .and_then(split_exe)
            .map(|(_, inline)| inline)
            .unwrap_or("");
        merge_launch_options(inline, options).unwrap_or_else(|| options.to_owned())
    }

    /// Parsed `icon` path (unquoted).
    pub fn icon(&self) -> String {
        unquote(&self.str_field("icon").unwrap_or_default())
    }

    /// Whether `IsHidden` is set.
    pub fn hidden(&self) -> bool {
        self.str_field("IsHidden").is_some_and(|h| {
            let h = h.trim();
            !h.is_empty() && h != "0" && !h.eq_ignore_ascii_case("false")
        })
    }

    /// Ordered list of tag strings in the entry's `tags` sub-object.
    pub fn tags(&self) -> Vec<String> {
        let Some(BinaryKvValue::Object { fields, .. }) = self.find_field("tags").map(|f| &f.value) else {
            return Vec::new();
        };
        fields
            .iter()
            .filter_map(|f| match &f.value {
                BinaryKvValue::String(b) => Some(String::from_utf8_lossy(b).into_owned()),
                _ => None,
            })
            .collect()
    }

    /// Canonical deduplication key `(exe, start_dir, normalized_launch_options)`,
    /// or `None` when the entry lacks a valid executable.
    pub fn canonical_dedup_key(&self) -> Option<(String, String, String)> {
        let raw_exe = self.raw_exe()?;
        if raw_exe.trim().is_empty() {
            return None;
        }
        let raw_start_dir = self.str_field("StartDir").unwrap_or_default();
        let raw_opts = self.str_field("LaunchOptions").unwrap_or_default();
        Some(dedup_key(&raw_exe, &raw_start_dir, &raw_opts))
    }

    /// Project this binary VDF entry to a [`Shortcut`] using the exact same
    /// validation rules as [`parse`].
    pub fn to_shortcut(&self) -> Option<Shortcut> {
        let raw_exe = self.raw_exe()?;
        let (exe, inline) = split_exe(&raw_exe)?;
        if exe.starts_with('"')
            || exe.ends_with('"')
            || exe.chars().any(char::is_control)
            || inline.chars().any(|c| c.is_control() && c != '\t')
        {
            return None;
        }
        let raw_opts = self.str_field("LaunchOptions").unwrap_or_default();
        let options = raw_opts.trim();
        if options.chars().any(|c| c.is_control() && c != '\t') {
            return None;
        }
        let start_dir = self.start_dir();
        if start_dir.trim() != start_dir
            || start_dir.starts_with('"')
            || start_dir.ends_with('"')
            || start_dir.chars().any(char::is_control)
        {
            return None;
        }
        Some(Shortcut {
            name: self.name(),
            exe: exe.to_owned(),
            start_dir,
            launch_options: merge_launch_options(inline, options)?,
            icon: self.icon(),
            hidden: self.hidden(),
            app_id: self.app_id(),
        })
    }

    /// Build a Steam-format binary VDF entry from a [`Shortcut`] and tags.
    pub fn from_shortcut(shortcut: &Shortcut, tags: &[&str]) -> Result<Self, &'static str> {
        let name = shortcut.name.trim();
        validate_vdf_text_field(name, false)?;
        let (exe_clean, merged_opts) = match split_exe(&shortcut.exe) {
            Some((path, inline)) => {
                validate_vdf_text_field(path, false)?;
                validate_vdf_text_field(inline, true)?;
                let opts_trimmed = shortcut.launch_options.trim();
                validate_vdf_text_field(opts_trimmed, true)?;
                let merged = merge_launch_options(inline, opts_trimmed)
                    .ok_or("invalid launch options or unmatched quote")?;
                (path.to_owned(), merged)
            }
            None => return Err("invalid or empty shortcut executable"),
        };
        if exe_clean.is_empty()
            || exe_clean.starts_with('"')
            || exe_clean.ends_with('"')
            || (exe_clean.contains('"') && exe_clean.starts_with('\''))
        {
            return Err("invalid or empty shortcut executable");
        }
        let start_dir_clean = unquote(&shortcut.start_dir);
        validate_vdf_text_field(&start_dir_clean, false)?;
        if start_dir_clean.trim() != start_dir_clean
            || start_dir_clean.starts_with('"')
            || start_dir_clean.ends_with('"')
        {
            return Err("invalid shortcut start directory");
        }
        let icon_clean = unquote(&shortcut.icon);
        validate_vdf_text_field(&icon_clean, false)?;

        let mut tag_fields = Vec::new();
        for raw_tag in tags {
            let tag = raw_tag.trim();
            if tag.is_empty() {
                continue;
            }
            validate_vdf_text_field(tag, false)?;
            if !tag_fields.iter().any(|f: &BinaryKvField| {
                matches!(&f.value, BinaryKvValue::String(b) if b.as_slice() == tag.as_bytes())
            }) {
                tag_fields.push(BinaryKvField {
                    key: tag_fields.len().to_string().into_bytes(),
                    value: BinaryKvValue::String(tag.as_bytes().to_vec()),
                });
            }
        }

        let formatted_exe = if exe_clean.contains('"') {
            exe_clean
        } else {
            format!("\"{exe_clean}\"")
        };
        let formatted_start_dir = if start_dir_clean.is_empty() {
            String::new()
        } else if start_dir_clean.contains('"') {
            start_dir_clean
        } else {
            format!("\"{start_dir_clean}\"")
        };

        let fields = vec![
            BinaryKvField { key: b"appid".to_vec(), value: BinaryKvValue::Int32(shortcut.app_id as i32) },
            BinaryKvField { key: b"AppName".to_vec(), value: BinaryKvValue::String(name.as_bytes().to_vec()) },
            BinaryKvField { key: b"Exe".to_vec(), value: BinaryKvValue::String(formatted_exe.into_bytes()) },
            BinaryKvField {
                key: b"StartDir".to_vec(),
                value: BinaryKvValue::String(formatted_start_dir.into_bytes()),
            },
            BinaryKvField { key: b"icon".to_vec(), value: BinaryKvValue::String(icon_clean.into_bytes()) },
            BinaryKvField { key: b"ShortcutPath".to_vec(), value: BinaryKvValue::String(Vec::new()) },
            BinaryKvField {
                key: b"LaunchOptions".to_vec(),
                value: BinaryKvValue::String(merged_opts.into_bytes()),
            },
            BinaryKvField {
                key: b"IsHidden".to_vec(),
                value: BinaryKvValue::Int32(i32::from(shortcut.hidden)),
            },
            BinaryKvField { key: b"AllowDesktopConfig".to_vec(), value: BinaryKvValue::Int32(1) },
            BinaryKvField { key: b"AllowOverlay".to_vec(), value: BinaryKvValue::Int32(1) },
            BinaryKvField { key: b"OpenVR".to_vec(), value: BinaryKvValue::Int32(0) },
            BinaryKvField { key: b"LastPlayTime".to_vec(), value: BinaryKvValue::Int32(0) },
            BinaryKvField {
                key: b"tags".to_vec(),
                value: BinaryKvValue::Object { fields: tag_fields, end_tag: BIN_END },
            },
        ];

        Ok(Self {
            key: Vec::new(),
            fields,
            end_tag: BIN_END,
        })
    }

    fn set_str_field(&mut self, canonical_name: &str, value: &str) {
        let bytes = value.as_bytes().to_vec();
        if let Some(field) = self.find_field_mut(canonical_name) {
            field.value = BinaryKvValue::String(bytes);
        } else {
            self.fields.push(BinaryKvField {
                key: canonical_name.as_bytes().to_vec(),
                value: BinaryKvValue::String(bytes),
            });
        }
    }

    fn set_app_id(&mut self, app_id: u32) {
        if let Some(field) = self.find_field_mut("appid") {
            field.value = BinaryKvValue::Int32(app_id as i32);
        } else {
            self.fields.insert(
                0,
                BinaryKvField {
                    key: b"appid".to_vec(),
                    value: BinaryKvValue::Int32(app_id as i32),
                },
            );
        }
    }

    fn merge_tags(&mut self, incoming_tags: &[&str]) -> Result<bool, &'static str> {
        let mut to_add: Vec<&str> = Vec::new();
        let existing = self.tags();
        for raw in incoming_tags {
            let tag = raw.trim();
            if tag.is_empty() {
                continue;
            }
            validate_vdf_text_field(tag, false)?;
            if !existing.iter().any(|t| t == tag) && !to_add.contains(&tag) {
                to_add.push(tag);
            }
        }
        if to_add.is_empty() {
            return Ok(false);
        }
        if let Some(BinaryKvValue::Object { fields, .. }) =
            self.find_field_mut("tags").map(|f| &mut f.value)
        {
            // Imported/third-party groups can have sparse keys and typed
            // extension children. Keep them in place, and allocate only new keys.
            let additions = {
                let occupied: std::collections::HashSet<&[u8]> =
                    fields.iter().map(|f| f.key.as_slice()).collect();
                let mut next = fields.len();
                to_add
                    .into_iter()
                    .map(|tag| {
                        let key = loop {
                            let key = next.to_string().into_bytes();
                            next += 1;
                            if !occupied.contains(key.as_slice()) {
                                break key;
                            }
                        };
                        BinaryKvField {
                            key,
                            value: BinaryKvValue::String(tag.as_bytes().to_vec()),
                        }
                    })
                    .collect::<Vec<_>>()
            };
            fields.extend(additions);
        } else {
            let tag_fields = to_add
                .into_iter()
                .enumerate()
                .map(|(idx, tag)| BinaryKvField {
                    key: idx.to_string().into_bytes(),
                    value: BinaryKvValue::String(tag.as_bytes().to_vec()),
                })
                .collect();
            self.fields.push(BinaryKvField {
                key: b"tags".to_vec(),
                value: BinaryKvValue::Object {
                    fields: tag_fields,
                    end_tag: BIN_END,
                },
            });
        }
        Ok(true)
    }

    fn matches_agy_test_prefix(&self, prefix: &str) -> bool {
        if prefix.is_empty() {
            return false;
        }
        let lower_prefix = prefix.to_ascii_lowercase();
        if self.name().to_ascii_lowercase().starts_with(&lower_prefix) {
            return true;
        }
        if let Some(exe) = self.exe()
            && exe_file_name(&exe).to_ascii_lowercase().starts_with(&lower_prefix)
        {
            return true;
        }
        self.tags()
            .iter()
            .any(|tag| tag.to_ascii_lowercase().starts_with(&lower_prefix))
    }
}

/// Lossless binary `shortcuts.vdf` document supporting idempotent APK /
/// non-Steam deduplication, clean test-entry removal with zero byte pollution,
/// and atomic persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutVdf {
    prefix_fields: Vec<BinaryKvField>,
    shortcuts_key: Vec<u8>,
    entries: Vec<ShortcutVdfEntry>,
    shortcuts_end_tag: u8,
    suffix_fields: Vec<BinaryKvField>,
    root_end_tag: Option<u8>,
}

impl Default for ShortcutVdf {
    fn default() -> Self {
        Self::empty()
    }
}

impl ShortcutVdf {
    /// Construct a valid empty `shortcuts.vdf` (`\x00shortcuts\x00\x08\x08`).
    pub fn empty() -> Self {
        Self {
            prefix_fields: Vec::new(),
            shortcuts_key: b"shortcuts".to_vec(),
            entries: Vec::new(),
            shortcuts_end_tag: BIN_END,
            suffix_fields: Vec::new(),
            root_end_tag: Some(BIN_END),
        }
    }

    /// Parse a binary `shortcuts.vdf` buffer losslessly, rejecting truncated,
    /// oversized, or structurally corrupted inputs.
    pub fn parse_bytes(data: &[u8]) -> Result<Self, &'static str> {
        if data.is_empty() {
            return Err("empty binary VDF buffer");
        }
        if (data.len() as u64) > MAX_SHORTCUT_VDF_BYTES {
            return Err("binary VDF exceeds maximum allowed size");
        }
        let mut pos = 0;
        let (root_fields, root_end_tag) = kv_read_object(data, &mut pos, 0)?;
        if pos != data.len() {
            return Err("trailing bytes after binary VDF root");
        }
        let shortcuts_idx = root_fields
            .iter()
            .position(|f| {
                std::str::from_utf8(&f.key).is_ok_and(|k| k.eq_ignore_ascii_case("shortcuts"))
            })
            .ok_or("missing shortcuts root object")?;

        let mut iter = root_fields.into_iter();
        let mut prefix_fields = Vec::with_capacity(shortcuts_idx);
        for _ in 0..shortcuts_idx {
            if let Some(f) = iter.next() {
                prefix_fields.push(f);
            }
        }
        let shortcuts_field = iter.next().ok_or("missing shortcuts root object")?;
        let suffix_fields: Vec<BinaryKvField> = iter.collect();
        let shortcuts_key = shortcuts_field.key;
        let BinaryKvValue::Object {
            fields: raw_entries,
            end_tag: shortcuts_end_tag,
        } = shortcuts_field.value
        else {
            return Err("shortcuts root value is not an object");
        };

        let mut entries = Vec::with_capacity(raw_entries.len());
        for entry in raw_entries {
            let BinaryKvValue::Object { fields, end_tag } = entry.value else {
                return Err("shortcut entry is not an object");
            };
            entries.push(ShortcutVdfEntry {
                key: entry.key,
                fields,
                end_tag,
            });
        }

        Ok(Self {
            prefix_fields,
            shortcuts_key,
            entries,
            shortcuts_end_tag,
            suffix_fields,
            root_end_tag,
        })
    }

    /// Serialize this document back into binary KeyValues `shortcuts.vdf` bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.entries.len().saturating_mul(160) + 16);
        for field in &self.prefix_fields {
            kv_write_field(&mut out, field, 1);
        }
        out.push(BIN_OBJECT);
        out.extend_from_slice(&self.shortcuts_key);
        out.push(0);
        for entry in &self.entries {
            out.push(BIN_OBJECT);
            out.extend_from_slice(&entry.key);
            out.push(0);
            for field in &entry.fields {
                kv_write_field(&mut out, field, 3);
            }
            out.push(entry.end_tag);
        }
        out.push(self.shortcuts_end_tag);
        for field in &self.suffix_fields {
            kv_write_field(&mut out, field, 1);
        }
        if let Some(tag) = self.root_end_tag {
            out.push(tag);
        }
        out
    }

    /// Load a binary `shortcuts.vdf` from disk.
    ///
    /// Returns [`ShortcutVdf::empty`] when the file does not yet exist or is 0
    /// bytes. Rejects symlinks/reparse points, oversized files, and corrupt
    /// non-empty VDF payloads fail-closed.
    pub fn load_file(path: &Path) -> std::io::Result<Self> {
        use std::io::Read;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let parent_meta = std::fs::symlink_metadata(parent)?;
            if !parent_meta.is_dir() || crate::is_symlink_or_reparse(&parent_meta) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "parent directory is not a real directory",
                ));
            }
        }
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::empty()),
            Err(e) => return Err(e),
        };
        if !meta.is_file() || crate::is_symlink_or_reparse(&meta) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "shortcuts.vdf is not a regular file",
            ));
        }
        if meta.len() > MAX_SHORTCUT_VDF_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "shortcuts.vdf exceeds maximum allowed size",
            ));
        }
        let file = std::fs::File::open(path)?;
        let file_meta = file.metadata()?;
        if !file_meta.is_file() || crate::is_symlink_or_reparse(&file_meta) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "shortcuts.vdf changed during validation",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (file_meta.dev(), file_meta.ino()) != (meta.dev(), meta.ino()) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "shortcuts.vdf changed during read",
                ));
            }
        }
        let mut bytes = Vec::new();
        file.take(MAX_SHORTCUT_VDF_BYTES + 1).read_to_end(&mut bytes)?;
        if (bytes.len() as u64) > MAX_SHORTCUT_VDF_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "shortcuts.vdf exceeds maximum allowed size",
            ));
        }
        if bytes.is_empty() {
            return Ok(Self::empty());
        }
        Self::parse_bytes(&bytes)
            .map_err(|msg| std::io::Error::new(std::io::ErrorKind::InvalidData, msg))
    }

    /// Verify serialization round-trip and atomically persist `shortcuts.vdf`.
    pub fn save_file(&self, path: &Path) -> std::io::Result<()> {
        let bytes = self.to_bytes();
        if (bytes.len() as u64) > MAX_SHORTCUT_VDF_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "serialized shortcuts.vdf exceeds maximum allowed size",
            ));
        }
        // Fail closed before touching disk if serialization is not cleanly parseable.
        Self::parse_bytes(&bytes)
            .map_err(|msg| std::io::Error::new(std::io::ErrorKind::InvalidData, msg))?;
        crate::steam_settings::write_vdf_atomic(path, &bytes)
    }

    pub fn entries(&self) -> &[ShortcutVdfEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Project all valid entries into normalized [`Shortcut`] records matching [`parse`].
    pub fn to_shortcuts(&self) -> Vec<Shortcut> {
        let raw: Vec<Shortcut> = self
            .entries
            .iter()
            .filter_map(ShortcutVdfEntry::to_shortcut)
            .collect();
        normalize_shortcuts(raw)
    }

    fn next_entry_key(&self) -> Vec<u8> {
        let candidate = self.entries.len().to_string().into_bytes();
        if !self.entries.iter().any(|e| e.key == candidate) {
            return candidate;
        }
        let max_num = self
            .entries
            .iter()
            .filter_map(|e| std::str::from_utf8(&e.key).ok()?.parse::<usize>().ok())
            .max()
            .unwrap_or(self.entries.len());
        max_num.saturating_add(1).to_string().into_bytes()
    }

    fn reindex_sequential(&mut self) {
        for (idx, entry) in self.entries.iter_mut().enumerate() {
            entry.key = idx.to_string().into_bytes();
        }
    }

    fn remove_matching(&mut self, mut predicate: impl FnMut(&ShortcutVdfEntry) -> bool) -> usize {
        let before = self.entries.len();
        let mut removed_before_tail = false;
        let mut saw_removed = false;
        let mut kept = Vec::with_capacity(before);
        for entry in self.entries.drain(..) {
            if predicate(&entry) {
                saw_removed = true;
            } else {
                if saw_removed {
                    removed_before_tail = true;
                }
                kept.push(entry);
            }
        }
        self.entries = kept;
        let removed = before - self.entries.len();
        // Removing tail entries leaves prior keys bit-for-bit identical;
        // removing interior entries re-indexes contiguously so Steam sees no gaps.
        if removed_before_tail {
            self.reindex_sequential();
        }
        removed
    }

    /// Idempotently add or update a non-Steam / APK shortcut using canonical
    /// [`dedup_key`] matching.
    ///
    /// Re-adding an identical APK/app never creates duplicates, never alters
    /// entry order, never wipes existing icons/names/tags/app_ids, and never
    /// disturbs untouched binary VDF fields (`LastPlayTime`, `AllowOverlay`, etc.).
    pub fn upsert(&mut self, shortcut: &Shortcut, tags: &[&str]) -> Result<UpsertOutcome, &'static str> {
        // Validate the incoming payload up front so invalid/NUL data never mutates state.
        let built = ShortcutVdfEntry::from_shortcut(shortcut, tags)?;
        let target_key = built
            .canonical_dedup_key()
            .ok_or("invalid or empty shortcut executable")?;

        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.canonical_dedup_key().as_ref() == Some(&target_key))
        {
            let mut changed = false;
            let incoming_id = shortcut.app_id;
            let id_collision = incoming_id != 0
                && self
                    .entries
                    .iter()
                    .enumerate()
                    .any(|(i, e)| i != index && e.app_id() == incoming_id);

            let existing = &mut self.entries[index];
            if existing.app_id() == 0 && incoming_id != 0 && !id_collision {
                existing.set_app_id(incoming_id);
                changed = true;
            }
            let incoming_name = shortcut.name.trim();
            if existing.name().is_empty() && !incoming_name.is_empty() {
                existing.set_str_field("AppName", incoming_name);
                changed = true;
            }
            let incoming_icon = unquote(&shortcut.icon);
            if existing.icon().is_empty() && !incoming_icon.is_empty() {
                existing.set_str_field("icon", &incoming_icon);
                changed = true;
            }
            if existing.merge_tags(tags)? {
                changed = true;
            }
            let app_id = existing.app_id();
            return Ok(if changed {
                UpsertOutcome::Updated { index, app_id }
            } else {
                UpsertOutcome::Unchanged { index, app_id }
            });
        }

        let mut entry = built;
        entry.key = self.next_entry_key();
        let index = self.entries.len();
        let app_id = entry.app_id();
        self.entries.push(entry);
        Ok(UpsertOutcome::Inserted { index, app_id })
    }

    /// Collapse pre-existing canonical duplicates in place while preserving
    /// the first occurrence's order, non-zero `app_id`, non-empty icon/name,
    /// and union of tags. Returns the number of duplicate entries removed.
    pub fn dedup(&mut self) -> usize {
        let mut kept: Vec<ShortcutVdfEntry> = Vec::with_capacity(self.entries.len());
        let mut removed = 0usize;
        let drained: Vec<ShortcutVdfEntry> = self.entries.drain(..).collect();
        for (pos, entry) in drained.iter().enumerate() {
            let Some(key) = entry.canonical_dedup_key() else {
                kept.push(entry.clone());
                continue;
            };
            let entry_id = entry.app_id();
            let dup_idx = kept.iter().position(|existing| {
                existing.canonical_dedup_key().as_ref() == Some(&key)
                    && (existing.app_id() == entry_id || existing.app_id() == 0 || entry_id == 0)
            });
            if let Some(idx) = dup_idx {
                let id_used_elsewhere = entry_id != 0
                    && (kept
                        .iter()
                        .enumerate()
                        .any(|(i, e)| i != idx && e.app_id() == entry_id)
                        || drained[pos + 1..].iter().any(|e| {
                            e.app_id() == entry_id && e.canonical_dedup_key().as_ref() != Some(&key)
                        }));
                let target = &mut kept[idx];
                if target.app_id() == 0 && entry_id != 0 && !id_used_elsewhere {
                    target.set_app_id(entry_id);
                }
                if target.name().is_empty() {
                    let name = entry.name();
                    if !name.is_empty() {
                        target.set_str_field("AppName", &name);
                    }
                }
                if target.icon().is_empty() {
                    let icon = entry.icon();
                    if !icon.is_empty() {
                        target.set_str_field("icon", &icon);
                    }
                }
                let tags = entry.tags();
                let tag_refs: Vec<&str> = tags.iter().map(String::as_str).collect();
                let _ = target.merge_tags(&tag_refs);
                removed += 1;
            } else {
                kept.push(entry.clone());
            }
        }
        self.entries = kept;
        if removed > 0 {
            self.reindex_sequential();
        }
        removed
    }

    /// Remove all entries matching a non-zero `app_id`. Returns count removed.
    pub fn remove_by_app_id(&mut self, app_id: u32) -> usize {
        if app_id == 0 {
            return 0;
        }
        self.remove_matching(|entry| entry.app_id() == app_id)
    }

    /// Remove all entries matching the canonical [`dedup_key`]. Returns count removed.
    pub fn remove_by_dedup_key(&mut self, exe: &str, start_dir: &str, launch_options: &str) -> usize {
        let key = dedup_key(exe, start_dir, launch_options);
        self.remove_matching(|entry| entry.canonical_dedup_key().as_ref() == Some(&key))
    }

    /// Remove entries whose `AppName` starts with `prefix` (ASCII case-insensitive).
    /// An empty `prefix` is a safe no-op returning 0.
    pub fn remove_by_name_prefix(&mut self, prefix: &str) -> usize {
        if prefix.is_empty() {
            return 0;
        }
        let lower = prefix.to_ascii_lowercase();
        self.remove_matching(|entry| entry.name().to_ascii_lowercase().starts_with(&lower))
    }

    /// Remove synthetic QA shortcuts matching the `agy-test-` isolation prefix
    /// (in `AppName`, executable filename, or tags), leaving all user shortcuts
    /// and their binary VDF bytes completely intact.
    pub fn remove_agy_test_shortcuts(&mut self) -> usize {
        self.remove_matching(|entry| entry.matches_agy_test_prefix("agy-test-"))
    }
}

#[cfg(test)]
mod tests {
    use super::{BinaryKvField, BinaryKvValue, Shortcut, ShortcutVdf, UpsertOutcome, BIN_END_ALT};


    #[test]
    fn same_display_title_keeps_each_launch_profile_on_rename_and_refresh() {
        let row = |app_id, exe: &str, args: &str, icon: &str| Shortcut {
            name: "Twin.exe".into(),
            exe: exe.into(),
            start_dir: "/fixture/games".into(),
            launch_options: args.into(),
            icon: icon.into(),
            app_id,
            ..Shortcut::default()
        };
        let a = row(0x8000_0101, "/fixture/shared", "--profile alpha", "/fixture/a.png");
        let b = row(0x8000_0102, "/fixture/shared", "--profile beta", "/fixture/b.png");
        let c = row(0x8000_0103, "/fixture/other", "--profile alpha", "/fixture/c.png");

        let mut doc = ShortcutVdf::empty();
        for (index, (entry, tag)) in [(&a, "Alpha"), (&b, "Beta"), (&c, "Other")].into_iter().enumerate() {
            assert_eq!(doc.upsert(entry, &[tag]), Ok(UpsertOutcome::Inserted {
                index,
                app_id: entry.app_id,
            }));
        }
        let initial_bytes = doc.to_bytes();
        let initial_rows = super::parse(&initial_bytes);
        assert_eq!(initial_rows, [a.clone(), b.clone(), c.clone()]);
        assert!(initial_rows.iter().all(|entry| entry.display_name() == "Twin"));
        assert!(!initial_rows[0].same_import(&initial_rows[1]));
        assert!(!initial_rows[0].same_import(&initial_rows[2]));

        // Simulate an external writer changing only AppName, then reversing
        // the VDF row order. Neither index nor the old display title is identity.
        let mut edited = ShortcutVdf::parse_bytes(&initial_bytes).unwrap();
        edited.entries[0].set_str_field("AppName", "Renamed Twin");
        edited.entries.reverse();
        edited.reindex_sequential();
        let refresh_bytes = edited.to_bytes();
        let renamed = Shortcut { name: "Renamed Twin".into(), ..a.clone() };
        let expected = [c.clone(), b.clone(), renamed.clone()];
        let first_refresh = super::parse(&refresh_bytes);
        assert_eq!(first_refresh, expected);
        assert_eq!(super::parse(&refresh_bytes), first_refresh);
        assert_eq!(a.dedup_key(), first_refresh[2].dedup_key());
        assert!(!a.same_import(&first_refresh[2]), "an old selection must be revalidated");
        assert!(b.same_import(&first_refresh[1]));
        assert!(c.same_import(&first_refresh[0]));

        // An idempotent re-add with the stale title must not rename the edited
        // row back, overwrite either neighbor, or add a fourth row.
        let mut refreshed = ShortcutVdf::parse_bytes(&refresh_bytes).unwrap();
        assert_eq!(refreshed.to_shortcuts(), expected);
        assert_eq!(refreshed.upsert(&a, &["Alpha"]), Ok(UpsertOutcome::Unchanged {
            index: 2,
            app_id: a.app_id,
        }));
        assert_eq!(refreshed.upsert(&b, &["Beta"]), Ok(UpsertOutcome::Unchanged {
            index: 1,
            app_id: b.app_id,
        }));
        assert_eq!(refreshed.dedup(), 0);
        assert_eq!(refreshed.to_bytes(), refresh_bytes);
        assert_eq!(refreshed.entries()[0].tags(), ["Other"]);
        assert_eq!(refreshed.entries()[1].tags(), ["Beta"]);
        assert_eq!(refreshed.entries()[2].tags(), ["Alpha"]);
    }

    #[test]
    fn shortcut_sparse_group_add_uses_unoccupied_keys_in_binary_roundtrip() {
        let mut doc = ShortcutVdf::empty();
        let kiosk = sample_chinese_shortcut();
        doc.upsert(&kiosk, &["我的分组", "模拟器"]).unwrap();
        let e = &mut doc.entries[0];
        let unknown = BinaryKvField {
            key: b"FutureMetadata".to_vec(),
            value: BinaryKvValue::Uint64(0xf1e2_d3c4_b5a6_9788),
        };
        e.fields.push(unknown.clone());
        let tags = e.find_field_mut("tags").unwrap();
        let BinaryKvValue::Object { fields, end_tag } = &mut tags.value else { panic!("missing group object") };
        fields[1].key = b"4".to_vec();
        fields.insert(1, BinaryKvField {
            key: b"3".to_vec(),
            value: BinaryKvValue::Int32(-911),
        });
        *end_tag = BIN_END_ALT;
        let original_tag_fields = fields.clone();
        let baseline = doc.to_bytes();
        let mut doc = ShortcutVdf::parse_bytes(&baseline).unwrap();
        assert_eq!(doc.to_bytes(), baseline);
        let prior = doc.entries()[0].to_shortcut().unwrap();
        let raw_exe = doc.entries()[0].raw_exe();

        assert!(matches!(doc.upsert(&kiosk, &["中文 \"主机\"", "双人 游戏", "模拟器", "双人 游戏"]).unwrap(), UpsertOutcome::Updated { index: 0, .. }));
        let encoded = doc.to_bytes();
        let mut doc = ShortcutVdf::parse_bytes(&encoded).unwrap();
        assert_eq!(doc.to_bytes(), encoded);
        let row = &doc.entries()[0];
        assert_eq!(row.to_shortcut(), Some(prior));
        assert_eq!(row.raw_exe(), raw_exe);
        assert_eq!(row.find_field("FutureMetadata"), Some(&unknown));
        assert_eq!(row.tags(), ["我的分组", "模拟器", "中文 \"主机\"", "双人 游戏"]);
        let BinaryKvValue::Object { fields, end_tag } = &row.find_field("tags").unwrap().value else { panic!("missing group object") };
        assert_eq!(*end_tag, BIN_END_ALT);
        assert_eq!(&fields[..3], &original_tag_fields);
        assert_eq!(fields.iter().map(|f| f.key.as_slice()).collect::<Vec<_>>(), [b"0", b"3", b"4", b"5", b"6"]);
        // Use the actual KeyValues keyed reader: a duplicate numeric key would
        // make the incoming group inaccessible through its assigned number.
        let root = vdf::binary::parse(&encoded).unwrap();
        let groups = root.path(&["shortcuts", "0", "tags"]).unwrap();
        assert_eq!(groups.str("3"), Some("-911"));
        assert_eq!(groups.str("4"), Some("模拟器"));
        assert_eq!(groups.str("5"), Some("中文 \"主机\""));
        assert_eq!(groups.str("6"), Some("双人 游戏"));
        assert!(matches!(doc.upsert(&kiosk, &["中文 \"主机\"", "双人 游戏"]).unwrap(), UpsertOutcome::Unchanged { index: 0, .. }));
        assert_eq!(doc.to_bytes(), encoded);
    }

    #[test]
    fn shortcut_dense_group_preserves_title_launch_fields_and_rejects_invalid_group() {
        let mut doc = ShortcutVdf::empty();
        let kiosk = sample_chinese_shortcut();
        doc.upsert(&kiosk, &["常用"]).unwrap();
        doc.upsert(&kiosk, &["动作 游戏", " \"收藏\" "]).unwrap();
        let encoded = doc.to_bytes();
        assert!(doc.upsert(&kiosk, &["未保存", "停\0止"]).is_err());
        assert_eq!(doc.to_bytes(), encoded);
        let reparsed = ShortcutVdf::parse_bytes(&encoded).unwrap();
        assert_eq!(reparsed.to_bytes(), encoded);
        assert_eq!(super::parse(&encoded), [kiosk]);
        let root = vdf::binary::parse(&encoded).unwrap();
        let groups = root.path(&["shortcuts", "0", "tags"]).unwrap();
        assert_eq!(groups.str("0"), Some("常用"));
        assert_eq!(groups.str("1"), Some("动作 游戏"));
        assert_eq!(groups.str("2"), Some("\"收藏\""));
    }


    #[test]
    fn shortcut_group_update_persists_in_isolated_vdf_without_touching_launch_data() {
        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("aurora-m46r-shortcut-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("shortcuts.vdf");
        let result = std::panic::catch_unwind(|| {
            let mut doc = ShortcutVdf::empty();
            let kiosk = sample_chinese_shortcut();
            doc.upsert(&kiosk, &["原分组", "模拟器"]).unwrap();
            let row = &mut doc.entries[0];
            let BinaryKvValue::Object { fields, .. } = &mut row.find_field_mut("tags").unwrap().value else {
                panic!("missing group object");
            };
            fields[1].key = b"2".to_vec();
            let original_exe = row.raw_exe();
            doc.save_file(&path).unwrap();
            let baseline = std::fs::read(&path).unwrap();

            let mut reloaded = ShortcutVdf::load_file(&path).unwrap();
            assert_eq!(reloaded.to_bytes(), baseline);
            assert!(reloaded.upsert(&kiosk, &["未提交", "坏\0分组"]).is_err());
            assert_eq!(reloaded.to_bytes(), baseline);
            assert_eq!(std::fs::read(&path).unwrap(), baseline);
            reloaded.upsert(&kiosk, &["周末 \"双人\""]).unwrap();
            reloaded.save_file(&path).unwrap();
            let written = std::fs::read(&path).unwrap();
            assert_eq!(ShortcutVdf::load_file(&path).unwrap(), reloaded);
            assert_eq!(reloaded.entries()[0].raw_exe(), original_exe);
            assert_eq!(super::parse(&written), [kiosk]);
            let root = vdf::binary::parse(&written).unwrap();
            let groups = root.path(&["shortcuts", "0", "tags"]).unwrap();
            assert_eq!(groups.str("2"), Some("模拟器"));
            assert_eq!(groups.str("3"), Some("周末 \"双人\""));
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        });
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
        if let Err(err) = result { std::panic::resume_unwind(err); }
    }

    fn sample_chinese_shortcut() -> Shortcut {
        Shortcut {
            app_id: 0x8000_4601,
            name: "模拟器 \"中文 游戏\"".into(),
            exe: "/opt/测试 游戏/Emulator Player.AppImage".into(),
            start_dir: "/opt/测试 游戏".into(),
            launch_options: r#"--title "双人 游戏" --profile '第一 档'"#.into(),
            icon: "/opt/测试 游戏/游戏 图标.png".into(),
            hidden: false,
        }
    }
    #[test]
    fn validated_desktop_profile_keys_preserve_argument_boundaries_and_plugin() {
        use super::plugin_fields::{desktop_profile_key as key, validate_launch_options};
        let args = r#"--title "中文 游戏""#;
        assert_eq!(validate_launch_options(args).as_deref(), Some(args));
        let row = key("Armada Store", "sample.desktop", args);
        assert_eq!(row, key("Armada Store", "/test/.local/share/applications/sample.desktop", args));
        assert_ne!(row, key("Armada Store", "sample.desktop", "--title 中文 游戏"));
        assert_ne!(key("Armada Store", "sample.desktop", "--title"), key("Armada Store", "sample.desktop", r#"--title """#));
        assert_ne!(row, key("Armada Store", "other.desktop", args));
        assert_ne!(row, key("Armada Emulation", "sample.desktop", args));
        assert!(key("Armada Store", "", args).is_none());
    }
    /// A `shortcuts.vdf` the way Steam writes it.
    fn sample() -> Vec<u8> {
        let mut v = Vec::new();
        let obj = |v: &mut Vec<u8>, k: &str| {
            v.push(0x00);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
        };
        let s = |v: &mut Vec<u8>, k: &str, val: &str| {
            v.push(0x01);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
            v.extend_from_slice(val.as_bytes());
            v.push(0);
        };
        let i = |v: &mut Vec<u8>, k: &str, val: i32| {
            v.push(0x02);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
            v.extend_from_slice(&val.to_le_bytes());
        };
        obj(&mut v, "shortcuts");
        obj(&mut v, "0");
        i(&mut v, "appid", -1_234_567_890);
        s(&mut v, "AppName", "Heroic Game");
        s(&mut v, "Exe", "\"/opt/heroic/game.exe\"");
        s(&mut v, "StartDir", "\"/opt/heroic/\"");
        s(&mut v, "icon", "");
        s(&mut v, "LaunchOptions", "-windowed");
        i(&mut v, "IsHidden", 0);
        obj(&mut v, "tags");
        v.push(0x08);
        v.push(0x08);
        obj(&mut v, "1");
        s(&mut v, "appname", "Old Style");
        s(&mut v, "exe", "\"C:\\Games\\old.exe\"");
        i(&mut v, "IsHidden", 1);
        v.push(0x08);
        obj(&mut v, "2");
        s(&mut v, "AppName", "No program");
        v.push(0x08);
        v.push(0x08);
        v.push(0x08);
        v
    }

    #[test]
    fn reads_steams_shortcuts() {
        let list = super::parse(&sample());
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "Heroic Game");
        assert_eq!(list[0].exe, "/opt/heroic/game.exe");
        assert_eq!(list[0].start_dir, "/opt/heroic/");
        assert_eq!(list[0].launch_options, "-windowed");
        assert_eq!(list[0].app_id, (-1_234_567_890i32) as u32);
        assert!(!list[0].hidden);
        assert_eq!(list[1].name, "Old Style");
        assert_eq!(list[1].exe, "C:\\Games\\old.exe");
        assert!(list[1].hidden);
    }

    #[cfg(unix)]
    #[test]
    fn unix_cover_uri_keeps_literal_backslashes_as_filename_bytes() {
        assert_eq!(super::path_to_file_url(std::path::Path::new(r"/covers/a\b.png")),
                   "file:///covers/a%5Cb.png");
    }

    /// This PC's real Steam list: `cargo test -p local real_shortcuts -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn real_shortcuts() {
        let root = crate::find_steam_root().expect("Steam installed");
        let list = super::load(&root, None);
        println!("{} non-Steam games in Steam", list.len());
        for s in &list {
            assert!(!s.exe.is_empty() && !s.exe.starts_with('"'), "{s:?}");
        }
    }

    #[test]
    fn display_names_drop_program_extensions() {
        let s = |name: &str, exe: &str| super::Shortcut { name: name.into(), exe: exe.into(), ..Default::default() };
        assert_eq!(s("KSP_x64.exe", "/g/KSP_x64.exe").display_name(), "KSP_x64");
        assert_eq!(s("Heroic Game", "/g/x").display_name(), "Heroic Game");
        assert_eq!(s("", "/g/Run.sh").display_name(), "Run");
        assert_eq!(s("v1.2", "/g/x").display_name(), "v1.2");
    }

    #[test]
    fn malformed_ids_do_not_alias_another_profile() {
        for (id, expected) in [("-1", u32::MAX), ("4294967295", u32::MAX), ("4294967338", 0), ("-4294967254", 0)] {
            let mut data = b"\x00shortcuts\x00\x000\x00\x01Exe\x00/game\x00\x01appid\x00".to_vec();
            data.extend_from_slice(id.as_bytes());
            data.extend([0, 8, 8, 8]);
            assert_eq!(super::parse(&data)[0].app_id, expected);
        }
    }

    #[test]
    fn reload_keeps_same_named_user_other_plugin_and_unattributed_rows() {
        use super::{refresh_plugin_metadata, retain_after_plugin_removal, ShortcutOrigin::*};
        let plugin = |name: &str| Plugin { source_plugin: name.into(), desktop_entry: "same.desktop".into() };
        let mut rows = vec![("same", UserCreated), ("same", Unattributed), ("same", plugin("Store"))];
        let original = rows.clone();
        for _ in 0..2 {
            refresh_plugin_metadata(&mut rows, "Emulation", [
                ("same", plugin("Emulation")), ("wrong owner", plugin("Store")), ("missing", Unattributed),
            ]);
            assert_eq!(rows.len(), 4);
        }
        assert_eq!(retain_after_plugin_removal(&mut rows, "Emulation", |(_, origin)| origin.clone()), 1);
        assert_eq!(rows, original);
    }

    #[test]
    fn w27_checked_parse_retains_valid_empty_and_distinguishes_malformed() {
        assert!(super::parse_raw_checked(b"\x00shortcuts\x00\x08\x08").unwrap().is_empty());
        assert!(super::parse_raw_checked(b"\x00shortcuts\x00\x01").is_none());
        assert_eq!(super::normalize_shortcuts(super::parse_raw_checked(&sample()).unwrap()),
            super::parse(&sample()));
    }

    #[test]
    fn broken_files_give_nothing() {
        assert!(super::parse(b"\x00shortcuts\x00\x01").is_empty());
        assert!(super::parse(b"").is_empty());
        // A valid prefix must not allow an oversized buffer to be imported.
        let mut oversized = sample();
        oversized.resize(super::MAX_SHORTCUT_VDF_BYTES as usize + 1, 0);
        assert!(super::parse(&oversized).is_empty());
    }

    #[test]
    fn finds_app_id_for_exe() {
        let root = std::env::temp_dir().join(format!("sir-shortcuts-appid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg = root.join("userdata").join("99").join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(cfg.join("shortcuts.vdf"), sample()).unwrap();

        let expected = (-1_234_567_890i32) as u32;
        assert_eq!(super::app_id_for_exe(&root, Some(99), std::path::Path::new("/opt/heroic/game.exe")), Some(expected));
        assert_eq!(super::app_id_for_exe(&root, None, std::path::Path::new("/opt/heroic/game.exe")), Some(expected));
        // Second entry has no appid (0), so it returns None.
        assert_eq!(super::app_id_for_exe(&root, Some(99), std::path::Path::new("C:\\Games\\old.exe")), None);
        assert_eq!(super::app_id_for_exe(&root, Some(99), std::path::Path::new("/missing.exe")), None);
        // Imports leave the synthetic input byte-for-byte unchanged.
        assert_eq!(std::fs::read(cfg.join("shortcuts.vdf")).unwrap(), sample());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn manual_shortcut_identity_quotes_unicode_duplicates_and_owner_scoping() {
        let mut v = Vec::new();
        let obj = |v: &mut Vec<u8>, k: &str| {
            v.push(0x00);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
        };
        let s = |v: &mut Vec<u8>, k: &str, val: &str| {
            v.push(0x01);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
            v.extend_from_slice(val.as_bytes());
            v.push(0);
        };
        let i = |v: &mut Vec<u8>, k: &str, val: i32| {
            v.push(0x02);
            v.extend_from_slice(k.as_bytes());
            v.push(0);
            v.extend_from_slice(&val.to_le_bytes());
        };

        obj(&mut v, "shortcuts");
        // 0: Standalone Chinese exe with spaces, quoted + inline arg + percent sign in LaunchOptions.
        obj(&mut v, "0");
        i(&mut v, "appid", 1001);
        s(&mut v, "AppName", "");
        s(&mut v, "Exe", "\"/games/我的游戏/黑神话 悟空.exe\" --profile \"中文\"");
        s(&mut v, "StartDir", "\"/games/我的游戏/\"");
        s(&mut v, "LaunchOptions", "PROTON_LOG=1 %command%");
        v.push(0x08);
        // 1: Exact duplicate of 0 (trailing slash difference only) -> collapsed, preserves id 1001.
        obj(&mut v, "1");
        i(&mut v, "appid", 1001);
        s(&mut v, "Exe", "\"/games/我的游戏/黑神话 悟空.exe\" --profile \"中文\"");
        s(&mut v, "StartDir", "\"/games/我的游戏\"");
        s(&mut v, "LaunchOptions", "PROTON_LOG=1 %command%");
        v.push(0x08);
        // 2 & 3: Distinct standalone Chinese games sharing duplicate appid 2002 -> both kept, ids cleared to 0.
        obj(&mut v, "2");
        i(&mut v, "appid", 2002);
        s(&mut v, "AppName", "仙剑奇侠传");
        s(&mut v, "Exe", "/games/中文目录/仙剑 奇侠传.sh");
        v.push(0x08);
        obj(&mut v, "3");
        i(&mut v, "appid", 2002);
        s(&mut v, "AppName", "");
        s(&mut v, "Exe", "\"C:\\游戏\\轩辕剑.exe\"");
        v.push(0x08);
        // 4 & 5: Shared launcher with two distinct profiles and distinct appids -> both kept, exe lookup ambiguous.
        obj(&mut v, "4");
        i(&mut v, "appid", 3001);
        s(&mut v, "AppName", "Profile A");
        s(&mut v, "Exe", "\"/usr/bin/flatpak\" run com.example.A");
        v.push(0x08);
        obj(&mut v, "5");
        i(&mut v, "appid", 3002);
        s(&mut v, "AppName", "Profile B");
        s(&mut v, "Exe", "\"/usr/bin/flatpak\" run com.example.B");
        v.push(0x08);
        v.push(0x08);
        v.push(0x08);

        let list = super::parse(&v);
        assert_eq!(list.len(), 5);
        assert_eq!(list[0].exe, "/games/我的游戏/黑神话 悟空.exe");
        assert_eq!(list[0].launch_options, "PROTON_LOG=1 %command% --profile \"中文\"");
        assert_eq!(list[0].display_name(), "黑神话 悟空");
        assert_eq!(list[0].app_id, 1001);

        assert_eq!(list[1].name, "仙剑奇侠传");
        assert_eq!(list[1].exe, "/games/中文目录/仙剑 奇侠传.sh");
        assert_eq!(list[1].app_id, 0);
        assert_eq!(list[2].exe, "C:\\游戏\\轩辕剑.exe");
        assert_eq!(list[2].display_name(), "轩辕剑");
        assert_eq!(list[2].app_id, 0);

        assert_eq!(list[3].exe, "/usr/bin/flatpak");
        assert_eq!(list[3].launch_options, "run com.example.A");
        assert_eq!(list[3].app_id, 3001);
        assert_eq!(list[4].app_id, 3002);

        // Unique standalone Chinese exe resolves cleanly; colliding or shared-launcher exes return None.
        assert_eq!(super::unique_app_id_for_exe(&list, std::path::Path::new("/games/我的游戏/黑神话 悟空.exe")), Some(1001));
        assert_eq!(super::unique_app_id_for_exe(&list, std::path::Path::new("/games/中文目录/仙剑 奇侠传.sh")), None);
        assert_eq!(super::unique_app_id_for_exe(&list, std::path::Path::new("/usr/bin/flatpak")), None);

        // Owner scoping (pure in-memory): missing explicit account never falls back to another account; id 0 rejected.
        let ud = std::path::Path::new("/steam/userdata");
        let f99 = ud.join("99").join("config").join("shortcuts.vdf");
        let f42 = ud.join("42").join("config").join("shortcuts.vdf");
        let dirs = |_: &std::path::Path| vec![ud.join("0"), ud.join("99.bak"), ud.join("99"), ud.join("42")];
        assert_eq!(super::select_files(ud, Some(42), |p| p == f99, dirs), Vec::<std::path::PathBuf>::new());
        assert_eq!(super::select_files(ud, Some(0), |p| p == f99, dirs), Vec::<std::path::PathBuf>::new());
        assert_eq!(super::select_files(ud, Some(99), |p| p == f99, dirs), vec![f99.clone()]);
        assert_eq!(super::select_files(ud, None, |p| p == f99 || p == f42, dirs), vec![f42, f99]);
    }

    #[test]
    fn merge_inline_arguments_matches_wrapper_words_and_preserves_explicit_language() {
        let inline = r#"run "app name""#;
        for marker in ["%command%", "%COMMAND%", "'%Command%'", "\"%command%\""] {
            let options = format!("env X=1 {marker} --lang=\"zh-CN\" --scale=100%");
            let expected = format!("env X=1 {marker} {inline} --lang=\"zh-CN\" --scale=100%");
            assert_eq!(super::merge_launch_options(inline, &options), Some(expected));
        }
        for literal in [r#"--hint="%command%" --fmt=100%"#, "'a %command% b' %%command%% %command%2"] {
            assert_eq!(super::merge_launch_options(inline, literal), Some(format!("{inline} {literal}")));
        }
        assert!(super::merge_launch_options("--flag %COMMAND%", "--lang=de").is_none());
        assert!(super::split_exe("\"/games/not closed").is_none());
        assert!(super::split_exe("\"/games/run\"suffix").is_none());
    }

    #[test]
    fn w31_path_delimiters_and_malformed_plain_options() {
        assert_eq!(super::split_exe(r#"'D:\游戏 库\A "B".exe' --slot '一 二'"#),
                   Some((r#"D:\游戏 库\A "B".exe"#, "--slot '一 二'")));
        assert_eq!(super::unquote(r#"'/mnt/资料 "A"'"#), r#"/mnt/资料 "A""#);
        assert_ne!(super::dedup_key("/x/end\"", "", ""), super::dedup_key("/x/end", "", ""));
        assert!(super::merge_launch_options("", "--slot 'unfinished").is_none());
        assert_eq!(super::merge_launch_options("", "--slot ''").as_deref(), Some("--slot ''"));
    }

    #[test]
    fn cleared_shortcut_ids_do_not_duplicate_an_existing_profile() {
        let row = |app_id, args: &str, hidden| super::Shortcut {
            name: "Demo".into(), exe: "/mock/launcher".into(), start_dir: "/mock/games".into(),
            launch_options: args.into(), app_id, hidden, ..Default::default()
        };
        for mut entries in [
            vec![row(44, "one", false), row(44, "two", false), row(0, "one", true)],
            vec![row(0, "one", true), row(44, "two", false), row(44, "one", false)],
        ] {
            entries.push(row(55, "one", false));
            let rows = super::normalize_shortcuts(entries);
            assert_eq!(rows.len(), 3);
            assert!(rows.iter().any(|s| s.app_id == 55 && !s.hidden));
            assert!(rows.iter().any(|s| s.app_id == 0 && s.launch_options == "one" && s.hidden));
            assert!(rows.iter().any(|s| s.app_id == 0 && s.launch_options == "two" && !s.hidden));
            assert_eq!(super::normalize_shortcuts(rows.clone()), rows);
        }
    }

    #[test]
    fn duplicate_metadata_never_grants_visibility_or_infers_an_id() {
        let missing = super::Shortcut { exe: "/bin/game".into(), hidden: true, ..Default::default() };
        let known = super::Shortcut { app_id: 123, name: "Game".into(), hidden: false, ..missing.clone() };
        let hidden = super::Shortcut { hidden: true, ..known.clone() };
        for input in [
            vec![missing.clone(), known.clone(), hidden.clone()],
            vec![hidden, known, missing],
        ] {
            let list = super::normalize_shortcuts(input);
            assert_eq!(list.len(), 2);
            assert!(list.iter().all(|s| s.hidden));
            assert_eq!(super::unique_app_id_for_exe(&list, std::path::Path::new("/bin/game")), None);
        }
        assert_ne!(super::norm_dir("/games/path\\"), super::norm_dir("/games/path"));
        assert_ne!(super::norm_dir("C:/"), super::norm_dir("C:"));
    }

    #[test]
    fn chinese_spaces_and_nested_quotes_preserve_exe_cwd_args_and_cover_without_mutating_vdf() {
        use sha2::{Digest, Sha256};

        let encode = |entries: &[(&str, &str, &str, &str, &str, i32)]| -> Vec<u8> {
            let mut v = Vec::new();
            let obj = |v: &mut Vec<u8>, k: &str| {
                v.push(0x00);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
            };
            let s = |v: &mut Vec<u8>, k: &str, val: &str| {
                v.push(0x01);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
                v.extend_from_slice(val.as_bytes());
                v.push(0);
            };
            let i = |v: &mut Vec<u8>, k: &str, val: i32| {
                v.push(0x02);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
                v.extend_from_slice(&val.to_le_bytes());
            };
            obj(&mut v, "shortcuts");
            for (idx, &(name, exe, start_dir, opts, icon, app_id)) in entries.iter().enumerate() {
                obj(&mut v, &idx.to_string());
                i(&mut v, "appid", app_id);
                s(&mut v, "AppName", name);
                s(&mut v, "Exe", exe);
                s(&mut v, "StartDir", start_dir);
                s(&mut v, "LaunchOptions", opts);
                s(&mut v, "icon", icon);
                i(&mut v, "IsHidden", 0);
                v.push(0x08);
            }
            v.push(0x08);
            v.push(0x08);
            v
        };

        // Unclosed quote after %command% must be rejected fail-closed.
        assert!(super::merge_launch_options("--inline", r#"ENV=1 %command% --title "unclosed"#).is_none());

        let bytes_a = encode(&[(
            "空之轨迹 'FC'",
            r#""/games/我的 游戏/花生 'SP'/启动器.sh" --chapter "空之轨迹 '第一章'""#,
            r#""/games/我的 游戏/花生 'SP'/工作 目录""#,
            r#"LANG="zh_CN.UTF-8" %command% --save '存档 1'"#,
            r#""/covers/我的 游戏/花生 '封面'.png""#,
            5001,
        )]);
        let bytes_b = encode(&[(
            "B 账号游戏",
            r#""/games/b/run.sh""#,
            r#""/games/b""#,
            "--b-flag",
            r#""/covers/b.png""#,
            6002,
        )]);

        let root = std::env::temp_dir().join(format!("aurora-shortcuts-l05-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let vdf_a = root.join("userdata").join("101").join("config").join("shortcuts.vdf");
        let vdf_b = root.join("userdata").join("202").join("config").join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_a.parent().unwrap()).unwrap();
        std::fs::create_dir_all(vdf_b.parent().unwrap()).unwrap();
        std::fs::write(&vdf_a, &bytes_a).unwrap();
        std::fs::write(&vdf_b, &bytes_b).unwrap();
        let hash_a = Sha256::digest(&bytes_a).to_vec();
        let hash_b = Sha256::digest(&bytes_b).to_vec();

        let list_a = super::load(&root, Some(101));
        assert_eq!(list_a.len(), 1);
        assert_eq!(list_a[0].name, "空之轨迹 'FC'");
        assert_eq!(list_a[0].exe, "/games/我的 游戏/花生 'SP'/启动器.sh");
        assert_eq!(list_a[0].start_dir, "/games/我的 游戏/花生 'SP'/工作 目录");
        assert_eq!(
            list_a[0].launch_options,
            r#"LANG="zh_CN.UTF-8" %command% --chapter "空之轨迹 '第一章'" --save '存档 1'"#
        );
        assert_eq!(list_a[0].icon, "/covers/我的 游戏/花生 '封面'.png");
        assert_eq!(list_a[0].app_id, 5001);
        assert_eq!(
            super::app_id_for_exe(&root, Some(101), std::path::Path::new("/games/我的 游戏/花生 'SP'/启动器.sh")),
            Some(5001)
        );
        assert_eq!(
            super::app_id_for_exe(&root, Some(202), std::path::Path::new("/games/我的 游戏/花生 'SP'/启动器.sh")),
            None
        );

        let list_b = super::load(&root, Some(202));
        assert_eq!(list_b.len(), 1);
        assert_eq!(list_b[0].name, "B 账号游戏");
        assert!(super::load(&root, Some(0)).is_empty());

        // Steam's original shortcuts.vdf files remain byte-identical and SHA-256 identical.
        let disk_a = std::fs::read(&vdf_a).unwrap();
        let disk_b = std::fs::read(&vdf_b).unwrap();
        assert_eq!(disk_a, bytes_a);
        assert_eq!(disk_b, bytes_b);
        assert_eq!(Sha256::digest(&disk_a).as_slice(), hash_a.as_slice());
        assert_eq!(Sha256::digest(&disk_b).as_slice(), hash_b.as_slice());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dedup_key_distinguishes_same_exe_with_different_args_and_normalizes_whitespace() {
        assert_eq!(
            super::normalize_launch_options("  --profile   alpha\t--fullscreen  "),
            "--profile alpha --fullscreen"
        );
        // Spaces inside quotes are preserved verbatim.
        assert_ne!(
            super::normalize_launch_options(r#"--title "My  Game""#),
            super::normalize_launch_options(r#"--title "My Game""#)
        );

        let a = super::Shortcut {
            name: "Launcher A".into(),
            exe: "/usr/bin/retroarch".into(),
            start_dir: "/games/roms/".into(),
            launch_options: "-L core_a.so  rom1.sfc".into(),
            app_id: 0,
            ..Default::default()
        };
        let a_dup = super::Shortcut {
            name: "Launcher A".into(),
            exe: "/usr/bin/retroarch".into(),
            start_dir: "/games/roms".into(),
            launch_options: "  -L   core_a.so rom1.sfc  ".into(),
            app_id: 0,
            ..Default::default()
        };
        let b = super::Shortcut {
            name: "Launcher B".into(),
            exe: "/usr/bin/retroarch".into(),
            start_dir: "/games/roms".into(),
            launch_options: "-L core_b.so rom2.sfc".into(),
            app_id: 0,
            ..Default::default()
        };

        assert_eq!(a.dedup_key(), a_dup.dedup_key());
        assert_ne!(a.dedup_key(), b.dedup_key());

        let normalized = super::normalize_shortcuts(vec![a, a_dup, b]);
        assert_eq!(normalized.len(), 2);
        assert_eq!(normalized[0].name, "Launcher A");
        assert_eq!(normalized[1].name, "Launcher B");
    }

    #[test]
    fn l05_08_custom_cover_validation_fallback_and_clearing() {
        let dir = std::env::temp_dir().join(format!("aurora-cover-l0508-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let cover = dir.join("自定义 封面 #1.png");
        std::fs::write(&cover, b"\x89PNG\r\n\x1a\n").unwrap();
        let bad_ext = dir.join("notes.txt");
        std::fs::write(&bad_ext, b"hello").unwrap();

        // Empty / whitespace clears the custom cover.
        assert_eq!(super::validate_cover_path("").unwrap(), None);
        assert_eq!(super::validate_cover_path("   ").unwrap(), None);
        assert_eq!(super::resolve_cover_url(None), None);
        assert_eq!(super::resolve_cover_url(Some("")), None);

        // Quoted valid path is normalized and resolves to a file:// URL.
        let quoted = format!("\"{}\"", cover.display());
        assert_eq!(super::validate_cover_path(&quoted).unwrap(), Some(cover.clone()));
        let url = super::resolve_cover_url(Some(&quoted)).expect("valid cover URL");
        assert!(url.starts_with("file:///"), "expected file:/// URL, got {url}");
        assert!(url.contains("%20") && url.contains("%23"), "spaces and # must be percent-encoded: {url}");

        // Rejects relative paths, parent traversal, control chars, unsupported extensions, and directories.
        assert!(super::validate_cover_path("relative/cover.png").is_err());
        assert!(super::validate_cover_path(&format!("{}/../cover.png", dir.display())).is_err());
        assert!(super::validate_cover_path(&format!("{}\0.png", cover.display())).is_err());
        assert!(super::validate_cover_path(&bad_ext.to_string_lossy()).is_err());
        assert!(super::validate_cover_path(&dir.to_string_lossy()).is_err());

        // Missing file fails validation and falls back cleanly to None in resolve_cover_url.
        std::fs::remove_file(&cover).unwrap();
        assert!(super::validate_cover_path(&cover.to_string_lossy()).is_err());
        assert_eq!(super::resolve_cover_url(Some(&cover.to_string_lossy())), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plugin_launch_options_accept_steam_command_in_default_mode_and_preserve_strict_and_safety_guards() {
        use super::plugin_fields::{
            strict_consent_enabled, strict_consent_from_setting, validate_launch_options,
            validate_launch_options_for_mode, validate_launch_options_strict,
        };
        use std::ffi::OsStr;

        // Consent mode parsing matches AURORA_DECKY_STRICT_CONSENT contract.
        assert!(!strict_consent_from_setting(None));
        assert!(!strict_consent_from_setting(Some(OsStr::new("0"))));
        assert!(!strict_consent_from_setting(Some(OsStr::new("false"))));
        assert!(strict_consent_from_setting(Some(OsStr::new("1"))));
        assert!(strict_consent_from_setting(Some(OsStr::new("true"))));

        // Valid Steam-standard %command% forms are accepted in default Steam-parity mode
        // and rejected in strict-consent mode.
        for valid_steam in [
            "PROTON_LOG=1 %command%",
            "%command% --fullscreen",
            r#"wrapper %command% "/path/to/rom""#,
            r#"/usr/libexec/armada/armada-game-launch %command% -L /home/deck/cores/snes.so "/home/deck/roms/Sonic & Knuckles.md""#,
            "%COMMAND%",
            "\"%command%\"",
            "'%Command%'",
            "STEAM_DIR=/home/deck/.local/share/Steam %command% --store steam",
        ] {
            assert_eq!(
                validate_launch_options_for_mode(valid_steam, false).as_deref(),
                Some(valid_steam),
                "expected default mode to accept: {valid_steam:?}"
            );
            assert!(
                validate_launch_options_strict(valid_steam).is_none(),
                "expected strict mode to reject: {valid_steam:?}"
            );
            let env_result = validate_launch_options(valid_steam);
            if strict_consent_enabled() {
                assert!(env_result.is_none(), "expected env-strict reject: {valid_steam:?}");
            } else {
                assert_eq!(env_result.as_deref(), Some(valid_steam));
            }
        }

        // Real safety guards stay active in BOTH default and strict modes.
        for unsafe_opts in [
            // Embedded non-token %command% tricks
            "--opt=%command%",
            "foo%COMMAND%bar",
            "\"pre%command%post\"",
            "/home/deck/%command%",
            "/home/deck/%command%.png",
            "\"a %command% b\"",
            "%%command%%",
            "%command%2",
            // Duplicate standalone %command%
            "%command% %command%",
            "PROTON_LOG=1 %command% --arg %COMMAND%",
            // Steam wrapper recursion
            "steam %command%",
            "/usr/bin/steam %command%",
            "FOO=1 steam.sh %command%",
            "mangohud /usr/bin/steamwebhelper %command%",
            "/usr/bin/steamhost %command%",
            "env STEAM_COMPAT=1 steam-jupiter %command%",
            "steam.exe %command%",
            "\"steam\" %command%",
            // Shell injection, controls, NUL, traversal, unclosed quotes
            "PROTON_LOG=1 %command%; id",
            "PROTON_LOG=1 %command% | cat",
            "$(id) %command%",
            "`id` %command%",
            "FOO=1\\n %command%",
            "FOO=1\0%command%",
            "FOO=1\n%command%",
            "FOO=1\u{202e}%command%",
            "../wrapper %command%",
            "wrapper %command% --rom ../../etc/passwd",
            "wrapper %command% \"unclosed",
        ] {
            assert!(
                validate_launch_options_for_mode(unsafe_opts, false).is_none(),
                "expected default mode to reject unsafe launch options: {unsafe_opts:?}"
            );
            assert!(
                validate_launch_options_strict(unsafe_opts).is_none(),
                "expected strict mode to reject unsafe launch options: {unsafe_opts:?}"
            );
        }
    }

    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
    #[test]
    fn plugin_shortcut_store_reloads_steam_command_in_default_mode_and_rejects_in_strict_mode() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!(
            "aurora-plugin-shortcuts-cmd-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("decky-shortcuts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let owner = 42u64;
        let tag = super::plugin_shortcut_owner_tag(owner);
        let launch_options = r#"wrapper %command% "/home/deck/roms/Super Mario.sfc""#;
        let payload = serde_json::json!({
            "format": 1,
            "owner_tag": tag,
            "records": [{
                "appid": 0x8000_0042u32,
                "plugin": "Armada Emulation",
                "source_plugin": "Armada Emulation",
                "name": "Super Mario World",
                "exe": "/usr/bin/flatpak",
                "start_dir": "/home/deck/Emulation",
                "launch_options": launch_options,
                "icon": "",
                "desktop_entry": ""
            }]
        });
        let file = dir.join(format!("{tag}.json"));
        std::fs::write(&file, serde_json::to_vec(&payload).unwrap()).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();

        let loaded = super::try_load_plugin_shortcuts_for_mode(&root, owner, Some(&root), false).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].0.launch_options, launch_options);
        assert_eq!(loaded[0].0.app_id, 0x8000_0042u32);
        assert!(loaded[0].1.owned_by("Armada Emulation"));

        // Strict-consent mode continues to fail closed on %command%.
        assert!(super::try_load_plugin_shortcuts_for_mode(&root, owner, Some(&root), true).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn wine_cellar_emulation_store_command_shortcuts_roundtrip_losslessly_across_binary_vdf_and_plugin_validator() {
        use sha2::{Digest, Sha256};
        use super::plugin_fields::{validate_launch_options_for_mode, validate_launch_options_strict};

        fn encode_binary_shortcuts(rows: &[(&str, &str, &str, &str, &str, i32, &[&str])]) -> Vec<u8> {
            let mut v = Vec::new();
            let obj = |v: &mut Vec<u8>, k: &str| {
                v.push(0x00);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
            };
            let s = |v: &mut Vec<u8>, k: &str, val: &str| {
                v.push(0x01);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
                v.extend_from_slice(val.as_bytes());
                v.push(0);
            };
            let i = |v: &mut Vec<u8>, k: &str, val: i32| {
                v.push(0x02);
                v.extend_from_slice(k.as_bytes());
                v.push(0);
                v.extend_from_slice(&val.to_le_bytes());
            };
            obj(&mut v, "shortcuts");
            for (idx, &(name, exe, start_dir, opts, icon, app_id, tags)) in rows.iter().enumerate() {
                obj(&mut v, &idx.to_string());
                i(&mut v, "appid", app_id);
                s(&mut v, "AppName", name);
                s(&mut v, "Exe", exe);
                s(&mut v, "StartDir", start_dir);
                s(&mut v, "icon", icon);
                s(&mut v, "ShortcutPath", "");
                s(&mut v, "LaunchOptions", opts);
                i(&mut v, "IsHidden", 0);
                i(&mut v, "AllowDesktopConfig", 1);
                i(&mut v, "AllowOverlay", 1);
                i(&mut v, "OpenVR", 0);
                i(&mut v, "LastPlayTime", 1_700_000_000);
                obj(&mut v, "tags");
                for (ti, tag) in tags.iter().enumerate() {
                    s(&mut v, &ti.to_string(), tag);
                }
                v.push(0x08); // end tags
                v.push(0x08); // end entry
            }
            v.push(0x08); // end shortcuts
            v.push(0x08); // end root
            v
        }

        let wine_opts = r#"WINEPREFIX="/home/armada/.local/share/wine-cellar/prefixes/Trails in the Sky (FC)" WINEDLLOVERRIDES="dinput8=n,b;dbghelp=n,b" DXVK_HUD=fps /usr/libexec/armada/armada-game-launch %command% --lang="zh-CN" --save '/home/armada/Saves/Slot 1 [Main].sav'"#;
        let emu_inline = r#"run org.libretro.RetroArch -L "/home/armada/cores/bsnes_libretro.so" "/home/armada/Emulation/roms/snes/Super Mario World (USA) & Yoshi's Island [Rev 1].sfc""#;
        let emu_opts = r#"ENABLE_GAMESCOPE_WSI=1 MANGOHUD=1 /usr/libexec/armada/armada-game-launch %command% --fullscreen"#;
        let emu_expected = format!(
            r#"ENABLE_GAMESCOPE_WSI=1 MANGOHUD=1 /usr/libexec/armada/armada-game-launch %command% {emu_inline} --fullscreen"#
        );
        let store_opts = r#"PROTON_LOG=1 SDL_GAMECONTROLLER_USE_BUTTON_LABELS=0 "/home/armada/My Wrappers/store-launch.sh" --store "GOG & Epic" %COMMAND% --profile '玩家 1 (手柄)' --game-dir "/home/armada/Games/Baldur's Gate 3""#;

        let initial_rows = [
            (
                "Trails in the Sky (Wine Cellar)",
                r#""/home/armada/Wine Cellar/Launcher (ARM64).sh""#,
                r#""/home/armada/Wine Cellar/""#,
                wine_opts,
                r#""/home/armada/icons/trails.png""#,
                -2_147_483_582i32, // 0x8000_0042
                &["Wine Cellar", "JRPG"][..],
            ),
            (
                "Super Mario World (SNES)",
                &format!(r#""/usr/bin/flatpak" {emu_inline}"#),
                r#""/home/armada/Emulation""#,
                emu_opts,
                r#""/home/armada/icons/smw.png""#,
                -2_147_483_581i32, // 0x8000_0043
                &["Armada Emulation", "SNES"][..],
            ),
            (
                "Baldur's Gate 3 (Store)",
                r#""/home/armada/Games/Baldur's Gate 3/start.sh""#,
                r#""/home/armada/Games/Baldur's Gate 3""#,
                store_opts,
                r#""/home/armada/icons/bg3.webp""#,
                -1_234_567_890i32, // 0xB669_FD2E
                &["Armada Store", "GOG"][..],
            ),
        ];

        let raw_bytes = encode_binary_shortcuts(&initial_rows);
        let expected_sha = Sha256::digest(&raw_bytes).to_vec();

        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("aurora-shortcuts-w90-rt-{}-{nonce}", std::process::id()));
        let vdf_path = root.join("userdata").join("42").join("config").join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_path.parent().unwrap()).unwrap();
        std::fs::write(&vdf_path, &raw_bytes).unwrap();

        let loaded = super::load(&root, Some(42));
        assert_eq!(loaded.len(), 3);

        assert_eq!(loaded[0].exe, "/home/armada/Wine Cellar/Launcher (ARM64).sh");
        assert_eq!(loaded[0].start_dir, "/home/armada/Wine Cellar/");
        assert_eq!(loaded[0].launch_options, wine_opts);
        assert_eq!(loaded[0].app_id, 0x8000_0042);

        assert_eq!(loaded[1].exe, "/usr/bin/flatpak");
        assert_eq!(loaded[1].start_dir, "/home/armada/Emulation");
        assert_eq!(loaded[1].launch_options, emu_expected);
        assert_eq!(loaded[1].app_id, 0x8000_0043);

        assert_eq!(loaded[2].exe, "/home/armada/Games/Baldur's Gate 3/start.sh");
        assert_eq!(loaded[2].start_dir, "/home/armada/Games/Baldur's Gate 3");
        assert_eq!(loaded[2].launch_options, store_opts);
        assert_eq!(loaded[2].app_id, (-1_234_567_890i32) as u32);

        // Lossless re-encode -> re-parse round-trip produces identical Shortcut records & dedup_keys.
        let quoted_exes: Vec<String> = loaded.iter().map(|s| format!("\"{}\"", s.exe)).collect();
        let quoted_dirs: Vec<String> = loaded.iter().map(|s| format!("\"{}\"", s.start_dir)).collect();
        let quoted_icons: Vec<String> = loaded.iter().map(|s| format!("\"{}\"", s.icon)).collect();
        let reencoded_rows: Vec<_> = loaded
            .iter()
            .enumerate()
            .map(|(idx, s)| {
                (
                    s.name.as_str(),
                    quoted_exes[idx].as_str(),
                    quoted_dirs[idx].as_str(),
                    s.launch_options.as_str(),
                    quoted_icons[idx].as_str(),
                    s.app_id as i32,
                    &[][..],
                )
            })
            .collect();
        let roundtripped = super::parse(&encode_binary_shortcuts(&reencoded_rows));
        assert_eq!(roundtripped, loaded);
        for (a, b) in loaded.iter().zip(roundtripped.iter()) {
            assert_eq!(a.dedup_key(), b.dedup_key());
            assert!(a.same_import(b));
        }

        // All three Wine Cellar / Emulation / Store %command% launch option forms pass
        // default Steam-parity validation losslessly and stay blocked in strict-consent mode.
        for opts in [wine_opts, emu_expected.as_str(), store_opts] {
            assert_eq!(
                validate_launch_options_for_mode(opts, false).as_deref(),
                Some(opts),
                "default Steam-parity mode must losslessly accept: {opts}"
            );
            assert!(
                validate_launch_options_strict(opts).is_none(),
                "strict-consent mode must reject %command%: {opts}"
            );
        }

        // Steam's shortcuts.vdf on disk remains byte-for-byte & SHA-256 unchanged.
        let disk_after = std::fs::read(&vdf_path).unwrap();
        assert_eq!(disk_after, raw_bytes);
        assert_eq!(Sha256::digest(&disk_after).as_slice(), expected_sha.as_slice());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn binary_shortcuts_malformed_truncated_and_control_corrupted_records_fail_resiliently() {
        // Truncated/corrupt binary streams never panic and return empty.
        for bad in [
            b"\x00shortcuts\x00\x000\x00\x01Exe\x00/game\x00".as_slice(), // missing closing 0x08s
            b"\x00shortcuts\x00\x000\x00\x02appid\x00\x01\x02",            // truncated int32
            b"\x00shortcuts\x00\x7fbadtype\x00",                           // invalid KeyValues type byte
            b"\x00other_root\x00\x08\x08",                                 // missing shortcuts root
        ] {
            assert!(super::parse(bad).is_empty(), "expected empty parse for malformed binary VDF");
        }

        // A single control-char corrupted record is skipped while valid sibling records survive.
        let mut mixed = Vec::new();
        mixed.extend_from_slice(b"\x00shortcuts\x00");
        // Entry 0: corrupted LaunchOptions containing newline injection
        mixed.extend_from_slice(b"\x000\x00");
        mixed.extend_from_slice(b"\x01AppName\x00Bad\x00");
        mixed.extend_from_slice(b"\x01Exe\x00\"/opt/bad.sh\"\x00");
        mixed.extend_from_slice(b"\x01LaunchOptions\x00PROTON_LOG=1 %command%\nrm -rf /\x00");
        mixed.push(0x08);
        // Entry 1: corrupted Exe containing control byte
        mixed.extend_from_slice(b"\x001\x00");
        mixed.extend_from_slice(b"\x01AppName\x00BadExe\x00");
        mixed.extend_from_slice(b"\x01Exe\x00\"/opt/bad\r.sh\"\x00");
        mixed.push(0x08);
        // Entry 2: valid Wine Cellar shortcut with tab separator in LaunchOptions
        mixed.extend_from_slice(b"\x002\x00");
        mixed.extend_from_slice(b"\x01AppName\x00Good Wine\x00");
        mixed.extend_from_slice(b"\x01Exe\x00\"/opt/wine/run.sh\"\x00");
        mixed.extend_from_slice(b"\x01StartDir\x00\"/opt/wine\"\x00");
        mixed.extend_from_slice(b"\x01LaunchOptions\x00PROTON_LOG=1\t%command% --fullscreen\x00");
        mixed.extend_from_slice(&[0x08, 0x08, 0x08]);

        let parsed = super::parse(&mixed);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].name, "Good Wine");
        assert_eq!(parsed[0].launch_options, "PROTON_LOG=1\t%command% --fullscreen");
    }

    #[test]
    fn p03b_p04b_apk_and_non_steam_idempotent_dedup_preserves_tags_icons_and_order() {
        use super::{Shortcut, ShortcutVdf, UpsertOutcome, dedup_key, upsert_shortcut};

        // Canonical dedup_key matches quoted inline args, trailing slashes,
        // redundant POSIX slashes, escaped quotes, and extra unquoted whitespace.
        assert_eq!(
            dedup_key(
                r#""/usr/libexec/armada/armada-android-launch" --apk "/home/deck/Downloads/My App.apk""#,
                r#""/home/deck/Android/""#,
                "",
            ),
            dedup_key(
                "/usr/libexec/armada//armada-android-launch",
                "/home/deck/./Android",
                r#"  --apk   "/home/deck/Downloads/My App.apk"  "#,
            )
        );
        // Distinct APK packages on the same Android launcher stay distinct.
        assert_ne!(
            dedup_key("/usr/bin/waydroid", "/home/deck", "app launch com.example.alpha"),
            dedup_key("/usr/bin/waydroid", "/home/deck", "app launch com.example.beta"),
        );
        // Escaped quotes inside double quotes preserve internal spacing verbatim.
        assert_eq!(
            super::normalize_launch_options(r#"  --title  "say \"hi\"  there"   --flag  "#),
            r#"--title "say \"hi\"  there" --flag"#
        );
        assert_ne!(
            super::normalize_launch_options(r#"--title "say \"hi\"  there""#),
            super::normalize_launch_options(r#"--title "say \"hi\" there""#),
        );
        // Traversal segments are never silently collapsed.
        assert_ne!(
            dedup_key("/home/deck/../etc/app.apk", "", ""),
            dedup_key("/etc/app.apk", "", ""),
        );

        // Start from a pre-populated shortcuts.vdf with existing user entries.
        let mut doc = ShortcutVdf::parse_bytes(&sample()).unwrap();
        let initial_len = doc.len();
        assert_eq!(initial_len, 3);

        let apk_v1 = Shortcut {
            name: "RetroPad Android".into(),
            exe: "/usr/libexec/armada/armada-android-launch".into(),
            start_dir: "/home/deck/Android/".into(),
            launch_options: r#"--apk "/home/deck/Downloads/RetroPad (ARM64).apk""#.into(),
            icon: "/home/deck/icons/retropad.png".into(),
            hidden: false,
            app_id: 0x8000_2101,
        };
        assert_eq!(
            doc.upsert(&apk_v1, &["Android", "Armada Store", "Favorites"]).unwrap(),
            UpsertOutcome::Inserted { index: 3, app_id: 0x8000_2101 }
        );

        let second_apk = Shortcut {
            name: "File Manager APK".into(),
            exe: "/usr/libexec/armada/armada-android-launch".into(),
            start_dir: "/home/deck/Android".into(),
            launch_options: r#"--apk "/home/deck/Downloads/Files.apk""#.into(),
            icon: "/home/deck/icons/files.png".into(),
            hidden: false,
            app_id: 0x8000_2102,
        };
        assert_eq!(
            doc.upsert(&second_apk, &["Android"]).unwrap(),
            UpsertOutcome::Inserted { index: 4, app_id: 0x8000_2102 }
        );
        let bytes_before_readd = doc.to_bytes();

        // Repeated APK addition using quoted inline-args Exe, normalized StartDir,
        // empty icon, zero app_id, and subset of existing tags MUST be a strict no-op:
        // zero duplicates, zero byte delta, preserved icon/tags/app_id/order.
        let apk_readd_same = Shortcut {
            name: "Overwritten Name Should Not Clobber".into(),
            exe: r#""/usr/libexec/armada/armada-android-launch" --apk "/home/deck/Downloads/RetroPad (ARM64).apk""#.into(),
            start_dir: "/home/deck/./Android".into(),
            launch_options: "".into(),
            icon: "".into(),
            hidden: false,
            app_id: 0,
        };
        assert_eq!(
            doc.upsert(&apk_readd_same, &["Android"]).unwrap(),
            UpsertOutcome::Unchanged { index: 3, app_id: 0x8000_2101 }
        );
        assert_eq!(doc.len(), 5);
        assert_eq!(doc.to_bytes(), bytes_before_readd);
        assert_eq!(doc.entries()[3].name(), "RetroPad Android");
        assert_eq!(doc.entries()[3].icon(), "/home/deck/icons/retropad.png");
        assert_eq!(doc.entries()[3].tags(), vec!["Android", "Armada Store", "Favorites"]);
        assert_eq!(doc.entries()[4].name(), "File Manager APK");

        // Re-adding with an additional new tag merges in place without duplicating
        // existing tags, wiping the icon, or moving index 3 behind index 4.
        assert_eq!(
            doc.upsert(&apk_readd_same, &["Android", "Installed"]).unwrap(),
            UpsertOutcome::Updated { index: 3, app_id: 0x8000_2101 }
        );
        assert_eq!(doc.len(), 5);
        assert_eq!(
            doc.entries()[3].tags(),
            vec!["Android", "Armada Store", "Favorites", "Installed"]
        );
        assert_eq!(doc.entries()[3].icon(), "/home/deck/icons/retropad.png");
        assert_eq!(doc.entries()[4].name(), "File Manager APK");

        // Pre-existing duplicate entries in a loaded VDF collapse cleanly with dedup().
        let mut raw_dup = sample();
        // Rebuild a VDF with two canonical copies of the same APK (one missing icon, different tags).
        let mut with_dups = ShortcutVdf::parse_bytes(&raw_dup).unwrap();
        with_dups.entries.push(
            super::ShortcutVdfEntry::from_shortcut(
                &Shortcut { icon: String::new(), app_id: 0x8000_3001, ..apk_v1.clone() },
                &["Android"],
            )
            .unwrap(),
        );
        with_dups.entries.push(
            super::ShortcutVdfEntry::from_shortcut(
                &Shortcut { app_id: 0, ..apk_v1.clone() },
                &["Android", "Handheld"],
            )
            .unwrap(),
        );
        with_dups.reindex_sequential();
        raw_dup = with_dups.to_bytes();
        let mut loaded_dup = ShortcutVdf::parse_bytes(&raw_dup).unwrap();
        assert_eq!(loaded_dup.dedup(), 1);
        assert_eq!(loaded_dup.len(), 4);
        assert_eq!(loaded_dup.entries()[3].app_id(), 0x8000_3001);
        assert_eq!(loaded_dup.entries()[3].icon(), "/home/deck/icons/retropad.png");
        assert_eq!(loaded_dup.entries()[3].tags(), vec!["Android", "Handheld"]);

        // Also when the first duplicate had app_id == 0 and the second had a real app_id,
        // dedup() backfills the non-zero app_id onto the surviving entry.
        let mut rev_dups = ShortcutVdf::empty();
        rev_dups
            .entries
            .push(super::ShortcutVdfEntry::from_shortcut(&Shortcut { app_id: 0, ..apk_v1.clone() }, &["Android"]).unwrap());
        rev_dups
            .entries
            .push(super::ShortcutVdfEntry::from_shortcut(&Shortcut { app_id: 0x8000_3002, ..apk_v1.clone() }, &["Favorites"]).unwrap());
        rev_dups.reindex_sequential();
        assert_eq!(rev_dups.dedup(), 1);
        assert_eq!(rev_dups.entries()[0].app_id(), 0x8000_3002);
        assert_eq!(rev_dups.entries()[0].tags(), vec!["Android", "Favorites"]);

        // In-memory Vec<Shortcut> upsert helper shares identical canonical idempotency.
        let mut list = vec![apk_v1.clone(), second_apk.clone()];
        assert_eq!(
            upsert_shortcut(&mut list, apk_readd_same),
            UpsertOutcome::Unchanged { index: 0, app_id: 0x8000_2101 }
        );
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "RetroPad Android");
        assert_eq!(list[0].icon, "/home/deck/icons/retropad.png");
        assert_eq!(list[1].name, "File Manager APK");
    }

    #[test]
    fn p03b_p04b_agy_test_add_persist_remove_persist_zero_byte_pollution_prepopulated_and_empty() {
        use sha2::{Digest, Sha256};
        use super::{Shortcut, ShortcutVdf, UpsertOutcome};

        fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
            !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
        }

        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "aurora-shortcuts-agy-test-zero-pollution-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let agy_apk = Shortcut {
            name: "agy-test-store-apk-01".into(),
            exe: "/usr/libexec/armada/armada-android-launch".into(),
            start_dir: "/home/deck/Android".into(),
            launch_options: r#"PROTON_LOG=1 %command% --apk "/tmp/agy-test-demo.apk""#.into(),
            icon: "/home/deck/icons/agy-test-icon.png".into(),
            hidden: false,
            app_id: 0x8000_7771,
        };
        let agy_emu = Shortcut {
            name: "agy-test-emu-melonds-02".into(),
            exe: "/home/deck/Applications/melonDS.AppImage".into(),
            start_dir: "/home/deck/Applications".into(),
            launch_options: r#"MANGOHUD=1 /usr/libexec/armada/armada-game-launch %command% --fullscreen"#.into(),
            icon: "".into(),
            hidden: false,
            app_id: 0x8000_7772,
        };

        // 1. Pre-populated shortcuts.vdf: add agy-test-* -> persist -> remove -> persist
        //    MUST restore byte-for-byte & SHA-256 identical file with zero residual bytes.
        let prepop_dir = dir.join("prepopulated");
        std::fs::create_dir_all(&prepop_dir).unwrap();
        let prepop_path = prepop_dir.join("shortcuts.vdf");
        let original_bytes = sample();
        let original_sha = Sha256::digest(&original_bytes).to_vec();
        std::fs::write(&prepop_path, &original_bytes).unwrap();

        let mut store = ShortcutVdf::load_file(&prepop_path).unwrap();
        assert_eq!(store.to_bytes(), original_bytes);
        assert_eq!(
            store.upsert(&agy_apk, &["agy-test-tag", "Android"]).unwrap(),
            UpsertOutcome::Inserted { index: 3, app_id: 0x8000_7771 }
        );
        assert_eq!(
            store.upsert(&agy_emu, &["Armada Emulation"]).unwrap(),
            UpsertOutcome::Inserted { index: 4, app_id: 0x8000_7772 }
        );
        // Repeated add of the same agy-test entry stays idempotent.
        assert_eq!(
            store.upsert(&agy_apk, &["agy-test-tag"]).unwrap(),
            UpsertOutcome::Unchanged { index: 3, app_id: 0x8000_7771 }
        );
        store.save_file(&prepop_path).unwrap();

        let persisted_with_test = std::fs::read(&prepop_path).unwrap();
        assert!(contains_bytes(&persisted_with_test, b"agy-test-store-apk-01"));
        assert!(contains_bytes(&persisted_with_test, b"agy-test-emu-melonds-02"));
        assert_eq!(super::parse(&persisted_with_test).len(), 4); // 2 valid from sample() + 2 agy-test

        let mut reloaded = ShortcutVdf::load_file(&prepop_path).unwrap();
        assert_eq!(reloaded.remove_agy_test_shortcuts(), 2);
        reloaded.save_file(&prepop_path).unwrap();

        let restored_bytes = std::fs::read(&prepop_path).unwrap();
        assert_eq!(restored_bytes, original_bytes, "pre-populated shortcuts.vdf must restore byte-for-byte");
        assert_eq!(Sha256::digest(&restored_bytes).as_slice(), original_sha.as_slice());
        assert!(!contains_bytes(&restored_bytes, b"agy-test-"));
        let files_in_prepop: Vec<_> = std::fs::read_dir(&prepop_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files_in_prepop, vec![std::ffi::OsString::from("shortcuts.vdf")]);

        // 2. Canonical empty shortcuts.vdf (\x00shortcuts\x00\x08\x08):
        //    add -> persist -> remove -> persist restores exact 13-byte empty VDF.
        let empty_vdf_dir = dir.join("empty-vdf");
        std::fs::create_dir_all(&empty_vdf_dir).unwrap();
        let empty_vdf_path = empty_vdf_dir.join("shortcuts.vdf");
        let canonical_empty = ShortcutVdf::empty().to_bytes();
        assert_eq!(canonical_empty, b"\x00shortcuts\x00\x08\x08");
        std::fs::write(&empty_vdf_path, &canonical_empty).unwrap();

        let mut empty_store = ShortcutVdf::load_file(&empty_vdf_path).unwrap();
        assert!(empty_store.is_empty());
        empty_store.upsert(&agy_apk, &["agy-test-tag"]).unwrap();
        empty_store.save_file(&empty_vdf_path).unwrap();
        assert_eq!(super::parse(&std::fs::read(&empty_vdf_path).unwrap()).len(), 1);

        let mut empty_reloaded = ShortcutVdf::load_file(&empty_vdf_path).unwrap();
        assert_eq!(empty_reloaded.remove_by_name_prefix("agy-test-"), 1);
        empty_reloaded.save_file(&empty_vdf_path).unwrap();

        let empty_restored = std::fs::read(&empty_vdf_path).unwrap();
        assert_eq!(empty_restored, canonical_empty);
        assert!(super::parse(&empty_restored).is_empty());
        assert!(!contains_bytes(&empty_restored, b"agy-test-"));

        // 3. Zero-byte empty file and non-existent file both handle add -> persist -> remove -> persist cleanly.
        for label in ["zero-byte", "missing-file"] {
            let sub = dir.join(label);
            std::fs::create_dir_all(&sub).unwrap();
            let path = sub.join("shortcuts.vdf");
            if label == "zero-byte" {
                std::fs::write(&path, b"").unwrap();
            }
            let mut s = ShortcutVdf::load_file(&path).unwrap();
            assert!(s.is_empty());
            s.upsert(&agy_apk, &["Android"]).unwrap();
            s.save_file(&path).unwrap();
            assert_eq!(super::parse(&std::fs::read(&path).unwrap()).len(), 1);

            let mut s2 = ShortcutVdf::load_file(&path).unwrap();
            assert_eq!(s2.remove_by_app_id(0x8000_7771), 1);
            s2.save_file(&path).unwrap();

            let final_bytes = std::fs::read(&path).unwrap();
            assert_eq!(final_bytes, canonical_empty);
            assert!(super::parse(&final_bytes).is_empty());
            assert!(!contains_bytes(&final_bytes, b"agy-test-"));
            assert_eq!(std::fs::read_dir(&sub).unwrap().count(), 1);
        }

        // 4. Corrupt existing shortcuts.vdf fails closed without mutating disk;
        //    NUL-corrupted shortcut input is rejected before altering store state.
        let corrupt_path = dir.join("corrupt.vdf");
        let corrupt_bytes = b"\x00shortcuts\x00\x7fcorrupt";
        std::fs::write(&corrupt_path, corrupt_bytes).unwrap();
        assert!(ShortcutVdf::load_file(&corrupt_path).is_err());
        assert_eq!(std::fs::read(&corrupt_path).unwrap(), corrupt_bytes);

        let mut guard_store = ShortcutVdf::empty();
        let bad_nul = Shortcut {
            name: "agy-test-bad\0nul".into(),
            exe: "/usr/bin/true".into(),
            ..Default::default()
        };
        assert!(guard_store.upsert(&bad_nul, &[]).is_err());
        assert!(guard_store.is_empty());
        assert_eq!(guard_store.remove_by_name_prefix(""), 0);
        assert_eq!(guard_store.remove_by_app_id(0), 0);

        // 5. Interior agy-test- removal re-indexes remaining entries contiguously
        //    with zero agy-test- bytes and preserves surrounding user entries/tags/icons,
        //    and remove_by_dedup_key matches canonically across quoting/slash differences.
        let mut interior = ShortcutVdf::empty();
        let user_first = Shortcut {
            name: "User First".into(),
            exe: "/opt/games/first.sh".into(),
            start_dir: "/opt/games".into(),
            launch_options: "--first".into(),
            icon: "/opt/icons/first.png".into(),
            hidden: false,
            app_id: 0x8000_9001,
        };
        let user_second = Shortcut {
            name: "User Second".into(),
            exe: "/opt/games/second.sh".into(),
            start_dir: "/opt/games".into(),
            launch_options: "--second".into(),
            icon: "/opt/icons/second.png".into(),
            hidden: false,
            app_id: 0x8000_9002,
        };
        interior.upsert(&user_first, &["RPG"]).unwrap();
        interior.upsert(&agy_apk, &["agy-test-mid"]).unwrap();
        interior.upsert(&user_second, &["Action", "Favorites"]).unwrap();
        assert_eq!(interior.remove_agy_test_shortcuts(), 1);
        let interior_bytes = interior.to_bytes();
        assert!(!contains_bytes(&interior_bytes, b"agy-test-"));
        let reparsed_interior = ShortcutVdf::parse_bytes(&interior_bytes).unwrap();
        assert_eq!(reparsed_interior.len(), 2);
        assert_eq!(reparsed_interior.entries()[0].key, b"0");
        assert_eq!(reparsed_interior.entries()[0].name(), "User First");
        assert_eq!(reparsed_interior.entries()[0].tags(), vec!["RPG"]);
        assert_eq!(reparsed_interior.entries()[1].key, b"1");
        assert_eq!(reparsed_interior.entries()[1].name(), "User Second");
        assert_eq!(reparsed_interior.entries()[1].tags(), vec!["Action", "Favorites"]);
        assert_eq!(
            interior.remove_by_dedup_key(
                r#""/opt/games//second.sh" --second"#,
                "/opt/games/",
                "",
            ),
            1
        );
        assert_eq!(interior.len(), 1);
        assert_eq!(interior.entries()[0].name(), "User First");

        // 6. Steam-parity default mode accepts non-7-word quoted wrappers in plugin_fields,
        //    while strict-consent mode still rejects %command% without breaking legacy tests.
        let non_7_word_opts = r#"FOO="hello world" BAR='a b' gamescope -W 1920 -H 1080 -r 60 --adaptive-sync -- gamemoderun %command% --opt="x y" --flag"#;
        assert_eq!(
            super::plugin_fields::validate_launch_options_for_mode(non_7_word_opts, false).as_deref(),
            Some(non_7_word_opts)
        );
        assert!(super::plugin_fields::validate_launch_options_strict(non_7_word_opts).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn w95_a2_emulation_melonds_and_android_apk_command_icon_grid_and_quoting_roundtrip() {
        use super::{
            Shortcut, ShortcutVdf, ShortcutVdfEntry,
            plugin_fields::{
                validate_exe, validate_icon, validate_launch_options_for_mode,
                validate_launch_options_strict, validate_start_dir,
            },
            resolve_cover_url, resolve_grid_cover_url,
        };

        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("aurora-w95-a2-grid-{}-{nonce}", std::process::id()));
        let grid_dir = dir.join("userdata").join("4242").join("config").join("grid");
        let icons_dir = dir.join("icons");
        std::fs::create_dir_all(&grid_dir).unwrap();
        std::fs::create_dir_all(&icons_dir).unwrap();

        let melonds_icon = icons_dir.join("melonDS (NDS).png");
        let apk_grid_portrait = grid_dir.join("2147551234p.png");
        let apk_grid_landscape = grid_dir.join("2147551235.jpg");
        std::fs::write(&melonds_icon, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(&apk_grid_portrait, b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(&apk_grid_landscape, b"\xff\xd8\xff\xe0").unwrap();

        // 1. Armada Emulation (melonDS) + Armada Store (Android .apk) field validation & %command% parity.
        let melonds_exe = "/home/armada/Applications/melonDS (ARM64).AppImage";
        let melonds_dir = "/home/armada/Applications";
        let melonds_opts = r#"MANGOHUD=1 /usr/libexec/armada/armada-game-launch %command% "/run/media/mmcblk0p1/Emulation/roms/nds/Mario Kart DS (USA).nds""#;
        let apk_exe = "/home/armada/.local/share/armada-store/apps/com.example.agy_test/App (v1.2).apk";
        let apk_dir = "/home/armada/.local/share/armada-store/apps/com.example.agy_test";
        let apk_opts = "LEPTON_RES=1080p %command% --android --package com.example.agy_test";

        assert_eq!(validate_exe(melonds_exe).as_deref(), Some(melonds_exe));
        assert_eq!(validate_start_dir(melonds_dir).as_deref(), Some(melonds_dir));
        assert_eq!(validate_start_dir("/home/armada/Applications/").as_deref(), Some(melonds_dir));
        assert_eq!(validate_launch_options_for_mode(melonds_opts, false).as_deref(), Some(melonds_opts));
        assert!(validate_launch_options_strict(melonds_opts).is_none());

        assert_eq!(validate_exe(apk_exe).as_deref(), Some(apk_exe));
        assert_eq!(validate_start_dir(apk_dir).as_deref(), Some(apk_dir));
        assert_eq!(validate_launch_options_for_mode(apk_opts, false).as_deref(), Some(apk_opts));
        assert!(validate_launch_options_strict(apk_opts).is_none());
        assert_eq!(
            validate_icon("/home/armada/.local/share/Steam/userdata/4242/config/grid/2147551234p.png").as_deref(),
            Some("/home/armada/.local/share/Steam/userdata/4242/config/grid/2147551234p.png")
        );

        // 2. Custom icon + Steam grid cover URL resolution (portrait preferred over landscape).
        let icon_url = resolve_cover_url(Some(&melonds_icon.to_string_lossy())).expect("icon url");
        assert!(
            icon_url.starts_with("file:///") && icon_url.contains("melonDS%20%28NDS%29.png"),
            "unexpected icon_url: {icon_url}"
        );
        let portrait_url = resolve_grid_cover_url(&dir, 4242, 2147551234).expect("portrait grid");
        assert!(portrait_url.ends_with("2147551234p.png"), "got {portrait_url}");
        let landscape_url = resolve_grid_cover_url(&dir, 4242, 2147551235).expect("landscape grid");
        assert!(landscape_url.ends_with("2147551235.jpg"), "got {landscape_url}");
        assert_eq!(resolve_grid_cover_url(&dir, 4242, 2147551299), None);
        assert_eq!(resolve_grid_cover_url(&dir, 0, 2147551234), None);
        assert_eq!(resolve_grid_cover_url(&dir, 4242, 0), None);
        assert_eq!(resolve_grid_cover_url(std::path::Path::new(""), 4242, 2147551234), None);

        // 3. Binary VDF serialization/parsing preserves Android/non-Windows paths, %command%, and icon paths
        //    without quoting corruption or empty-exe slips.
        let mut doc = ShortcutVdf::empty();
        let melonds = Shortcut {
            name: "melonDS".into(),
            exe: melonds_exe.into(),
            start_dir: melonds_dir.into(),
            launch_options: melonds_opts.into(),
            icon: melonds_icon.to_string_lossy().into_owned(),
            hidden: false,
            app_id: 2147551233,
        };
        let apk = Shortcut {
            name: "agy-test-android".into(),
            exe: apk_exe.into(),
            start_dir: apk_dir.into(),
            launch_options: apk_opts.into(),
            icon: apk_grid_portrait.to_string_lossy().into_owned(),
            hidden: false,
            app_id: 2147551234,
        };
        doc.upsert(&melonds, &["Armada Emulation", "NDS"]).unwrap();
        doc.upsert(&apk, &["Armada Store", "Android"]).unwrap();

        let reparsed = super::parse(&doc.to_bytes());
        assert_eq!(reparsed, vec![melonds.clone(), apk.clone()]);
        assert_eq!(reparsed[0].exe, melonds_exe);
        assert_eq!(reparsed[0].launch_options, melonds_opts);
        assert_eq!(reparsed[1].exe, apk_exe);
        assert_eq!(reparsed[1].launch_options, apk_opts);
        assert_eq!(reparsed[1].icon, apk_grid_portrait.to_string_lossy());

        // 4. Empty-exe and malformed/ambiguous quote inputs fail closed without mutating the store.
        for bad_exe in ["", "   ", "\"\"", "''", "\"   \"", "\"/opt/unclosed", "\"'mixed\"quote\""] {
            let bad = Shortcut {
                name: "Bad".into(),
                exe: bad_exe.into(),
                ..Default::default()
            };
            assert!(
                ShortcutVdfEntry::from_shortcut(&bad, &[]).is_err(),
                "expected rejection for exe={bad_exe:?}"
            );
            assert!(
                doc.upsert(&bad, &[]).is_err(),
                "upsert must fail closed for exe={bad_exe:?}"
            );
        }
        assert_eq!(doc.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn w95_a2_vdf_vs_plugin_appid_collision_is_deterministic_and_preserves_vdf() {
        use super::{Shortcut, ShortcutOrigin, filter_plugin_shortcuts_against_vdf};

        let vdf_rows = vec![
            Shortcut {
                name: "User VDF Title".into(),
                exe: "/home/deck/games/user.sh".into(),
                start_dir: "/home/deck/games".into(),
                launch_options: "--user".into(),
                icon: "".into(),
                hidden: false,
                app_id: 0x8d00_1001,
            },
            Shortcut {
                name: "User No-ID Entry".into(),
                exe: "/home/deck/games/noid.sh".into(),
                app_id: 0,
                ..Default::default()
            },
        ];

        let plugin_origin = |plugin: &str| ShortcutOrigin::Plugin {
            source_plugin: plugin.into(),
            desktop_entry: String::new(),
        };

        let plugin_rows = vec![
            // Collides with VDF app_id 0x8d00_1001 -> must be dropped in favor of VDF.
            (
                Shortcut {
                    name: "Colliding Plugin".into(),
                    exe: "/home/deck/collide.apk".into(),
                    app_id: 0x8d00_1001,
                    ..Default::default()
                },
                plugin_origin("Armada Store"),
            ),
            // Valid Armada Emulation melonDS entry -> survives.
            (
                Shortcut {
                    name: "melonDS".into(),
                    exe: "/home/deck/Applications/melonDS.AppImage".into(),
                    start_dir: "/home/deck/Applications".into(),
                    launch_options: "MANGOHUD=1 %command% --fullscreen".into(),
                    icon: "/home/deck/icons/melonds.png".into(),
                    hidden: false,
                    app_id: 0x8d00_2001,
                },
                plugin_origin("Armada Emulation"),
            ),
            // Duplicate plugin app_id 0x8d00_2001 -> first valid entry wins deterministically.
            (
                Shortcut {
                    name: "melonDS Duplicate".into(),
                    exe: "/home/deck/Applications/melonDS2.AppImage".into(),
                    app_id: 0x8d00_2001,
                    ..Default::default()
                },
                plugin_origin("Armada Emulation"),
            ),
            // Valid Armada Store Android .apk entry -> survives.
            (
                Shortcut {
                    name: "agy-test-apk".into(),
                    exe: "/home/deck/Armada/agy-test.apk".into(),
                    start_dir: "/home/deck/Armada".into(),
                    launch_options: "LEPTON_RES=1080p %command% --android".into(),
                    icon: "/home/deck/icons/apk.png".into(),
                    hidden: false,
                    app_id: 0x8d00_2002,
                },
                plugin_origin("Armada Store"),
            ),
            // Empty exe -> dropped.
            (
                Shortcut {
                    name: "Empty Exe".into(),
                    exe: "   ".into(),
                    app_id: 0x8d00_2003,
                    ..Default::default()
                },
                plugin_origin("Armada Store"),
            ),
            // Unattributed origin -> dropped.
            (
                Shortcut {
                    name: "Unattributed".into(),
                    exe: "/home/deck/unattr.sh".into(),
                    app_id: 0x8d00_2004,
                    ..Default::default()
                },
                ShortcutOrigin::Unattributed,
            ),
            // Non-shortcut app_id (<= 0x8000_0000) -> dropped.
            (
                Shortcut {
                    name: "Steam Range Collide".into(),
                    exe: "/home/deck/fake.sh".into(),
                    app_id: 440,
                    ..Default::default()
                },
                plugin_origin("Armada Store"),
            ),
        ];

        let filtered = filter_plugin_shortcuts_against_vdf(&vdf_rows, plugin_rows);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].0.app_id, 0x8d00_2001);
        assert_eq!(filtered[0].0.name, "melonDS");
        assert_eq!(filtered[0].0.launch_options, "MANGOHUD=1 %command% --fullscreen");
        assert_eq!(filtered[1].0.app_id, 0x8d00_2002);
        assert_eq!(filtered[1].0.name, "agy-test-apk");
        assert_eq!(filtered[1].0.exe, "/home/deck/Armada/agy-test.apk");
        // VDF input remains untouched.
        assert_eq!(vdf_rows[0].app_id, 0x8d00_1001);
    }

    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
    #[test]
    fn w95_a2_malformed_owner_plugin_json_fails_closed_without_dropping_other_owners_or_vdf() {
        use std::os::unix::fs::PermissionsExt;

        let nonce = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!(
            "aurora-w95-a2-malformed-owner-{}-{nonce}",
            std::process::id()
        ));
        let store_dir = root.join("decky-shortcuts");
        std::fs::create_dir_all(&store_dir).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let owner_a = 76561198000095001u64;
        let owner_b = 76561198000095002u64;
        let tag_a = super::plugin_shortcut_owner_tag(owner_a);
        let tag_b = super::plugin_shortcut_owner_tag(owner_b);
        let file_a = store_dir.join(format!("{tag_a}.json"));
        let file_b = store_dir.join(format!("{tag_b}.json"));

        let write_private = |path: &std::path::Path, bytes: &[u8]| {
            std::fs::write(path, bytes).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        };

        // Write valid shortcuts for Owner B (Armada Emulation melonDS + Armada Store Android .apk).
        let payload_b = serde_json::json!({
            "format": 1,
            "owner_tag": tag_b,
            "records": [
                {
                    "appid": 0x8500_0001u32,
                    "plugin": "Armada Emulation",
                    "source_plugin": "Armada Emulation",
                    "name": "melonDS",
                    "exe": "/home/armada/Applications/melonDS.AppImage",
                    "start_dir": "/home/armada/Applications",
                    "launch_options": "MANGOHUD=1 %command% --fullscreen",
                    "icon": "/home/armada/icons/melonds.png",
                    "desktop_entry": ""
                },
                {
                    "appid": 0x8500_0002u32,
                    "plugin": "Armada Store",
                    "source_plugin": "Armada Store",
                    "name": "agy-test-android",
                    "exe": "/home/armada/Armada/agy-test.apk",
                    "start_dir": "/home/armada/Armada",
                    "launch_options": "LEPTON_RES=1080p %command% --android",
                    "icon": "/home/armada/icons/apk.png",
                    "desktop_entry": ""
                }
            ]
        });
        write_private(&file_b, &serde_json::to_vec(&payload_b).unwrap());

        // Also place an untouched Steam shortcuts.vdf for Owner A.
        let vdf_a = root.join("userdata").join((owner_a as u32).to_string()).join("config").join("shortcuts.vdf");
        std::fs::create_dir_all(vdf_a.parent().unwrap()).unwrap();
        let vdf_bytes = sample();
        std::fs::write(&vdf_a, &vdf_bytes).unwrap();

        // Corrupt Owner A's JSON with several malformed payloads: each fails closed
        // for Owner A while Owner B's shortcuts and Owner A's shortcuts.vdf survive intact.
        let malformed_payloads = [
            b"{not valid json".to_vec(),
            serde_json::to_vec(&serde_json::json!({
                "format": 1,
                "owner_tag": tag_b, // mismatched owner tag
                "records": []
            }))
            .unwrap(),
            serde_json::to_vec(&serde_json::json!({
                "format": 1,
                "owner_tag": tag_a,
                "records": [{
                    "appid": 0x8500_0099u32,
                    "plugin": "Armada Store",
                    "source_plugin": "Armada Store",
                    "name": "Empty Exe",
                    "exe": "",
                    "start_dir": "",
                    "launch_options": "",
                    "icon": "",
                    "desktop_entry": ""
                }]
            }))
            .unwrap(),
        ];
        for bad in malformed_payloads {
            write_private(&file_a, &bad);
            assert!(super::try_load_plugin_shortcuts_for_mode(&root, owner_a, Some(&root), false).is_err());
            assert!(super::load_plugin_shortcuts(&root, owner_a).is_empty());

            // Owner B's shortcuts are completely unaffected.
            let loaded_b = super::try_load_plugin_shortcuts_for_mode(&root, owner_b, Some(&root), false).unwrap();
            assert_eq!(loaded_b.len(), 2);
            assert_eq!(loaded_b[0].0.name, "melonDS");
            assert_eq!(loaded_b[1].0.name, "agy-test-android");

            // Owner A's shortcuts.vdf is still readable and byte-identical.
            assert_eq!(std::fs::read(&vdf_a).unwrap(), vdf_bytes);
            assert_eq!(super::load(&root, Some(owner_a as u32)).len(), 2);
        }

        let _ = std::fs::remove_dir_all(&root);
    }
}
