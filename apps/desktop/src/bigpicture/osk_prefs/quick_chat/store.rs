//! Owner-scoped private file format and atomic read/compare/replace.
//! The native Linux backend pins the app-owned directory and file handles.
//! No raw phrase, file path, account ID or parser error is emitted.
use super::*;
use serde_json::{Map, Value};

const VERSION: u64 = 1;
const MAX_FILE_BYTES: u64 = 64 * 1024;
const OLD_KEYS: [&str; SLOT_COUNT] = [
    "controller_chat_radial_menu_option_0",
    "controller_chat_radial_menu_option_1",
    "controller_chat_radial_menu_option_2",
    "controller_chat_radial_menu_option_3",
    "controller_chat_radial_menu_option_4",
    "controller_chat_radial_menu_option_5",
    "controller_chat_radial_menu_option_6",
    "controller_chat_radial_menu_option_7",
];

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Record {
    pub(super) owner: u64,
    revision: u64,
    raw: [String; SLOT_COUNT],
    wire: Map<String, Value>,
}

impl Record {
    pub(super) fn blank(owner: u64) -> Self {
        Self { owner, revision: 0, raw: std::array::from_fn(|_| String::new()), wire: Map::new() }
    }

    fn decode(owner: u64, bytes: &[u8]) -> io::Result<Self> {
        let invalid = || denied(io::ErrorKind::InvalidData);
        if owner == 0 || bytes.len() as u64 > MAX_FILE_BYTES { return Err(invalid()) }
        let wire: Map<String, Value> = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        // A record without an explicit matching owner is not migratable.
        // Never read a shared unowned OSK or Steam config for this purpose.
        if wire.get("owner").and_then(Value::as_u64) != Some(owner) { return Err(invalid()) }
        let version = match wire.get("version") {
            None => 0,
            Some(v) => v.as_u64().ok_or_else(invalid)?,
        };
        if version > VERSION { return Err(invalid()) }
        let revision = match wire.get("revision") {
            None if version == 0 => 0,
            Some(v) => v.as_u64().ok_or_else(invalid)?,
            _ => return Err(invalid()),
        };
        if version == VERSION && revision == 0 { return Err(invalid()) }
        let mut raw = std::array::from_fn(|_| String::new());
        if let Some(values) = wire.get("slots") {
            let values = values.as_array().filter(|v| v.len() == SLOT_COUNT).ok_or_else(invalid)?;
            for (i, value) in values.iter().enumerate() {
                let text = value.as_str().ok_or_else(invalid)?;
                if !valid(text) { return Err(invalid()) }
                raw[i] = if version == 0 && text == format!("#ChatRadialMenu_Option{i}") {
                    String::new()
                } else { text.to_owned() };
            }
        } else if version == 0 && OLD_KEYS.iter().any(|key| wire.contains_key(*key)) {
            // Recognized old owner-bound per-index preferences; missing or
            // explicit default sentinel becomes an empty localizable slot.
            for (i, key) in OLD_KEYS.iter().enumerate() {
                if let Some(value) = wire.get(*key) {
                    let text = value.as_str().ok_or_else(invalid)?;
                    if !valid(text) { return Err(invalid()) }
                    if text != format!("#ChatRadialMenu_Option{i}") { raw[i] = text.to_owned(); }
                }
            }
        } else {
            return Err(invalid());
        }
        Ok(Self { owner, revision, raw, wire })
    }

    pub(super) fn snapshot(&self, epoch: u64, language: i18n::Lang) -> QuickSet {
        let default = defaults(language);
        QuickSet {
            slots: std::array::from_fn(|i| {
                if self.raw[i].trim().is_empty() { default[i].clone() } else { self.raw[i].clone() }
            }),
            stamp: Stamp { owner: self.owner, epoch, revision: self.revision, language },
        }
    }

    pub(super) fn edited(&self, before: &QuickSet, after: &QuickSet) -> io::Result<Option<Self>> {
        if self.owner == 0 || self.owner != before.stamp.owner || before.stamp != after.stamp
            || self.snapshot(before.stamp.epoch, before.stamp.language) != *before
        {
            return Err(denied(io::ErrorKind::WouldBlock));
        }
        if !after.slots.iter().all(|text| valid(text)) {
            return Err(denied(io::ErrorKind::InvalidInput));
        }
        // A numbered editor changes at most one effective value. Swapping
        // two distinct rows changes two; an equal-value swap changes none.
        // Keep legacy bytes and intentional permutations unchanged. Only
        // a valid, newly edited all-blank value can use the default reset.
        let mut changes = (0..SLOT_COUNT).filter(|&i| before.slots[i] != after.slots[i]);
        let (first, second) = (changes.next(), changes.next());
        let single_edit = first.is_some() && second.is_none();
        let swapped = match (first, second) {
            (Some(a), Some(b)) if changes.next().is_none()
                && before.slots[a] == after.slots[b] && before.slots[b] == after.slots[a] => Some((a,b)),
            _ => None,
        };
        let default = defaults(before.stamp.language);
        let mut next = self.clone();
        for i in 0..SLOT_COUNT {
            if after.slots[i] != before.slots[i] {
                let text = &after.slots[i];
                let visual_blank = single_edit && text.contains('\u{200B}')
                    && text.chars().all(|c| c.is_whitespace() || c == '\u{200B}');
                // An exact permutation can move a saved literal onto a row
                // with identical localized default text. Retain the literal:
                // collapsing it would silently change it on the next locale.
                let moved_literal = swapped.is_some_and(|(a,b)|
                    (i == a && self.raw[b] == *text) || (i == b && self.raw[a] == *text));
                next.raw[i] = if visual_blank || text.trim().is_empty()
                    || (*text == default[i] && !moved_literal) {
                    String::new()
                } else { after.slots[i].clone() };
            }
        }
        if next.raw == self.raw { return Ok(None) }
        next.revision = self.revision.checked_add(1).ok_or_else(|| denied(io::ErrorKind::InvalidData))?;
        // Preserve unknown top-level keys. Remove only the recognized,
        // migrated old per-slot keys so private phrases aren't duplicated.
        for key in OLD_KEYS { next.wire.remove(key); }
        next.wire.insert("version".into(), VERSION.into());
        next.wire.insert("owner".into(), self.owner.into());
        next.wire.insert("revision".into(), next.revision.into());
        next.wire.insert("slots".into(), Value::Array(next.raw.iter().cloned().map(Value::String).collect()));
        Ok(Some(next))
    }

    fn bytes(&self) -> io::Result<Vec<u8>> {
        let data = serde_json::to_vec(&self.wire).map_err(|_| denied(io::ErrorKind::InvalidData))?;
        if data.len() as u64 > MAX_FILE_BYTES || self.owner == 0 || self.revision == 0 {
            return Err(denied(io::ErrorKind::InvalidData))
        }
        Ok(data)
    }
}

