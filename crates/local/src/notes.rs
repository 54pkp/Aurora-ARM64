//! Local Game Mode "Game Notes" persistence.
//!
//! Stores per-account (`steam_id: u64`), per-game (`app_id: u32`) notes strictly
//! under Aurora's own local data root (`<root>/notes/<steam_id>/<app_id>.json`).
//! Never reads or modifies any Steam installation directory or files.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Current on-disk JSON schema version.
pub const NOTES_SCHEMA_VERSION: u32 = 1;
/// Maximum number of notes allowed per `(steam_id, app_id)`.
pub const MAX_NOTES_PER_GAME: usize = 64;
/// Maximum UTF-8 byte length of a note title.
pub const MAX_TITLE_BYTES: usize = 200;
/// Maximum UTF-8 byte length of a note body (64 KiB).
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Maximum JSON file size read from disk (5 MiB) to prevent runaway memory use.
pub const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum NotesError {
    #[error("local data root is unavailable")]
    UnavailableRoot,
    #[error("invalid steam_id or app_id (steam_id={steam_id}, app_id={app_id})")]
    InvalidKey { steam_id: u64, app_id: u32 },
    #[error("unsupported notes schema version {0}")]
    UnsupportedVersion(u32),
    #[error("invalid or duplicate note identity {0}")]
    InvalidNoteId(u64),
    #[error("note id range exhausted")]
    IdExhausted,
    #[error("note {0} not found")]
    NoteNotFound(u64),
    #[error("note limit reached (max {max} notes per game)")]
    TooManyNotes { max: usize },
    #[error("note title exceeds limit ({len} bytes, max {max})")]
    TitleTooLong { len: usize, max: usize },
    #[error("note body exceeds limit ({len} bytes, max {max})")]
    BodyTooLong { len: usize, max: usize },
    #[error("notes file {path} exceeds size limit ({size} bytes, max {max})")]
    FileTooLarge { path: PathBuf, size: u64, max: u64 },
    #[error("notes file {path} identity mismatch: expected ({expected_steam_id}, {expected_app_id}), found ({found_steam_id}, {found_app_id})")]
    IdentityMismatch {
        path: PathBuf,
        expected_steam_id: u64,
        expected_app_id: u32,
        found_steam_id: u64,
        found_app_id: u32,
    },
    #[error("refusing unsafe or symlinked path: {0}")]
    UnsafePath(PathBuf),
    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("corrupt notes file at {path}: {source}")]
    Corrupt {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

pub type Result<T> = std::result::Result<T, NotesError>;

fn default_version() -> u32 {
    NOTES_SCHEMA_VERSION
}

fn default_next_id() -> u64 {
    1
}

/// A single Game Mode note belonging to a `(steam_id, app_id)` pair.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NoteEntry {
    pub id: u64,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub pinned: bool,
    pub created_at: u64,
    pub updated_at: u64,
}

/// All notes persisted for one `(steam_id, app_id)`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GameNotes {
    #[serde(default = "default_version")]
    pub version: u32,
    pub steam_id: u64,
    pub app_id: u32,
    #[serde(default = "default_next_id")]
    pub next_id: u64,
    #[serde(default)]
    pub notes: Vec<NoteEntry>,
}