pub(super) fn load(owner: u64) -> io::Result<Record> {
    if owner == 0 { return Err(denied(io::ErrorKind::PermissionDenied)) }
    #[cfg(target_os = "linux")]
    { native::load(owner) }
    #[cfg(not(target_os = "linux"))]
    { Err(denied(io::ErrorKind::Unsupported)) }
}

/// Check a no-op Save against fresh owner-scoped state, not just the cache.
pub(super) fn verify_unchanged(
    before: &Record,
    read: impl FnOnce(u64) -> io::Result<Record>,
) -> io::Result<Record> {
    let current = read(before.owner)?;
    if current != *before {
        return Err(denied(io::ErrorKind::WouldBlock));
    }
    Ok(current)
}

/// Once rename has succeeded, an error is not a failed publication.
pub(super) enum Publication {
    Verified(Record),
    Uncertain,
    Replaced(Record),
}
fn finish_published(expected: &Record, sync: impl FnOnce()->io::Result<()>,
    read: impl FnOnce()->io::Result<Record>) -> Publication {
    if sync().is_err() { return Publication::Uncertain; }
    match read() {
        Ok(record) if &record == expected => Publication::Verified(record),
        Ok(record) => Publication::Replaced(record),
        Err(_) => Publication::Uncertain,
    }
}

pub(super) fn confirm(owner: u64) -> io::Result<Record> {
    if owner == 0 { return Err(denied(io::ErrorKind::PermissionDenied)); }
    #[cfg(target_os="linux")]
    { native::confirm(owner) }
    #[cfg(not(target_os="linux"))]
    { Err(denied(io::ErrorKind::Unsupported)) }
}
pub(super) fn commit(owner: u64, before: &Record, after: &Record, engine: &Engine, epoch: u64) -> io::Result<Publication> {
    if owner == 0 || before.owner != owner || after.owner != owner {
        return Err(denied(io::ErrorKind::PermissionDenied))
    }
    #[cfg(target_os = "linux")]
    { native::commit(owner, before, after, engine, epoch) }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (engine, epoch);
        Err(denied(io::ErrorKind::Unsupported))
    }
}