impl GameNotes {
    /// Construct an empty notes collection for `(steam_id, app_id)`.
    pub fn empty(steam_id: u64, app_id: u32) -> Self {
        Self {
            version: NOTES_SCHEMA_VERSION,
            steam_id,
            app_id,
            next_id: 1,
            notes: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.notes.is_empty()
    }

    pub fn len(&self) -> usize {
        self.notes.len()
    }

    pub fn get(&self, note_id: u64) -> Option<&NoteEntry> {
        self.notes.iter().find(|n| n.id == note_id)
    }

    /// Return notes with pinned items first, preserving relative order within
    /// the pinned and unpinned sections.
    pub fn sorted_notes(&self) -> Vec<&NoteEntry> {
        let mut pinned = Vec::new();
        let mut unpinned = Vec::new();
        for note in &self.notes {
            if note.pinned {
                pinned.push(note);
            } else {
                unpinned.push(note);
            }
        }
        pinned.extend(unpinned);
        pinned
    }

    /// Partition `self.notes` in place so pinned notes always precede unpinned
    /// notes while preserving relative order within each section.
    pub fn normalize_order(&mut self) {
        self.notes.sort_by_key(|n| !n.pinned);
    }

    fn normalize_next_id(&mut self) {
        let min_next = self
            .notes
            .iter()
            .map(|n| n.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        if self.next_id < min_next {
            self.next_id = min_next;
        }
        if self.next_id == 0 {
            self.next_id = 1;
        }
    }
}

/// Persistent local store for Game Mode notes under `<root>/notes/<steam_id>/<app_id>.json`.
#[derive(Debug, Clone)]
pub struct NotesStore {
    root: PathBuf,
}

impl NotesStore {
    /// Create a store rooted at `root`. Notes are written under `<root>/notes/`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Create a store under Aurora's default local data directory.
    pub fn default_store() -> Result<Self> {
        let dirs = crate::dirs().ok_or(NotesError::UnavailableRoot)?;
        Ok(Self::new(dirs.data_local_dir()))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn notes_dir(&self) -> PathBuf {
        self.root.join("notes")
    }

    pub fn account_dir(&self, steam_id: u64) -> PathBuf {
        self.notes_dir().join(steam_id.to_string())
    }

    pub fn game_path(&self, steam_id: u64, app_id: u32) -> PathBuf {
        self.account_dir(steam_id).join(format!("{app_id}.json"))
    }

    /// Load notes for `(steam_id, app_id)`.
    ///
    /// Missing files return an empty `GameNotes`. Corrupt JSON or unsafe paths
    /// return a clear error without panicking or modifying the file.
    pub fn load(&self, steam_id: u64, app_id: u32) -> Result<GameNotes> {
        validate_key(steam_id, app_id)?;
        let path = self.game_path(steam_id, app_id);
        self.check_existing_ancestors(steam_id)?;

        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(GameNotes::empty(steam_id, app_id));
            }
            Err(source) => return Err(NotesError::Io { path, source }),
        };
        if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
            return Err(NotesError::UnsafePath(path));
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(NotesError::FileTooLarge {
                path,
                size: meta.len(),
                max: MAX_FILE_BYTES,
            });
        }

        let file = File::open(&path).map_err(|source| NotesError::Io {
            path: path.clone(),
            source,
        })?;
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|source| NotesError::Io {
                path: path.clone(),
                source,
            })?;
        if (bytes.len() as u64) > MAX_FILE_BYTES {
            return Err(NotesError::FileTooLarge {
                path,
                size: bytes.len() as u64,
                max: MAX_FILE_BYTES,
            });
        }
        let mut loaded: GameNotes =
            serde_json::from_slice(&bytes).map_err(|source| NotesError::Corrupt {
                path: path.clone(),
                source,
            })?;

        if loaded.steam_id != steam_id || loaded.app_id != app_id {
            return Err(NotesError::IdentityMismatch {
                path,
                expected_steam_id: steam_id,
                expected_app_id: app_id,
                found_steam_id: loaded.steam_id,
                found_app_id: loaded.app_id,
            });
        }

        validate_game_notes(&loaded)?;
        loaded.normalize_next_id();
        loaded.normalize_order();
        Ok(loaded)
    }

    /// Load notes for `(steam_id, app_id)`, quarantining a corrupt JSON file to
    /// `<app_id>.json.corrupt.<stamp>` so the caller can recover cleanly without
    /// silently discarding the damaged bytes.
    pub fn load_or_recover(&self, steam_id: u64, app_id: u32) -> Result<(GameNotes, Option<PathBuf>)> {
        match self.load(steam_id, app_id) {
            Ok(notes) => Ok((notes, None)),
            Err(NotesError::Corrupt { path, .. }) => {
                let backup = quarantine_corrupt_file(&path)?;
                Ok((GameNotes::empty(steam_id, app_id), Some(backup)))
            }
            Err(err) => Err(err),
        }
    }

    /// Atomically persist `game_notes` to `<root>/notes/<steam_id>/<app_id>.json`.
    pub fn save(&self, game_notes: &GameNotes) -> Result<()> {
        validate_key(game_notes.steam_id, game_notes.app_id)?;
        validate_game_notes(game_notes)?;

        let notes_dir = self.notes_dir();
        let account_dir = self.account_dir(game_notes.steam_id);
        let path = self.game_path(game_notes.steam_id, game_notes.app_id);

        self.check_existing_ancestors(game_notes.steam_id)?;
        fs::create_dir_all(&account_dir).map_err(|source| NotesError::Io {
            path: account_dir.clone(),
            source,
        })?;
        ensure_safe_dir(&notes_dir)?;
        ensure_safe_dir(&account_dir)?;

        if let Ok(meta) = fs::symlink_metadata(&path) {
            if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
                return Err(NotesError::UnsafePath(path));
            }
        }

        let bytes = serde_json::to_vec_pretty(game_notes).map_err(|source| NotesError::Corrupt {
            path: path.clone(),
            source,
        })?;
        if (bytes.len() as u64) > MAX_FILE_BYTES {
            return Err(NotesError::FileTooLarge {
                path,
                size: bytes.len() as u64,
                max: MAX_FILE_BYTES,
            });
        }

        write_json_atomic(&path, &bytes)
    }

    /// List all `app_id`s that have a saved notes file for `steam_id`.
    pub fn list_games(&self, steam_id: u64) -> Result<Vec<u32>> {
        if steam_id == 0 {
            return Err(NotesError::InvalidKey {
                steam_id,
                app_id: 0,
            });
        }
        self.check_existing_ancestors(steam_id)?;
        let dir = self.account_dir(steam_id);
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(NotesError::Io { path: dir, source }),
        };

        let mut app_ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| NotesError::Io {
                path: dir.clone(),
                source,
            })?;
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some(stem) = name.strip_suffix(".json") else {
                continue;
            };
            if let Ok(app_id) = stem.parse::<u32>() {
                if app_id != 0 && app_id.to_string() == stem {
                    app_ids.push(app_id);
                }
            }
        }
        app_ids.sort_unstable();
        Ok(app_ids)
    }

    /// Create and persist a new note for `(steam_id, app_id)`.
    pub fn create_note(
        &self,
        steam_id: u64,
        app_id: u32,
        title: impl Into<String>,
        body: impl Into<String>,
    ) -> Result<NoteEntry> {
        let title = title.into();
        let body = body.into();
        validate_title(&title)?;
        validate_body(&body)?;

        let mut game_notes = self.load(steam_id, app_id)?;
        if game_notes.notes.len() >= MAX_NOTES_PER_GAME {
            return Err(NotesError::TooManyNotes {
                max: MAX_NOTES_PER_GAME,
            });
        }

        let now = now_unix_secs();
        let id = game_notes.next_id;
        if game_notes.get(id).is_some() {
            return Err(NotesError::IdExhausted);
        }
        game_notes.next_id = id.saturating_add(1);
        let entry = NoteEntry {
            id,
            title,
            body,
            pinned: false,
            created_at: now,
            updated_at: now,
        };
        game_notes.notes.push(entry.clone());
        game_notes.normalize_order();
        self.save(&game_notes)?;
        Ok(entry)
    }

    /// Update the title and/or body of an existing note and persist atomically.
    pub fn update_note(
        &self,
        steam_id: u64,
        app_id: u32,
        note_id: u64,
        title: Option<String>,
        body: Option<String>,
    ) -> Result<NoteEntry> {
        if let Some(ref t) = title {
            validate_title(t)?;
        }
        if let Some(ref b) = body {
            validate_body(b)?;
        }

        let mut game_notes = self.load(steam_id, app_id)?;
        let Some(note) = game_notes.notes.iter_mut().find(|n| n.id == note_id) else {
            return Err(NotesError::NoteNotFound(note_id));
        };
        if let Some(t) = title {
            note.title = t;
        }
        if let Some(b) = body {
            note.body = b;
        }
        note.updated_at = now_unix_secs();
        let updated = note.clone();
        self.save(&game_notes)?;
        Ok(updated)
    }

    /// Toggle the pinned state of `note_id`, re-normalizing pinned-first order.
    pub fn toggle_pinned(&self, steam_id: u64, app_id: u32, note_id: u64) -> Result<NoteEntry> {
        let mut game_notes = self.load(steam_id, app_id)?;
        let Some(note) = game_notes.notes.iter_mut().find(|n| n.id == note_id) else {
            return Err(NotesError::NoteNotFound(note_id));
        };
        note.pinned = !note.pinned;
        note.updated_at = now_unix_secs();
        let updated = note.clone();
        game_notes.normalize_order();
        self.save(&game_notes)?;
        Ok(updated)
    }

    /// Explicitly set the pinned state of `note_id`, re-normalizing pinned-first order.
    pub fn set_pinned(
        &self,
        steam_id: u64,
        app_id: u32,
        note_id: u64,
        pinned: bool,
    ) -> Result<NoteEntry> {
        let mut game_notes = self.load(steam_id, app_id)?;
        let Some(note) = game_notes.notes.iter_mut().find(|n| n.id == note_id) else {
            return Err(NotesError::NoteNotFound(note_id));
        };
        if note.pinned != pinned {
            note.pinned = pinned;
            note.updated_at = now_unix_secs();
        }
        let updated = note.clone();
        game_notes.normalize_order();
        self.save(&game_notes)?;
        Ok(updated)
    }

    /// Reorder notes according to `ordered_ids`.
    ///
    /// Unknown or duplicate IDs are ignored; any existing notes omitted from
    /// `ordered_ids` keep their relative order after the specified IDs. Pinned
    /// notes always remain ordered before unpinned notes.
    pub fn reorder_notes(
        &self,
        steam_id: u64,
        app_id: u32,
        ordered_ids: &[u64],
    ) -> Result<GameNotes> {
        let mut game_notes = self.load(steam_id, app_id)?;
        let original_order: Vec<u64> = game_notes.notes.iter().map(|n| n.id).collect();
        let mut by_id: HashMap<u64, NoteEntry> = game_notes
            .notes
            .drain(..)
            .map(|n| (n.id, n))
            .collect();

        let mut reordered = Vec::with_capacity(by_id.len());
        let mut seen = HashSet::with_capacity(ordered_ids.len());
        for &id in ordered_ids {
            if seen.insert(id) {
                if let Some(note) = by_id.remove(&id) {
                    reordered.push(note);
                }
            }
        }
        for id in original_order {
            if let Some(note) = by_id.remove(&id) {
                reordered.push(note);
            }
        }

        game_notes.notes = reordered;
        game_notes.normalize_order();
        self.save(&game_notes)?;
        Ok(game_notes)
    }

    /// Move `note_id` to `target_index` (clamped to the list length), keeping
    /// pinned notes grouped before unpinned notes.
    pub fn move_note(
        &self,
        steam_id: u64,
        app_id: u32,
        note_id: u64,
        target_index: usize,
    ) -> Result<GameNotes> {
        let mut game_notes = self.load(steam_id, app_id)?;
        let Some(pos) = game_notes.notes.iter().position(|n| n.id == note_id) else {
            return Err(NotesError::NoteNotFound(note_id));
        };
        let note = game_notes.notes.remove(pos);
        let idx = target_index.min(game_notes.notes.len());
        game_notes.notes.insert(idx, note);
        game_notes.normalize_order();
        self.save(&game_notes)?;
        Ok(game_notes)
    }

    /// Delete `note_id` from `(steam_id, app_id)` and persist atomically.
    pub fn delete_note(&self, steam_id: u64, app_id: u32, note_id: u64) -> Result<NoteEntry> {
        let mut game_notes = self.load(steam_id, app_id)?;
        let Some(pos) = game_notes.notes.iter().position(|n| n.id == note_id) else {
            return Err(NotesError::NoteNotFound(note_id));
        };
        let removed = game_notes.notes.remove(pos);
        self.save(&game_notes)?;
        Ok(removed)
    }

    /// Remove the notes JSON file for `(steam_id, app_id)` if it exists.
    pub fn clear_game_notes(&self, steam_id: u64, app_id: u32) -> Result<bool> {
        validate_key(steam_id, app_id)?;
        self.check_existing_ancestors(steam_id)?;
        let path = self.game_path(steam_id, app_id);
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(source) => return Err(NotesError::Io { path, source }),
        };
        if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
            return Err(NotesError::UnsafePath(path));
        }
        fs::remove_file(&path).map_err(|source| NotesError::Io { path, source })?;
        Ok(true)
    }

    fn check_existing_ancestors(&self, steam_id: u64) -> Result<()> {
        for dir in [self.notes_dir(), self.account_dir(steam_id)] {
            match fs::symlink_metadata(&dir) {
                Ok(meta) => {
                    if crate::is_symlink_or_reparse(&meta) || !meta.is_dir() {
                        return Err(NotesError::UnsafePath(dir));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(NotesError::Io { path: dir, source }),
            }
        }
        Ok(())
    }
}

fn validate_key(steam_id: u64, app_id: u32) -> Result<()> {
    if steam_id == 0 || app_id == 0 {
        return Err(NotesError::InvalidKey { steam_id, app_id });
    }
    Ok(())
}

fn validate_title(title: &str) -> Result<()> {
    if title.len() > MAX_TITLE_BYTES {
        return Err(NotesError::TitleTooLong {
            len: title.len(),
            max: MAX_TITLE_BYTES,
        });
    }
    Ok(())
}

fn validate_body(body: &str) -> Result<()> {
    if body.len() > MAX_BODY_BYTES {
        return Err(NotesError::BodyTooLong {
            len: body.len(),
            max: MAX_BODY_BYTES,
        });
    }
    Ok(())
}

fn validate_game_notes(game_notes: &GameNotes) -> Result<()> {
    if game_notes.notes.len() > MAX_NOTES_PER_GAME {
        return Err(NotesError::TooManyNotes {
            max: MAX_NOTES_PER_GAME,
        });
    }
    if game_notes.version != NOTES_SCHEMA_VERSION {
        return Err(NotesError::UnsupportedVersion(game_notes.version));
    }
    let mut ids = HashSet::with_capacity(game_notes.notes.len());
    for note in &game_notes.notes {
        if note.id == 0 || !ids.insert(note.id) {
            return Err(NotesError::InvalidNoteId(note.id));
        }
        validate_title(&note.title)?;
        validate_body(&note.body)?;
    }
    Ok(())
}

fn ensure_safe_dir(dir: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(dir).map_err(|source| NotesError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    if crate::is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return Err(NotesError::UnsafePath(dir.to_path_buf()));
    }
    Ok(())
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn quarantine_corrupt_file(path: &Path) -> Result<PathBuf> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let meta = fs::symlink_metadata(path).map_err(|source| NotesError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(NotesError::UnsafePath(path.to_path_buf()));
    }

    let dir = path
        .parent()
        .ok_or_else(|| NotesError::UnsafePath(path.to_path_buf()))?;
    let base = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("notes.json");
    let stamp = now_unix_secs();
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let backup = dir.join(format!("{base}.corrupt.{stamp}-{pid}-{seq}"));
        if fs::symlink_metadata(&backup).is_ok() {
            continue;
        }
        fs::rename(path, &backup).map_err(|source| NotesError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        #[cfg(unix)]
        sync_parent_dir(dir);
        return Ok(backup);
    }
    Err(NotesError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate unique quarantine filename",
        ),
    })
}