#[cfg(target_os = "linux")]
mod native {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::fs::{self, File};
    use std::io::{Read, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    use std::path::{Component, Path};
    use std::sync::atomic::{AtomicU64, Ordering};

    const DIR_FLAGS: i32 = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

    fn uid() -> u32 { unsafe { libc::geteuid() } }
    fn invalid() -> io::Error { denied(io::ErrorKind::InvalidData) }
    fn io_failed(error: io::Error) -> io::Error { denied(error.kind()) }

    fn open_dir_at(parent: &File, name: &CStr) -> io::Result<Option<File>> {
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), DIR_FLAGS) };
        if fd < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::NotFound { Ok(None) } else { Err(io_failed(e)) };
        }
        Ok(Some(unsafe { File::from_raw_fd(fd) }))
    }

    fn owned_directory(dir: &File, private: bool) -> io::Result<()> {
        let meta = dir.metadata().map_err(io_failed)?;
        let mask = if private { 0o077 } else { 0o022 };
        if !meta.is_dir() || meta.uid() != uid() || meta.mode() & mask != 0 {
            return Err(invalid())
        }
        Ok(())
    }

    fn child_dir(parent: &File, name: &CStr, private: bool, create: bool) -> io::Result<Option<File>> {
        if let Some(dir) = open_dir_at(parent, name)? {
            owned_directory(&dir, private)?;
            return Ok(Some(dir))
        }
        if !create { return Ok(None) }
        if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700 as libc::mode_t) } != 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::AlreadyExists { return Err(io_failed(e)) }
        }
        let dir = open_dir_at(parent, name)?.ok_or_else(invalid)?;
        owned_directory(&dir, private)?;
        Ok(Some(dir))
    }

    fn pinned_base(path: &Path, create: bool) -> io::Result<Option<File>> {
        if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(invalid())
        }
        // The configured OS directory can legitimately be a distro symlink
        // (e.g. /home). Resolve this configured root once, then walk the
        // canonical absolute components without following links.
        let canonical = match path.canonicalize() {
            Ok(path) => path,
            Err(e) if e.kind() == io::ErrorKind::NotFound && create => {
                fs::create_dir_all(path).map_err(io_failed)?;
                path.canonicalize().map_err(io_failed)?
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_failed(e)),
        };
        let mut dir = File::open("/").map_err(io_failed)?;
        for component in canonical.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => {
                    let name = CString::new(name.as_bytes()).map_err(|_| invalid())?;
                    dir = open_dir_at(&dir, &name)?.ok_or_else(invalid)?;
                }
                _ => return Err(invalid()),
            }
        }
        owned_directory(&dir, false)?;
        Ok(Some(dir))
    }

    fn locked(create: bool, exclusive: bool) -> io::Result<Option<File>> {
        // Derive only the Aurora config directory, not the global OSK file;
        // no Steam account data, per-owner paths from untrusted input, or
        // migration of a shared root's quick-chat phrases.
        let path = crate::bigpicture::osk_prefs::OskPreferences::default_store_path()
            .ok_or_else(|| denied(io::ErrorKind::NotFound))?;
        let base = path.parent().and_then(Path::parent).ok_or_else(invalid)?;
        locked_under(base, create, exclusive)
    }

    fn locked_under(base: &Path, create: bool, exclusive: bool) -> io::Result<Option<File>> {
        let Some(base) = pinned_base(base, create)? else { return Ok(None) };
        let Some(app) = child_dir(&base, c"aurora", false, create)? else { return Ok(None) };
        let Some(dir) = child_dir(&app, c"quick-chat", true, create)? else { return Ok(None) };
        // A busy independent writer yields a bounded retry instead of
        // blocking the renderer/save on an external lock.
        let op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH };
        if unsafe { libc::flock(dir.as_raw_fd(), op | libc::LOCK_NB) } != 0 {
            return Err(io_failed(io::Error::last_os_error()))
        }
        Ok(Some(dir))
    }

    fn owner_name(owner: u64) -> CString {
        // Formatting a nonzero u64 yields only ASCII digits and fixed suffix.
        CString::new(format!("{owner}.json")).expect("numeric filename")
    }

    fn file_meta(meta: &fs::Metadata) -> bool {
        meta.is_file() && meta.uid() == uid() && meta.mode() & 0o077 == 0
            && meta.nlink() == 1 && meta.len() <= MAX_FILE_BYTES
    }

    fn read_at(dir: &File, owner: u64) -> io::Result<Record> {
        let name = owner_name(owner);
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::NotFound { Ok(Record::blank(owner)) } else { Err(io_failed(e)) }
        }
        let mut file = unsafe { File::from_raw_fd(fd) };
        let before = file.metadata().map_err(io_failed)?;
        if !file_meta(&before) { return Err(invalid()) }
        let mut bytes = Vec::new();
        (&mut file).take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).map_err(io_failed)?;
        let after = file.metadata().map_err(io_failed)?;
        if !file_meta(&after) || bytes.len() as u64 != before.len()
            || (before.dev(), before.ino(), before.len(), before.mtime(), before.mtime_nsec())
                != (after.dev(), after.ino(), after.len(), after.mtime(), after.mtime_nsec())
        { return Err(invalid()) }
        Record::decode(owner, &bytes)
    }

    pub(super) fn load(owner: u64) -> io::Result<Record> {
        let Some(dir) = locked(false, false)? else { return Ok(Record::blank(owner)) };
        read_at(&dir, owner)
    }

    // The exclusively created temporary belongs only to this operation.
    // It is never a predictable overwrite target, never a user file.
    struct Pending<'a> {
        dir: &'a File,
        name: CString,
        kept: bool,
    }

    impl Drop for Pending<'_> {
        fn drop(&mut self) {
            if !self.kept {
                unsafe { libc::unlinkat(self.dir.as_raw_fd(), self.name.as_ptr(), 0); }
            }
        }
    }

    pub(super) fn commit(owner: u64, before: &Record, after: &Record, engine: &Engine, epoch: u64) -> io::Result<Publication> {
        let dir = locked(true, true)?.ok_or_else(invalid)?;
        publish_locked(dir, owner, before, after, engine, epoch)
    }

    fn publish_locked(dir: File, owner: u64, before: &Record, after: &Record, engine: &Engine, epoch: u64) -> io::Result<Publication> {
        if read_at(&dir, owner)? != *before { return Err(denied(io::ErrorKind::WouldBlock)) }
        let bytes = after.bytes()?;
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let tmp = CString::new(format!(".owned-{}-{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)))
            .expect("numeric filename");
        let fd = unsafe { libc::openat(dir.as_raw_fd(), tmp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::mode_t) };
        if fd < 0 { return Err(io_failed(io::Error::last_os_error())) }
        let mut pending = Pending { dir: &dir, name: tmp, kept: false };
        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(&bytes).map_err(io_failed)?;
        file.sync_all().map_err(io_failed)?;
        if !file_meta(&file.metadata().map_err(io_failed)?) { return Err(invalid()) }
        drop(file);
        // Re-read even under the cooperative directory lock before publishing.
        // The cache lock is held only over the actual atomic rename, not IO
        // preparation/readback; hot snapshot uses try_lock, never waits.
        if read_at(&dir, owner)? != *before { return Err(denied(io::ErrorKind::WouldBlock)) }
        let target = owner_name(owner);
        {
            let cache = engine.cache.lock().map_err(|_| denied(io::ErrorKind::Other))?;
            if !cache.matches(owner, epoch) || !matches!(&cache.phase, Phase::Saving) {
                return Err(denied(io::ErrorKind::WouldBlock))
            }
            if unsafe { libc::renameat(dir.as_raw_fd(), pending.name.as_ptr(), dir.as_raw_fd(), target.as_ptr()) } != 0 {
                return Err(io_failed(io::Error::last_os_error()))
            }
            pending.kept = true;
        }
        Ok(finish_published(after, || dir.sync_all().map_err(io_failed), || read_at(&dir, owner)))
    }

    #[cfg(test)]
    #[test]
    fn m30f_quick_chat_native_before_rename_rejects_aba_without_replacing_record() {
        use std::os::unix::fs::PermissionsExt;

        // Use the real pin/no-follow + mkdir + flock path, never the default
        // store location, logged-in owner, shared worker or real preferences.
        let temp = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir().unwrap();
        let engine = Engine::default();
        let arm = |owner| {
            let mut cache = engine.cache.lock().unwrap();
            cache.select(owner);
            cache.phase = Phase::Saving;
            cache.epoch
        };
        let publish = |before: &Record, after: &Record, epoch| {
            let locked = locked_under(temp.path(), true, true).unwrap().unwrap();
            publish_locked(locked, 17, before, after, &engine, epoch)
        };
        let edit = |before: &Record, epoch, text: &str| {
            let view = before.snapshot(epoch, i18n::Lang::English);
            let mut next = view.clone();
            next.slots[7] = text.to_owned();
            before.edited(&view, &next).unwrap().unwrap()
        };
        let blank = Record::blank(17);
        let old_epoch = arm(17);
        let first = edit(&blank, old_epoch, "first fixture");
        assert!(matches!(publish(&blank, &first, old_epoch), Ok(Publication::Verified(r)) if r == first));
        let dir = temp.path().join("aurora").join("quick-chat");
        let path = dir.join("17.json");
        let evidence = || (fs::metadata(&path).unwrap().ino(), fs::read(&path).unwrap());
        let original = evidence();
        arm(29);
        let new_epoch = arm(17);
        assert_ne!(old_epoch, new_epoch);
        let second = edit(&first, new_epoch, "second fixture");

        // Same account and same on-disk record after ABA, but the cached
        // gesture is not current. Temp bytes may stage; rename may not occur.
        let expect_refusal = |result: io::Result<Publication>| match result {
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::WouldBlock),
            Ok(_) => panic!("a stale scope or before-image cannot publish"),
        };
        expect_refusal(publish(&first, &second, old_epoch));
        assert_eq!(evidence(), original, "no rename or bytes changed");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "failed temp retired");
        assert!(matches!(publish(&first, &second, new_epoch), Ok(Publication::Verified(r)) if r == second));
        let delivered = evidence();
        let record = Record::decode(17, &delivered.1).unwrap();
        assert!(record == second && record.revision == 2);
        // A duplicate explicit call against the retired revision cannot
        // install the same bytes again under a different inode.
        expect_refusal(publish(&first, &second, new_epoch));
        assert_eq!(evidence(), delivered);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }


    #[cfg(test)]
    #[test]
    fn m46t_visual_blank_eighth_native_publish_and_reload() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir().unwrap();
        let engine = Engine::default();
        let language = i18n::Lang::English;
        let prepare = |phrase: &str| {
            let mut cache = engine.cache.lock().unwrap();
            let before = cache.ready(language).unwrap();
            let mut after = before.clone();
            after.slots[7] = phrase.into();
            let (base, desired, epoch) = cache.prepare_save(17, &before, &after, language).unwrap();
            (base, desired.unwrap(), epoch)
        };
        let publish = |base: &Record, expected: &Record, epoch| {
            let dir = locked_under(temp.path(), true, true).unwrap().unwrap();
            match publish_locked(dir, 17, base, expected, &engine, epoch).unwrap() {
                Publication::Verified(verified) => {
                    assert!(verified == *expected);
                    engine.cache.lock().unwrap().phase = Phase::Ready(verified);
                }
                _ => panic!("synthetic publication must verify"),
            }
        };
        {
            let mut cache = engine.cache.lock().unwrap();
            cache.select(17);
            cache.phase = Phase::Ready(Record::blank(17));
        }
        let (base, custom, epoch) = prepare("synthetic initial eighth");
        publish(&base, &custom, epoch);
        let (base, fixed, epoch) = prepare("\u{200B}");
        publish(&base, &fixed, epoch);
        let dir = locked_under(temp.path(), false, false).unwrap().unwrap();
        let reopened = read_at(&dir, 17).unwrap();
        assert_eq!(reopened.revision, 2);
        assert!(reopened.raw[7].is_empty());
        assert_eq!(reopened.snapshot(epoch, language).slots[7], default_for(7, language));
    }

    // Durable confirmation only: pin and lock the existing directory,
    // synchronize it, and read the exact record. Never create or rename.
    pub(super) fn confirm(owner: u64) -> io::Result<Record> {
        let dir = locked(false, false)?.ok_or_else(invalid)?;
        dir.sync_all().map_err(io_failed)?;
        read_at(&dir,owner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn w53_quick_chat_publication_stage_preserves_exact_post_rename_status() {
        use std::cell::Cell;
        let base=Record::blank(17);
        let before=base.snapshot(1,i18n::Lang::English);
        let mut desired=before.clone(); desired.slots[7]="synthetic fixture".into();
        let expected=base.edited(&before,&desired).unwrap().unwrap();
        let reads=Cell::new(0);
        assert!(matches!(finish_published(&expected,||Err(denied(io::ErrorKind::Other)),||{
            reads.set(reads.get()+1); Ok(expected.clone())
        }),Publication::Uncertain));
        assert_eq!(reads.get(),0);
        assert!(matches!(finish_published(&expected,||Ok(()),||Err(denied(io::ErrorKind::Other))),Publication::Uncertain));
        assert!(matches!(finish_published(&expected,||Ok(()),||Ok(expected.clone())),Publication::Verified(r) if r==expected));
        assert!(matches!(finish_published(&expected,||Ok(()),||Ok(base.clone())),Publication::Replaced(r) if r==base));
    }

    #[test]
    fn w50_quick_chat_private_schema_revision_owner_and_unknown_retention() {
        let raw = json!({"owner":17,"controller_chat_radial_menu_option_0":"synthetic你好 👋",
            "controller_chat_radial_menu_option_1":"#ChatRadialMenu_Option1","future":{"keep":7}});
        let old = Record::decode(17, &serde_json::to_vec(&raw).unwrap()).unwrap();
        assert!(Record::decode(29, &serde_json::to_vec(&raw).unwrap()).is_err());
        let unowned = json!({"controller_chat_radial_menu_option_0":"synthetic"});
        assert!(Record::decode(17, &serde_json::to_vec(&unowned).unwrap()).is_err());
        let before = old.snapshot(4, i18n::Lang::English);
        assert_eq!(before.slots[0], "synthetic你好 👋");
        assert_eq!(before.slots[1], default_for(1, i18n::Lang::English));
        let mut edit = before.clone();
        edit.slots[0].clear();
        edit.slots[2] = "synthetic #literal".into();
        let next = old.edited(&before, &edit).unwrap().unwrap();
        let bytes = next.bytes().unwrap();
        let wire: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(wire["future"]["keep"], 7);
        assert_eq!(wire["slots"][0], "");
        assert!(wire.get(OLD_KEYS[0]).is_none());
        let again = Record::decode(17, &bytes).unwrap();
        assert!(again == next);
        let english = again.snapshot(4, i18n::Lang::English);
        let chinese = again.snapshot(4, i18n::Lang::SimplifiedChinese);
        assert_eq!(english.slots[0], default_for(0, i18n::Lang::English));
        assert_eq!(chinese.slots[0], default_for(0, i18n::Lang::SimplifiedChinese));
        assert_eq!(english.slots[2], "synthetic #literal");
        assert_eq!(chinese.slots[2], english.slots[2]);
        assert!(again.edited(&before, &edit).is_err());
        let foreign = Record::blank(29).snapshot(4, i18n::Lang::English);
        assert!(again.edited(&english, &foreign).is_err());
        let mut third = english.clone();
        third.slots[2] = "\ninvalid".into();
        assert!(again.edited(&english, &third).is_err());
        assert!(again.edited(&english, &english).unwrap().is_none());
    }

    #[test]
    fn w52_quick_chat_noop_save_verifies_current_owner_revision() {
        let base = Record::blank(17);
        let before = base.snapshot(3, i18n::Lang::English);
        assert!(base.edited(&before, &before).unwrap().is_none());
        let verified = verify_unchanged(&base, |owner| {
            assert_eq!(owner, 17);
            Ok(base.clone())
        })
        .unwrap();
        assert!(verified == base);

        // An independent writer can restore the same text at a new revision.
        let mut custom = before.clone();
        custom.slots[2] = "\u{5408}\u{6210}\u{5019}\u{9009} \u{1f469}\u{200d}\u{1f4bb}".into();
        let next = base.edited(&before, &custom).unwrap().unwrap();
        let visible = next.snapshot(3, i18n::Lang::English);
        let mut reset = visible.clone();
        reset.slots[2].clear();
        let newer = next.edited(&visible, &reset).unwrap().unwrap();
        assert_eq!(before.slots, newer.snapshot(3, i18n::Lang::English).slots);

        let disagreed = match verify_unchanged(&base, |_| Ok(newer)) {
            Err(error) => error.kind(),
            Ok(_) => panic!("stale snapshot was accepted"),
        };
        assert_eq!(disagreed, io::ErrorKind::WouldBlock);
        assert!(verify_unchanged(&base, |_| Ok(Record::blank(29))).is_err());
        assert!(verify_unchanged(&base, |_| Err(denied(io::ErrorKind::InvalidData))).is_err());
    }

    #[test]
    fn w52_quick_chat_duplicate_mixed_phrases_keep_independent_ordered_slots() {
        let language = i18n::Lang::English;
        let record = Record::blank(17);
        let blank = record.snapshot(6, language);
        assert_eq!(blank.slots, defaults(language));

        // Equal text is not the identity of a row. Insert out of order.
        let mixed = "synthetic \u{5408}\u{6210}\u{1f469}\u{200d}\u{1f4bb} e\u{301}";
        let mut edit = blank.clone();
        edit.slots[6] = mixed.into();
        edit.slots[1] = mixed.into();
        let edited = record.edited(&blank, &edit).unwrap().unwrap();
        for i in 0..SLOT_COUNT {
            assert_eq!(edited.raw[i], if i == 1 || i == 6 { mixed } else { "" });
        }
        let wire = edited.bytes().unwrap();
        assert!(Record::decode(29, &wire).is_err(), "equal phrases grant no foreign-owner access");
        let readback = Record::decode(17, &wire).unwrap();
        let visible = readback.snapshot(6, language);
        let mut clear = visible.clone();
        clear.slots[1].clear();
        let cleared = readback.edited(&visible, &clear).unwrap().unwrap();
        let switched = cleared.snapshot(6, i18n::Lang::SimplifiedChinese);
        assert_eq!(switched.slots[1], default_for(1, i18n::Lang::SimplifiedChinese));
        assert_eq!(switched.slots[6], mixed);
        assert!(cleared.edited(&visible, &clear).is_err(), "a stale draft cannot clear again");
    }

    #[test]
    fn w52_quick_chat_last_numbered_slot_mixed_phrase_round_trips_and_clears() {
        let language = i18n::Lang::SimplifiedChinese;
        let record = Record::blank(17);
        let last = SLOT_COUNT - 1;
        let before = record.snapshot(6, language);
        let unit = "\u{5408}\u{6210}\u{1f469}\u{200d}\u{1f4bb}e\u{301}\u{6587}";
        let long = unit.repeat(MAX_SLOT_SCALARS / unit.chars().count());
        assert_eq!(long.chars().count(), MAX_SLOT_SCALARS);
        let mut added = before.clone();
        added.slots[last - 1] = "synthetic previous slot".into();
        added.slots[last] = long.clone();
        let added = record.edited(&before, &added).unwrap().unwrap();
        let visible = added.snapshot(6, language);
        assert_eq!(visible.slots[last], long);

        // Edit at the scalar boundary without splitting the final sequence.
        let replacement = long.replacen("\u{1f4bb}", "\u{1f680}", 1);
        assert_ne!(replacement, long);
        let mut edited = visible.clone();
        edited.slots[last] = replacement.clone();
        let edited = added.edited(&visible, &edited).unwrap().unwrap();
        let wire = edited.bytes().unwrap();
        let reopened = Record::decode(17, &wire).unwrap();
        let saved = reopened.snapshot(6, language);
        assert_eq!(saved.slots[last], replacement);

        // A caller can preview a reordering on a clone and discard it.
        let mut draft = saved.clone();
        draft.slots.swap(last - 1, last);
        assert_ne!(draft.slots, saved.slots);
        drop(draft);
        assert_eq!(reopened.snapshot(6, language), saved);
        assert_eq!(reopened.bytes().unwrap(), wire);

        let mut cleared = saved.clone();
        cleared.slots[last].clear();
        let cleared = reopened.edited(&saved, &cleared).unwrap().unwrap();
        let final_visible = Record::decode(17, &cleared.bytes().unwrap()).unwrap().snapshot(6, language);
        assert_eq!(&final_visible.slots[..last], &saved.slots[..last]);
        assert_eq!(final_visible.slots[last], default_for(last, language));
    }

    #[test]
    fn m54d_same_prefix_boundary_rejects_invalid_drafts_and_reopens_exact_saved_record() {
        let owner = 17;
        let language = i18n::Lang::English;
        let locale_after = i18n::Lang::SimplifiedChinese;
        let mut cache = Cache::default();
        cache.select(owner);
        let epoch = cache.epoch;
        let prefix = format!("{} e\u{301} \u{1f469}\u{200d}\u{1f4bb}",
            "\u{1f680}".repeat(MAX_SLOT_SCALARS - 8));
        assert_eq!(prefix.chars().count(), MAX_SLOT_SCALARS - 1);
        let left = format!("{prefix}A");
        let right = format!("{prefix}B");
        let changed = format!("{prefix}C");
        assert_eq!(left.chars().count(), MAX_SLOT_SCALARS);
        let wire = json!({"owner":owner,"version":1,"revision":7,
            "slots":[left.clone(),right.clone()," \u{3000}","","","","synthetic sibling","saved eighth"],
            "future":{"keep":7}});
        let prior_bytes = serde_json::to_vec(&wire).unwrap();
        let original = Record::decode(owner, &prior_bytes).unwrap();
        cache.phase = Phase::Ready(original.clone());
        let before = cache.ready(language).unwrap();
        assert_eq!(before.slots[0], left);
        assert_eq!(before.slots[1], right);
        assert_eq!(before.slots[2], default_for(2, language));
        assert_eq!(before.slots[3], default_for(3, language));

        // Multiline, empty *lines*, tab and Unicode line breaks remain
        // invalid even beside a valid previous value. Never normalize a
        // rejected draft and accidentally clear or replace a saved row.
        for invalid in ["line one\nline two".to_owned(), "\n".into(),
            "\r\n".into(), " \t ".into(), "a\u{2028}b".into(),
            "\u{2029}".into(), format!("{left}D")] {
            let mut draft = before.clone();
            draft.slots[0] = invalid.clone();
            assert!(matches!(cache.prepare_save(owner, &before, &draft, language),
                Err(e) if e.kind() == io::ErrorKind::InvalidInput));
            assert_eq!(draft.slots[0], invalid);
            assert_eq!(cache.ready(language).unwrap(), before);
            assert_eq!(original.bytes().unwrap(), prior_bytes);
            assert!(cache.pending.is_none());
        }
        let mut cancelled = before.clone();
        cancelled.slots[0] = changed.clone();
        drop(cancelled);
        assert_eq!(cache.ready(language).unwrap(), before);
        assert!(cache.pending.is_none());

        // Exactly the final scalar changes. Neither a common prefix nor a
        // visually similar sibling is a row identity or a no-op witness.
        let mut desired = before.clone();
        desired.slots[0] = changed.clone();
        let (base, candidate, admitted_epoch) = cache.prepare_save(owner, &before, &desired, language).unwrap();
        let candidate = candidate.expect("different last scalar must be a new record");
        assert_eq!(admitted_epoch, epoch);
        assert!(base == original);
        assert_eq!(candidate.revision, 8);
        assert_eq!(candidate.raw[0], changed);
        assert_eq!(candidate.raw[1], right);
        assert_eq!(candidate.raw[2], " \u{3000}");
        // A failed sync after publication remains uncertain; do not invent
        // either a successful write or a verified rollback.
        assert!(matches!(finish_published(&candidate,
            || Err(denied(io::ErrorKind::Other)),
            || panic!("no readback after failed sync")), Publication::Uncertain));
        let receipt = SaveReceipt(Arc::new(PublicationWitness {
            owner, epoch, before: base, expected: candidate.clone(),
        }));
        cache.phase = Phase::AwaitingPublication(receipt.clone());
        let visit = VisitRead::default();
        assert!(!cache.begin_visit_read(&visit));
        assert!(matches!(cache.reconcile(&receipt, Err(denied(io::ErrorKind::Other))),
            SaveOutcome::Pending(_)));
        let confirmed_before = Record::decode(owner, &prior_bytes).unwrap();
        assert!(matches!(cache.reconcile(&receipt, Ok(confirmed_before)), SaveOutcome::NotPublished));
        assert_eq!(cache.ready(language).unwrap(), before);
        assert!(cache.begin_visit_read(&visit));
        let now = Instant::now();
        assert!(cache.queue(now));
        let Some(WorkerRequest::Load { owner: read_owner, epoch: read_epoch, generation }) =
            cache.pending.take() else { panic!("only a fresh read is queued") };
        assert_eq!((read_owner, read_epoch), (owner, epoch));
        cache.finish_load(read_owner, read_epoch, generation,
            Record::decode(owner, &prior_bytes), now);
        let reopened = cache.ready(language).unwrap();
        assert_eq!(reopened, before);
        assert!(matches!(cache.reconcile(&receipt, Ok(candidate.clone())), SaveOutcome::Conflict));
        assert_eq!(cache.ready(language).unwrap(), before);

        // An explicit fresh Save can publish the exact replacement. Other
        // rows, raw whitespace, unknown sibling data and localized empty
        // rows survive both a re-read and a subsequent whitespace reset.
        let (_, retry, _) = cache.prepare_save(owner, &reopened, &desired, language).unwrap();
        let retry = retry.unwrap();
        let bytes = retry.bytes().unwrap();
        let Publication::Verified(verified) = finish_published(&retry, || Ok(()),
            || Record::decode(owner, &bytes)) else { panic!("exact readback must verify") };
        cache.phase = Phase::Ready(verified.clone());
        let after = cache.ready(locale_after).unwrap();
        assert_eq!(after.slots[0], changed);
        assert_eq!(after.slots[1], right);
        assert_eq!(after.slots[2], default_for(2, locale_after));
        assert_eq!(after.slots[3], default_for(3, locale_after));
        assert_eq!(after.slots[6], "synthetic sibling");
        assert_eq!(after.slots[7], "saved eighth");
        assert_eq!(verified.wire["future"], wire["future"]);
        assert!(matches!(cache.prepare_save(owner, &before, &desired, language),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock));
        let mut blank = after.clone();
        blank.slots[0] = " \u{3000}".into();
        let reset = verified.edited(&after, &blank).unwrap().unwrap();
        let read = Record::decode(owner, &reset.bytes().unwrap()).unwrap();
        assert_eq!(read.raw[0], "");
        assert_eq!(read.raw[1], right);
        assert_eq!(read.raw[2], " \u{3000}");
        assert_eq!(read.snapshot(epoch, locale_after).slots[0],
            default_for(0, locale_after));
    }

    #[test]
    fn w50_quick_chat_invalid_record_never_becomes_a_default_write() {
        for raw in [
            json!({"owner":17,"version":2,"revision":1,"slots":["","","","","","","",""]}),
            json!({"owner":17,"version":1,"revision":0,"slots":["","","","","","","",""]}),
            json!({"owner":17,"version":1,"revision":1,"slots":["only one"]}),
            json!({"owner":17,"version":1,"revision":1,"slots":["bad\nline","","","","","","",""]}),
        ] {
            assert!(Record::decode(17, &serde_json::to_vec(&raw).unwrap()).is_err());
        }
        let old = Record::blank(17);
        let before = old.snapshot(1, i18n::Lang::English);
        let mut modified = before.clone();
        modified.slots[3] = "synthetic edit".into();
        let next = old.edited(&before, &modified).unwrap().unwrap();
        let changed = next.snapshot(1, i18n::Lang::English);
        let mut reset = changed.clone();
        reset.slots[3].clear();
        let reset = next.edited(&changed, &reset).unwrap().unwrap();
        let after = reset.snapshot(1, i18n::Lang::English);
        assert_eq!(before.slots, after.slots);
        assert_ne!(before, after); // value A→B→A is still a new revision
        assert!(reset.edited(&before, &modified).is_err());
    }

    #[test]
    fn m44i_quick_chat_wire_budget_refusal_keeps_before_image_and_allows_explicit_retry() {
        let owner = 17;
        let epoch = 4;
        let language = i18n::Lang::SimplifiedChinese;
        let old = "saved synthetic";
        let last = SLOT_COUNT - 1;
        // Mix English, Chinese, escaped JSON and a multi-scalar emoji.
        // An extra ASCII marker leaves the phrase valid at the scalar cap
        // but will make the serialized record exceed its separate byte cap.
        let prefix = "English \"\\\u{4e2d}\u{6587} \u{1f469}\u{200d}\u{1f4bb} e\u{301}";
        let mixed = format!("{prefix}{}", "\u{1f680}".repeat(MAX_SLOT_SCALARS - prefix.chars().count() - 1));
        let oversized = format!("{mixed}!");
        assert_eq!(oversized.chars().count(), MAX_SLOT_SCALARS);

        let mut wire = json!({"owner":17,"version":1,"revision":7,
            "slots":[old,"kept sibling","","","","","",""],"future":""});
        let mut attempted = wire.clone();
        attempted["revision"] = 8.into();
        attempted["slots"][0] = "".into();
        attempted["slots"][last] = mixed.clone().into();
        let padding = MAX_FILE_BYTES as usize - serde_json::to_vec(&attempted).unwrap().len();
        wire["future"] = "x".repeat(padding).into();
        let prior_bytes = serde_json::to_vec(&wire).unwrap();
        let record = Record::decode(owner, &prior_bytes).unwrap();
        let before = record.snapshot(epoch, language);
        let mut rejected = before.clone();
        rejected.slots[0].clear();
        rejected.slots[last] = oversized.clone();
        let candidate = record.edited(&before, &rejected).unwrap().unwrap();
        assert_eq!(serde_json::to_vec(&candidate.wire).unwrap().len(), MAX_FILE_BYTES as usize + 1);
        assert!(matches!(candidate.bytes(), Err(e) if e.kind() == io::ErrorKind::InvalidData), "oversized record must be refused");
        assert!(record.bytes().unwrap() == prior_bytes, "confirmed before-image changed");
        assert_eq!(record.snapshot(epoch, language).slots[0], old);
        assert_eq!(rejected.slots[last], oversized);

        // Cancelling a draft returns to the last confirmed visible list. A
        // fresh read of exactly that owner/revision also permits a deliberate
        // retry of the retained edit, after removing only the ASCII marker.
        let saved = verify_unchanged(&record, |current_owner| Record::decode(current_owner, &prior_bytes)).unwrap();
        let mut retry = rejected.clone();
        retry.slots[last].pop();
        assert_eq!(retry.slots[last], mixed);
        let next = saved.edited(&before, &retry).unwrap().unwrap();
        let bytes = next.bytes().unwrap();
        assert_eq!(bytes.len(), MAX_FILE_BYTES as usize);
        assert_eq!(next.revision, 8);
        let reopened = Record::decode(owner, &bytes).unwrap();
        assert!(reopened == next);
        assert!(reopened.wire["future"] == wire["future"], "extension field changed");
        assert!(reopened.edited(&before, &retry).is_err(), "a stale retry cannot publish twice");
        let chinese = reopened.snapshot(epoch, language);
        let english = reopened.snapshot(epoch, i18n::Lang::English);
        assert_eq!(chinese.slots[0], default_for(0, language));
        assert_eq!(english.slots[0], default_for(0, i18n::Lang::English));
        assert_eq!(chinese.slots[1], "kept sibling");
        assert_eq!(chinese.slots[last], mixed);
        assert_eq!(english.slots[last], mixed);
    }

    #[test]
    fn m46t_visual_blank_eighth_save_round_trips_localized_default() {
        use std::io::{Read, Seek, Write};

        let language = i18n::Lang::English;
        let wire = json!({"owner":17,"version":1,"revision":7,
            "slots":["\u{200B}","","","","","","e\u{301} 👩\u{200D}💻","saved eighth"],
            "future":{"keep":7}});
        let bytes = serde_json::to_vec(&wire).unwrap();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bytes).unwrap();
        let readback = |file: &mut std::fs::File| {
            let mut bytes = Vec::new();
            file.rewind().unwrap();
            file.read_to_end(&mut bytes).unwrap();
            Record::decode(17, &bytes).unwrap()
        };
        let base = readback(&mut file);
        let mut cache = Cache::default();
        cache.select(17);
        cache.phase = Phase::Ready(base.clone());
        let before = cache.ready(language).unwrap();
        let mut after = before.clone();
        after.slots[7] = " \u{200B}\u{3000}".into();
        assert!(readback(&mut file) == base, "editing and cancel do not publish");
        assert_eq!(before.slots[7], "saved eighth");
        assert!(matches!(cache.prepare_save(29, &before, &after, language), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
        let (_, desired, epoch) = cache.prepare_save(17, &before, &after, language).unwrap();
        let desired = desired.unwrap();
        let bytes = desired.bytes().unwrap();
        file.rewind().unwrap();
        file.set_len(0).unwrap();
        file.write_all(&bytes).unwrap();
        file.sync_all().unwrap();
        let published = finish_published(&desired, || Ok(()), || Ok(readback(&mut file)));
        let Publication::Verified(verified) = published else { panic!("exact readback must verify") };
        cache.phase = Phase::Ready(verified.clone());
        let shown = cache.ready(language).unwrap();
        assert_eq!(shown, verified.snapshot(epoch, language));
        assert_eq!(shown.slots[7], default_for(7, language), "new visual blank must reset its numbered slot");
        assert_eq!(shown.slots[..7], before.slots[..7]);
        assert_eq!(shown.slots[0], "\u{200B}", "existing legacy bytes are not normalized on read");
        assert_eq!(verified.wire["future"], wire["future"]);
        assert_eq!(verified.revision, 8);
        assert!(verified.raw[7].is_empty());
        assert_eq!(verified.snapshot(epoch, i18n::Lang::SimplifiedChinese).slots[7],
            default_for(7, i18n::Lang::SimplifiedChinese));
        assert!(matches!(cache.prepare_save(17, &before, &after, language), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
        assert!(Record::decode(29, &bytes).is_err());
    }

    #[test]
    fn m46t_visual_blank_keeps_legacy_permutations_and_visible_unicode() {
        let language = i18n::Lang::English;
        let wire = json!({"owner":17,"controller_chat_radial_menu_option_0":"\u{200B}",
            "controller_chat_radial_menu_option_6":"same","controller_chat_radial_menu_option_7":"same"});
        let base = Record::decode(17, &serde_json::to_vec(&wire).unwrap()).unwrap();
        let before = base.snapshot(1, language);
        let mut duplicate = before.clone();
        duplicate.slots.swap(6, 7);
        assert!(base.edited(&before, &duplicate).unwrap().is_none());
        let mut reorder = before.clone();
        reorder.slots.swap(0, 7);
        let next = base.edited(&before, &reorder).unwrap().unwrap();
        assert_eq!(next.snapshot(1, language).slots, reorder.slots);
        for value in ["e\u{301} 👩\u{200D}💻", "a\u{200B}b"] {
            let mut edit = before.clone();
            edit.slots[7] = value.into();
            let next = base.edited(&before, &edit).unwrap().unwrap();
            assert_eq!(Record::decode(17, &next.bytes().unwrap()).unwrap().snapshot(1, language).slots[7], value);
        }
        for value in ["\n\u{200B}".to_owned(), "\u{200B}".repeat(MAX_SLOT_SCALARS + 1)] {
            let mut invalid = before.clone();
            invalid.slots[7] = value;
            assert!(matches!(base.edited(&before, &invalid), Err(e) if e.kind() == io::ErrorKind::InvalidInput));
        }
        let defaults = Record::blank(17);
        let before = defaults.snapshot(1, language);
        let mut edit = before.clone();
        edit.slots[7] = "\u{200B}".into();
        assert!(defaults.edited(&before, &edit).unwrap().is_none(), "already-default reset must not write");
    }

    #[test]
    fn m49u_swap_keeps_literal_matching_last_default_across_locale() {
        let owner = 17;
        let en = i18n::Lang::English;
        let zh = i18n::Lang::SimplifiedChinese;
        let last = SLOT_COUNT - 1;
        let original = Record::blank(owner);
        let mut cache = Cache::default();
        cache.select(owner);
        let epoch = cache.epoch;
        let blank = original.snapshot(epoch, en);
        let literal = default_for(last, en);
        assert_ne!(literal, default_for(last, zh));
        assert_ne!(literal, default_for(0, en));
        let unit = "\u{5408}\u{6210}\u{1f469}\u{200d}\u{1f4bb}e\u{301}\u{6587}";
        let long = unit.repeat(MAX_SLOT_SCALARS / unit.chars().count());
        assert_eq!(long.chars().count(), MAX_SLOT_SCALARS);
        let mut add = blank.clone();
        add.slots[0] = literal.clone();
        add.slots[last] = long.clone();
        let initial = original.edited(&blank, &add).unwrap().unwrap();
        let initial_bytes = initial.bytes().unwrap();
        cache.phase = Phase::Ready(initial.clone());
        let before = cache.ready(en).unwrap();

        let mut cancelled = before.clone();
        cancelled.slots.swap(0, last);
        assert_ne!(cancelled, before);
        drop(cancelled);
        assert_eq!(cache.ready(en).unwrap(), before);
        assert_eq!(initial.bytes().unwrap(), initial_bytes);
        assert!(cache.pending.is_none(), "dropping a preview queues no operation");

        let mut swapped = before.clone();
        swapped.slots.swap(0, last);
        let (unchanged, desired, admitted_epoch) =
            cache.prepare_save(owner, &before, &swapped, en).unwrap();
        let desired = desired.unwrap();
        assert!(unchanged == initial);
        assert_eq!(admitted_epoch, epoch);
        let persisted = desired.bytes().unwrap();
        let observed = Record::decode(owner, &persisted).unwrap();
        let Publication::Verified(confirmed) = finish_published(&desired, || Ok(()), || Ok(observed)) else {
            panic!("exact readback must verify");
        };
        cache.phase = Phase::Ready(confirmed.clone());
        let reopened = cache.ready(zh).unwrap();
        assert_eq!(reopened.slots[0], long);
        assert_eq!(reopened.slots[last], literal, "a moved literal must not become a translatable default");
        assert_eq!(reopened.slots[1..last], defaults(zh)[1..last]);
        assert!(matches!(cache.prepare_save(owner, &before, &swapped, en),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock));

        // Explicitly clear the remaining two custom rows, one edit at a time.
        let mut clear_last = reopened.clone();
        clear_last.slots[last].clear();
        let cleared_last = confirmed.edited(&reopened, &clear_last).unwrap().unwrap();
        let after_last = cleared_last.snapshot(epoch, zh);
        assert_eq!(after_last.slots[last], default_for(last, zh));
        let mut clear_first = after_last.clone();
        clear_first.slots[0].clear();
        let defaults_again = cleared_last.edited(&after_last, &clear_first).unwrap().unwrap();
        let blank = defaults_again.snapshot(epoch, zh);
        assert_eq!(blank.slots, defaults(zh));
        let mut readd = blank.clone();
        readd.slots[last] = "new synthetic phrase".into();
        let new = defaults_again.edited(&blank, &readd).unwrap().unwrap();
        assert_eq!(Record::decode(owner, &new.bytes().unwrap()).unwrap().snapshot(epoch, en).slots[last],
            "new synthetic phrase");
    }


    #[test]
    fn m56k_cancel_boundary_then_neighbor_save_reopens_only_new_numbered_slot() {
        use std::io::{Read, Seek, Write};
        let owner=17;
        let en=i18n::Lang::English;
        let zh=i18n::Lang::SimplifiedChinese;
        let prefix="合成 👩\u{200d}💻 e\u{301} ";
        let boundary=format!("{prefix}{}","界".repeat(MAX_SLOT_SCALARS-prefix.chars().count()));
        assert_eq!(boundary.chars().count(), MAX_SLOT_SCALARS);
        let wire=json!({"owner":owner,"version":1,"revision":7,
             "slots":["first","second","","","","","","kept last"],"future":{"keep":1}});
        let prior=serde_json::to_vec(&wire).unwrap();
        let mut file=tempfile::tempfile().unwrap();
        file.write_all(&prior).unwrap();
        let read=|f:&mut std::fs::File|{
            let mut bytes=Vec::new(); f.rewind().unwrap(); f.read_to_end(&mut bytes).unwrap(); bytes
        };
        let mut cache=Cache::default();
        cache.select(owner);
        cache.phase=Phase::Ready(Record::decode(owner,&read(&mut file)).unwrap());
        let before=cache.ready(en).unwrap();
        let mut cancelled=before.clone();
        cancelled.slots[0]=boundary.clone();
        assert!(valid(&cancelled.slots[0]));
        drop(cancelled);
        assert_eq!(read(&mut file), prior);
        assert_eq!(cache.ready(en).unwrap(),before);
        assert!(cache.pending.is_none());

        // Reopen the adjacent numbered field via a new read witness.
        let visit=VisitRead::default();
        assert!(cache.begin_visit_read(&visit));
        assert!(cache.ready(en).is_none());
        let now=Instant::now();
        assert!(cache.queue(now));
        let Some(WorkerRequest::Load{owner:read_owner,epoch,generation})=cache.pending.take()
            else {panic!("fresh load expected")};
        cache.finish_load(read_owner,epoch,generation,Record::decode(owner,&read(&mut file)),now);
        let fresh=cache.ready(zh).unwrap();
        let mut too_long=fresh.clone();
        too_long.slots[1]=format!("{boundary}!");
        assert!(matches!(cache.prepare_save(owner,&fresh,&too_long,zh),
            Err(e) if e.kind()==io::ErrorKind::InvalidInput));
        assert_eq!(read(&mut file),prior);
        assert_eq!(cache.ready(zh).unwrap(),fresh);

        let mut chosen=fresh.clone();
        chosen.slots[1]=boundary.clone();
        let (_, candidate, _)=cache.prepare_save(owner,&fresh,&chosen,zh).unwrap();
        let candidate=candidate.unwrap();
        assert_eq!(candidate.raw[0],"first");
        assert_eq!(candidate.raw[1],boundary);
        assert_eq!(candidate.wire["future"],wire["future"]);
        let bytes=candidate.bytes().unwrap();
        file.rewind().unwrap();file.set_len(0).unwrap();file.write_all(&bytes).unwrap();file.sync_all().unwrap();
        let Publication::Verified(record)=finish_published(&candidate,||Ok(()),
            ||Record::decode(owner,&read(&mut file))) else {panic!("exact readback expected")};
        cache.phase=Phase::Ready(record.clone());
        let opened=cache.ready(en).unwrap();
        assert_eq!(opened.slots[0],"first");
        assert_eq!(opened.slots[1],boundary);
        assert_eq!(opened.slots[7],"kept last");
        assert_eq!(opened.slots[2],default_for(2,en));
        assert!(matches!(cache.prepare_save(owner,&fresh,&chosen,zh),
            Err(e) if e.kind()==io::ErrorKind::WouldBlock));
        assert_eq!(read(&mut file),bytes);
    }
}