fn write_json_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let dir = path
        .parent()
        .ok_or_else(|| NotesError::UnsafePath(path.to_path_buf()))?;
    ensure_safe_dir(dir)?;

    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("notes.json");
    let pid = std::process::id();

    let (mut file, tmp) = 'open: {
        for _ in 0..32 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u32(pid);
            hasher.write_u64(seq);
            let tag = hasher.finish();
            let candidate = dir.join(format!(".{base_name}.{pid}-{seq}-{tag:016x}.tmp"));
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&candidate) {
                Ok(f) => break 'open (f, candidate),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(source) => {
                    return Err(NotesError::Io {
                        path: candidate,
                        source,
                    });
                }
            }
        }
        return Err(NotesError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not create unique temporary notes file",
            ),
        });
    };

    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(NotesError::Io { path: tmp, source });
    }
    if let Ok(meta) = fs::symlink_metadata(path) {
        if crate::is_symlink_or_reparse(&meta) || !meta.is_file() {
            let _ = fs::remove_file(&tmp);
            return Err(NotesError::UnsafePath(path.to_path_buf()));
        }
    }
    if let Err(source) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(NotesError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    #[cfg(unix)]
    sync_parent_dir(dir);
    Ok(())
}

#[cfg(unix)]
fn sync_parent_dir(dir: &Path) {
    if let Ok(dir_file) = File::open(dir) {
        let _ = dir_file.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "aurora-notes-{label}-{}-{seq}-{stamp}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp test dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const STEAM_A: u64 = 76561198000000001;
    const STEAM_B: u64 = 76561198000000002;
    const APP_CS2: u32 = 730;
    const APP_DOTA: u32 = 570;

    #[test]
    fn future_schema_is_not_recovered_or_overwritten_and_alias_filenames_are_ignored() {
        let tmp = TestDir::new("schema-identity");
        let store = NotesStore::new(tmp.path());
        let path = store.game_path(STEAM_A, APP_CS2);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut future = GameNotes::empty(STEAM_A, APP_CS2);
        future.version += 1;
        let bytes = serde_json::to_vec(&future).unwrap();
        fs::write(&path, &bytes).unwrap();
        fs::write(path.with_file_name("0730.json"), b"ignored").unwrap();
        assert!(matches!(store.load_or_recover(STEAM_A, APP_CS2), Err(NotesError::UnsupportedVersion(_))));
        assert!(store.create_note(STEAM_A, APP_CS2, "test", "text").is_err());
        assert_eq!(fs::read(path).unwrap(), bytes);
        assert_eq!(store.list_games(STEAM_A).unwrap(), vec![APP_CS2]);
    }

    #[test]
    fn duplicate_note_ids_are_not_saved_and_exhausted_ids_never_alias() {
        let tmp = TestDir::new("stable-ids");
        let store = NotesStore::new(tmp.path());
        let first = store.create_note(STEAM_A, APP_CS2, "one", "test").unwrap();
        let mut notes = store.load(STEAM_A, APP_CS2).unwrap();
        notes.notes.push(first.clone());
        assert!(matches!(store.save(&notes), Err(NotesError::InvalidNoteId(_))));
        let mut notes = store.load(STEAM_A, APP_CS2).unwrap();
        assert_eq!(notes.len(), 1);
        notes.notes[0].id = u64::MAX;
        store.save(&notes).unwrap();
        assert!(matches!(store.create_note(STEAM_A, APP_CS2, "two", ""), Err(NotesError::IdExhausted)));
        assert_eq!(store.load(STEAM_A, APP_CS2).unwrap().get(u64::MAX).unwrap().title, first.title);
    }

    #[test]
    fn crud_round_trip() {
        let dir = TestDir::new("crud");
        let store = NotesStore::new(dir.path());

        // Missing file loads cleanly as empty without creating files.
        let initial = store.load(STEAM_A, APP_CS2).unwrap();
        assert!(initial.is_empty());
        assert!(!store.game_path(STEAM_A, APP_CS2).exists());

        // Create two notes.
        let n1 = store
            .create_note(STEAM_A, APP_CS2, "Smoke lineups", "Mirage window smoke")
            .unwrap();
        let n2 = store
            .create_note(STEAM_A, APP_CS2, "Sensitivity", "DPI 800, in-game 1.1")
            .unwrap();
        assert_eq!(n1.id, 1);
        assert_eq!(n2.id, 2);
        assert!(!n1.pinned);

        // Update title only, then body only.
        let u1 = store
            .update_note(STEAM_A, APP_CS2, n1.id, Some("Mirage smokes".into()), None)
            .unwrap();
        assert_eq!(u1.title, "Mirage smokes");
        assert_eq!(u1.body, "Mirage window smoke");

        let u2 = store
            .update_note(
                STEAM_A,
                APP_CS2,
                n2.id,
                None,
                Some("DPI 800, in-game 1.05".into()),
            )
            .unwrap();
        assert_eq!(u2.title, "Sensitivity");
        assert_eq!(u2.body, "DPI 800, in-game 1.05");

        // Reload from disk and verify.
        let loaded = store.load(STEAM_A, APP_CS2).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.get(n1.id).unwrap().title, "Mirage smokes");
        assert_eq!(loaded.get(n2.id).unwrap().body, "DPI 800, in-game 1.05");

        // Delete one note and verify missing ID returns NoteNotFound.
        let removed = store.delete_note(STEAM_A, APP_CS2, n1.id).unwrap();
        assert_eq!(removed.id, n1.id);
        assert!(matches!(
            store.delete_note(STEAM_A, APP_CS2, n1.id),
            Err(NotesError::NoteNotFound(1))
        ));

        // Creating another note never reuses deleted ID 1.
        let n3 = store
            .create_note(STEAM_A, APP_CS2, "Crosshair", "CSGO-xxxx")
            .unwrap();
        assert_eq!(n3.id, 3);
    }

    #[test]
    fn account_and_game_isolation() {
        let dir = TestDir::new("isolation");
        let store = NotesStore::new(dir.path());

        store
            .create_note(STEAM_A, APP_CS2, "Account A CS2", "secret A")
            .unwrap();
        store
            .create_note(STEAM_A, APP_DOTA, "Account A Dota", "roshan timer")
            .unwrap();
        store
            .create_note(STEAM_B, APP_CS2, "Account B CS2", "secret B")
            .unwrap();

        // Exact expected layout under <root>/notes/<steam_id>/<app_id>.json.
        assert_eq!(
            store.game_path(STEAM_A, APP_CS2),
            dir.path()
                .join("notes")
                .join(STEAM_A.to_string())
                .join("730.json")
        );

        let a_cs2 = store.load(STEAM_A, APP_CS2).unwrap();
        let a_dota = store.load(STEAM_A, APP_DOTA).unwrap();
        let b_cs2 = store.load(STEAM_B, APP_CS2).unwrap();
        let b_dota = store.load(STEAM_B, APP_DOTA).unwrap();

        assert_eq!(a_cs2.len(), 1);
        assert_eq!(a_cs2.notes[0].body, "secret A");
        assert_eq!(a_dota.len(), 1);
        assert_eq!(a_dota.notes[0].body, "roshan timer");
        assert_eq!(b_cs2.len(), 1);
        assert_eq!(b_cs2.notes[0].body, "secret B");
        assert!(b_dota.is_empty());

        assert_eq!(store.list_games(STEAM_A).unwrap(), vec![APP_DOTA, APP_CS2]);
        assert_eq!(store.list_games(STEAM_B).unwrap(), vec![APP_CS2]);

        // Cross-copied file from STEAM_A placed in STEAM_B directory must be rejected.
        let src_bytes = fs::read(store.game_path(STEAM_A, APP_DOTA)).unwrap();
        let dst = store.game_path(STEAM_B, APP_DOTA);
        fs::write(&dst, src_bytes).unwrap();
        assert!(matches!(
            store.load(STEAM_B, APP_DOTA),
            Err(NotesError::IdentityMismatch {
                expected_steam_id: STEAM_B,
                expected_app_id: APP_DOTA,
                found_steam_id: STEAM_A,
                found_app_id: APP_DOTA,
                ..
            })
        ));
    }

    #[test]
    fn pinned_sorting_and_reordering() {
        let dir = TestDir::new("pin-order");
        let store = NotesStore::new(dir.path());

        let n1 = store.create_note(STEAM_A, APP_CS2, "One", "").unwrap();
        let n2 = store.create_note(STEAM_A, APP_CS2, "Two", "").unwrap();
        let n3 = store.create_note(STEAM_A, APP_CS2, "Three", "").unwrap();
        let n4 = store.create_note(STEAM_A, APP_CS2, "Four", "").unwrap();

        // Pin n3 then n1: pinned stay at top ([n3, n1]), followed by unpinned ([n2, n4]).
        let p3 = store.toggle_pinned(STEAM_A, APP_CS2, n3.id).unwrap();
        assert!(p3.pinned);
        let p1 = store.toggle_pinned(STEAM_A, APP_CS2, n1.id).unwrap();
        assert!(p1.pinned);

        let loaded = store.load(STEAM_A, APP_CS2).unwrap();
        let ids: Vec<u64> = loaded.notes.iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![n3.id, n1.id, n2.id, n4.id]);

        // Reorder explicitly: pinned [n1, n3] and unpinned [n4, n2], even if mixed in input.
        let reordered = store
            .reorder_notes(STEAM_A, APP_CS2, &[n4.id, n1.id, n2.id, n3.id])
            .unwrap();
        let ids: Vec<u64> = reordered.notes.iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![n1.id, n3.id, n4.id, n2.id]);

        // Move n3 to index 0 within pinned group.
        let moved = store.move_note(STEAM_A, APP_CS2, n3.id, 0).unwrap();
        let ids: Vec<u64> = moved.notes.iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![n3.id, n1.id, n4.id, n2.id]);

        // Unpin n3 -> moves into unpinned section, n1 remains pinned first.
        let unpinned = store.toggle_pinned(STEAM_A, APP_CS2, n3.id).unwrap();
        assert!(!unpinned.pinned);
        let after_unpin = store.load(STEAM_A, APP_CS2).unwrap();
        let ids: Vec<u64> = after_unpin.notes.iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![n1.id, n3.id, n4.id, n2.id]);

        // sorted_notes() also handles an unsorted in-memory GameNotes.
        let mut unsorted = after_unpin.clone();
        unsorted.notes.reverse();
        let sorted_ids: Vec<u64> = unsorted.sorted_notes().iter().map(|n| n.id).collect();
        assert_eq!(sorted_ids[0], n1.id);
    }

    #[test]
    fn atomic_persistence_round_trip_leaves_no_temp_files() {
        let dir = TestDir::new("atomic");
        let store = NotesStore::new(dir.path());

        for i in 0..10 {
            let note = store
                .create_note(STEAM_A, APP_CS2, format!("Note {i}"), format!("Body {i}"))
                .unwrap();
            store
                .update_note(
                    STEAM_A,
                    APP_CS2,
                    note.id,
                    None,
                    Some(format!("Updated body {i}")),
                )
                .unwrap();
        }

        let loaded = store.load(STEAM_A, APP_CS2).unwrap();
        assert_eq!(loaded.len(), 10);
        assert_eq!(loaded.notes[9].body, "Updated body 9");

        // Verify no stray .tmp files remain in the account directory.
        let entries: Vec<String> = fs::read_dir(store.account_dir(STEAM_A))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["730.json".to_string()]);
    }

    #[test]
    fn bounds_and_key_validation() {
        let dir = TestDir::new("bounds");
        let store = NotesStore::new(dir.path());

        assert!(matches!(
            store.load(0, APP_CS2),
            Err(NotesError::InvalidKey {
                steam_id: 0,
                app_id: APP_CS2
            })
        ));
        assert!(matches!(
            store.load(STEAM_A, 0),
            Err(NotesError::InvalidKey {
                steam_id: STEAM_A,
                app_id: 0
            })
        ));

        let long_title = "a".repeat(MAX_TITLE_BYTES + 1);
        assert!(matches!(
            store.create_note(STEAM_A, APP_CS2, long_title, "ok"),
            Err(NotesError::TitleTooLong { .. })
        ));

        let long_body = "b".repeat(MAX_BODY_BYTES + 1);
        assert!(matches!(
            store.create_note(STEAM_A, APP_CS2, "ok", long_body),
            Err(NotesError::BodyTooLong { .. })
        ));

        // Fill up to MAX_NOTES_PER_GAME, then verify the next one is rejected.
        let mut batch = GameNotes::empty(STEAM_A, APP_CS2);
        for i in 1..=(MAX_NOTES_PER_GAME as u64) {
            batch.notes.push(NoteEntry {
                id: i,
                title: format!("N{i}"),
                body: String::new(),
                pinned: false,
                created_at: 1,
                updated_at: 1,
            });
        }
        batch.next_id = (MAX_NOTES_PER_GAME as u64) + 1;
        store.save(&batch).unwrap();

        assert!(matches!(
            store.create_note(STEAM_A, APP_CS2, "overflow", "nope"),
            Err(NotesError::TooManyNotes {
                max: MAX_NOTES_PER_GAME
            })
        ));
    }

    #[test]
    fn corrupt_file_error_and_recovery() {
        let dir = TestDir::new("corrupt");
        let store = NotesStore::new(dir.path());
        let path = store.game_path(STEAM_A, APP_CS2);
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        // Truncated/invalid JSON and raw non-UTF8 bytes must return Corrupt without panicking.
        let corrupt_payload = b"{ \"steam_id\": 123, \"notes\": [ \xff\xfe";
        fs::write(&path, corrupt_payload).unwrap();

        assert!(matches!(
            store.load(STEAM_A, APP_CS2),
            Err(NotesError::Corrupt { .. })
        ));
        // Strict load must leave the corrupt file untouched.
        assert_eq!(fs::read(&path).unwrap(), corrupt_payload);

        // Recovery quarantines the corrupt file and returns an empty GameNotes.
        let (recovered, backup) = store.load_or_recover(STEAM_A, APP_CS2).unwrap();
        assert!(recovered.is_empty());
        let backup_path = backup.expect("corrupt file should be quarantined");
        assert!(backup_path.exists());
        assert_eq!(fs::read(&backup_path).unwrap(), corrupt_payload);
        assert!(!path.exists());

        // Subsequent writes and loads work cleanly.
        let created = store
            .create_note(STEAM_A, APP_CS2, "Fresh start", "Recovered cleanly")
            .unwrap();
        assert_eq!(created.id, 1);
        let reloaded = store.load(STEAM_A, APP_CS2).unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded.notes[0].title, "Fresh start");

        // Clear removes the game notes file cleanly.
        assert!(store.clear_game_notes(STEAM_A, APP_CS2).unwrap());
        assert!(!store.clear_game_notes(STEAM_A, APP_CS2).unwrap());
        assert!(!path.exists());
    }

    #[test]
    fn rejects_oversized_file_and_preserves_distinct_quarantine_backups() {
        let dir = TestDir::new("oversized-quarantine");
        let store = NotesStore::new(dir.path());
        let path = store.game_path(STEAM_A, APP_CS2);
        fs::create_dir_all(path.parent().unwrap()).unwrap();

        // Exceed MAX_FILE_BYTES by 1 byte -> must fail with FileTooLarge.
        let oversized = vec![b' '; (MAX_FILE_BYTES as usize) + 1];
        fs::write(&path, oversized).unwrap();
        assert!(matches!(
            store.load(STEAM_A, APP_CS2),
            Err(NotesError::FileTooLarge { .. })
        ));
        fs::remove_file(&path).unwrap();

        // Two consecutive corrupt files must quarantine to distinct backup paths.
        fs::write(&path, b"{bad-1").unwrap();
        let (_, backup1) = store.load_or_recover(STEAM_A, APP_CS2).unwrap();
        let b1 = backup1.expect("first backup");

        fs::write(&path, b"{bad-2").unwrap();
        let (_, backup2) = store.load_or_recover(STEAM_A, APP_CS2).unwrap();
        let b2 = backup2.expect("second backup");

        assert_ne!(b1, b2);
        assert_eq!(fs::read(&b1).unwrap(), b"{bad-1");
        assert_eq!(fs::read(&b2).unwrap(), b"{bad-2");
    }

    #[test]
    fn refuses_symlinked_notes_file_on_load_save_and_clear() {
        let dir = TestDir::new("symlink-notes");
        let store = NotesStore::new(dir.path());
        let outside = dir.path().join("outside_secret.json");
        fs::write(&outside, b"{\"untouched\":true}").unwrap();

        let target = store.game_path(STEAM_A, APP_CS2);
        fs::create_dir_all(target.parent().unwrap()).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, &target).expect("create notes symlink");
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_file(&outside, &target).is_err() {
                return;
            }
        }

        assert!(matches!(
            store.load(STEAM_A, APP_CS2),
            Err(NotesError::UnsafePath(_))
        ));
        assert!(matches!(
            store.save(&GameNotes::empty(STEAM_A, APP_CS2)),
            Err(NotesError::UnsafePath(_))
        ));
        assert!(matches!(
            store.clear_game_notes(STEAM_A, APP_CS2),
            Err(NotesError::UnsafePath(_))
        ));
        assert_eq!(fs::read(&outside).unwrap(), b"{\"untouched\":true}");
    }
}
