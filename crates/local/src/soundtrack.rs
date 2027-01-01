//! Read-only Steam soundtrack (`steamapps/music/<dir>`) track enumeration.
//!
//! Discovers supported audio files (`.mp3`, `.flac`, `.wav`, `.ogg`, `.m4a`)
//! in deterministic disc/track order without mutating any files and without
//! ever treating soundtracks as launchable executables.

use model::InstalledGame;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
#[cfg(unix)]
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Maximum directory nesting depth when enumerating a soundtrack folder.
const MAX_SOUNDTRACK_DEPTH: usize = 32;

/// Supported audio container/codec formats for Steam soundtrack enumeration.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub enum AudioFormat {
    Mp3,
    Flac,
    Wav,
    Ogg,
    M4a,
}

impl AudioFormat {
    /// Parse a file extension (with or without a leading `.`) case-insensitively.
    pub fn from_extension(ext: &str) -> Option<Self> {
        let ext = ext.strip_prefix('.').unwrap_or(ext);
        if ext.eq_ignore_ascii_case("mp3") {
            Some(Self::Mp3)
        } else if ext.eq_ignore_ascii_case("flac") {
            Some(Self::Flac)
        } else if ext.eq_ignore_ascii_case("wav") {
            Some(Self::Wav)
        } else if ext.eq_ignore_ascii_case("ogg") {
            Some(Self::Ogg)
        } else if ext.eq_ignore_ascii_case("m4a") {
            Some(Self::M4a)
        } else {
            None
        }
    }

    /// Detect the audio format from a file path's extension.
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        Self::from_extension(ext)
    }

    /// Canonical lowercase extension without a leading dot.
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::Ogg => "ogg",
            Self::M4a => "m4a",
        }
    }
}

/// True when `path` has a supported soundtrack audio extension.
pub fn is_supported_audio_file(path: &Path) -> bool {
    AudioFormat::from_path(path).is_some()
}

/// Errors returned when validating or reading a soundtrack directory.
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
pub enum SoundtrackError {
    #[error("path is not a valid steamapps/music/<dir> folder: {}", .0.display())]
    NotAMusicDirectory(PathBuf),
    #[error("soundtrack directory does not exist or is not a real directory: {}", .0.display())]
    MissingDirectory(PathBuf),
    #[error("app {app_id} has no local soundtrack directory under steamapps/music")]
    NoSoundtrackContent { app_id: model::AppId },
}

/// A single discovered audio file inside a soundtrack's `steamapps/music/<dir>` folder.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct SoundtrackTrack {
    /// Full path to the audio file on disk.
    pub path: PathBuf,
    /// Relative path from the soundtrack root, normalized with `/` separators.
    pub relative_path: String,
    /// Track title derived from the file stem.
    pub title: String,
    /// Detected audio format.
    pub format: AudioFormat,
    /// Optional 1-based disc number parsed from a parent folder or filename prefix.
    pub disc_number: Option<u32>,
    /// Optional 1-based track number parsed from the filename prefix.
    pub track_number: Option<u32>,
    /// File size in bytes.
    pub size_bytes: u64,
}

impl SoundtrackTrack {
    /// Soundtrack audio files are media content, never launchable executables.
    pub const fn is_launchable(&self) -> bool {
        false
    }
}

/// Read-only inventory of audio tracks in a soundtrack folder.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct SoundtrackAlbum {
    pub root_dir: PathBuf,
    pub tracks: Vec<SoundtrackTrack>,
}

impl SoundtrackAlbum {
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn total_bytes(&self) -> u64 {
        self.tracks.iter().fold(0u64, |acc, t| acc.saturating_add(t.size_bytes))
    }

    /// Soundtracks are media content, never launchable executables.
    pub const fn is_launchable(&self) -> bool {
        false
    }
}

/// Verify that `dir` is lexically a direct child of `steamapps/music/` with a
/// safe folder name and no `.` / `..` components.
pub fn is_valid_music_dir_path(dir: &Path) -> bool {
    if !crate::has_only_normal_components(dir) {
        return false;
    }
    let Some(folder_name) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !crate::is_valid_folder_name(folder_name) {
        return false;
    }
    let Some(music_parent) = dir.parent() else {
        return false;
    };
    let Some(steamapps_parent) = music_parent.parent() else {
        return false;
    };
    music_parent
        .file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(crate::MUSIC_KIND))
        && steamapps_parent
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("steamapps"))
}

/// Resolve only the album owned by this exact manifest row. Do not infer an
/// album from its display title, walk other libraries, or follow reparse points.
pub fn cover_directory(app_id: model::AppId, game: &InstalledGame) -> Option<PathBuf> {
    if app_id == 0 || game.app_id != app_id || !game.library.is_absolute()
        || !crate::has_only_normal_components(&game.library)
        || !crate::has_only_normal_components(&game.install_dir)
    {
        return None;
    }
    let leaf = game.install_dir.file_name()?;
    let apps = game.library.join("steamapps");
    let music = apps.join(crate::MUSIC_KIND);
    let dir = music.join(leaf);
    if (game.install_dir != dir && game.install_dir != apps.join("common").join(leaf))
        || !is_valid_music_dir_path(&dir)
        || ![&apps, &music, &dir].into_iter().all(|p| {
            fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !crate::is_symlink_or_reparse(&m))
        })
    {
        return None;
    }
    Some(dir)
}

/// Discover audio tracks for an installed soundtrack entry without mutating any
/// files or treating it as a launchable game.
pub fn enumerate_soundtrack_for_game(
    game: &InstalledGame,
    owned_music: bool,
) -> Result<SoundtrackAlbum, SoundtrackError> {
    let dir = crate::music_content_dir(game, owned_music)
        .ok_or(SoundtrackError::NoSoundtrackContent { app_id: game.app_id })?;
    enumerate_soundtrack_tracks(&dir)
}

/// Discover all supported audio files (`.mp3`, `.flac`, `.wav`, `.ogg`, `.m4a`)
/// under a soundtrack's `steamapps/music/<dir>` directory in deterministic
/// disc/track order.
///
/// Strictly read-only: never creates, modifies, or deletes files, and never
/// follows symlinks or Windows reparse points.
pub fn enumerate_soundtrack_tracks(soundtrack_dir: &Path) -> Result<SoundtrackAlbum, SoundtrackError> {
    if !is_valid_music_dir_path(soundtrack_dir) {
        return Err(SoundtrackError::NotAMusicDirectory(soundtrack_dir.to_path_buf()));
    }
    // A regular album under a redirected music/ or steamapps/ directory
    // is not evidence of media inside this library. Leave the library root
    // itself alone: the user may legitimately mount it via an alias.
    for parent in soundtrack_dir.ancestors().skip(1).take(2) {
        if !fs::symlink_metadata(parent)
            .is_ok_and(|meta| meta.is_dir() && !crate::is_symlink_or_reparse(&meta))
        {
            return Err(SoundtrackError::MissingDirectory(soundtrack_dir.to_path_buf()));
        }
    }
    let Ok(root_meta) = fs::symlink_metadata(soundtrack_dir) else {
        return Err(SoundtrackError::MissingDirectory(soundtrack_dir.to_path_buf()));
    };
    if crate::is_symlink_or_reparse(&root_meta) || !root_meta.is_dir() {
        return Err(SoundtrackError::MissingDirectory(soundtrack_dir.to_path_buf()));
    }

    #[cfg(unix)]
    let mut visited_dirs: HashSet<(u64, u64)> = {
        use std::os::unix::fs::MetadataExt;
        let mut set = HashSet::new();
        set.insert((root_meta.dev(), root_meta.ino()));
        set
    };

    let mut discovered: Vec<(Vec<String>, SoundtrackTrack)> = Vec::new();
    let mut stack: Vec<(PathBuf, Vec<String>, usize)> =
        vec![(soundtrack_dir.to_path_buf(), Vec::new(), 0)];

    while let Some((dir, rel_segments, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Ok(ft) = entry.file_type() {
                if ft.is_symlink() {
                    continue;
                }
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if crate::is_symlink_or_reparse(&meta) {
                continue;
            }
            let file_name = entry.file_name().to_string_lossy().into_owned();
            if meta.is_dir() {
                if depth >= MAX_SOUNDTRACK_DEPTH {
                    continue;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if !visited_dirs.insert((meta.dev(), meta.ino())) {
                        continue;
                    }
                }
                let mut child_segments = rel_segments.clone();
                child_segments.push(file_name);
                stack.push((path, child_segments, depth + 1));
                continue;
            }
            // The transport cannot play zero-byte files. Advertising one here would
            // invalidate the whole displayed album instead of just skipping that row.
            let size_bytes = meta.len();
            if !meta.is_file() || size_bytes == 0 {
                continue;
            }
            let Some(format) = AudioFormat::from_path(&path) else {
                continue;
            };

            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| file_name.clone());

            let (group_segments, dir_disc) = split_group_and_disc(&rel_segments);
            let (file_disc, track_number) = parse_filename_disc_track(&stem);
            let disc_number = dir_disc.or(file_disc);

            let relative_path = if rel_segments.is_empty() {
                file_name
            } else {
                format!("{}/{file_name}", rel_segments.join("/"))
            };

            discovered.push((
                group_segments,
                SoundtrackTrack {
                    path,
                    relative_path,
                    title: stem,
                    format,
                    disc_number,
                    track_number,
                    size_bytes,
                },
            ));
        }
    }

    discovered.sort_by(|(group_a, a), (group_b, b)| {
        compare_groups(group_a, group_b)
            .then_with(|| a.disc_number.is_none().cmp(&b.disc_number.is_none()))
            .then_with(|| a.disc_number.unwrap_or(u32::MAX).cmp(&b.disc_number.unwrap_or(u32::MAX)))
            .then_with(|| a.track_number.is_none().cmp(&b.track_number.is_none()))
            .then_with(|| {
                a.track_number
                    .unwrap_or(u32::MAX)
                    .cmp(&b.track_number.unwrap_or(u32::MAX))
            })
            .then_with(|| natural_cmp(&a.title, &b.title))
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.format.cmp(&b.format))
            .then_with(|| a.relative_path.cmp(&b.relative_path))
    });

    Ok(SoundtrackAlbum {
        root_dir: soundtrack_dir.to_path_buf(),
        tracks: discovered.into_iter().map(|(_, track)| track).collect(),
    })
}

fn split_group_and_disc(rel_segments: &[String]) -> (Vec<String>, Option<u32>) {
    let mut group = Vec::with_capacity(rel_segments.len());
    let mut disc = None;
    for seg in rel_segments {
        if let Some(d) = parse_disc_from_segment(seg) {
            disc = Some(d);
        } else {
            group.push(seg.clone());
        }
    }
    (group, disc)
}

fn parse_disc_from_segment(segment: &str) -> Option<u32> {
    let trimmed = segment.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = ["volume", "disc", "disk", "vol", "cd"]
        .into_iter()
        .find_map(|prefix| lower.strip_prefix(prefix))?;
    let rest = rest.trim_start_matches([' ', '-', '_', '.']);
    let digits_end = rest
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits_end == 0 {
        return None;
    }
    let after = &rest[digits_end..];
    if !after.is_empty()
        && !after.starts_with([' ', '-', '_', '.', ')', ':'])
    {
        return None;
    }
    let num = rest[..digits_end].parse::<u32>().ok()?;
    (num > 0).then_some(num)
}

fn parse_filename_disc_track(stem: &str) -> (Option<u32>, Option<u32>) {
    let s = stem.trim_start();

    // Pattern 1: "<disc>-<track>" prefix, e.g. "1-02 Main Theme" or "02-10_Credits".
    let first_digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if first_digits > 0 && first_digits <= 2 {
        let after_first = &s[first_digits..];
        if let Some(after_dash) = after_first.strip_prefix('-') {
            let second_digits = after_dash.bytes().take_while(|b| b.is_ascii_digit()).count();
            if second_digits > 0 && second_digits <= 3 {
                let tail = &after_dash[second_digits..];
                if tail.is_empty() || tail.starts_with([' ', '-', '_', '.', ')']) {
                    if let (Ok(disc), Ok(track)) = (
                        s[..first_digits].parse::<u32>(),
                        after_dash[..second_digits].parse::<u32>(),
                    ) {
                        if disc > 0 && track > 0 {
                            return (Some(disc), Some(track));
                        }
                    }
                }
            }
        }
    }

    // Pattern 2: Optional "Track" prefix + track number, e.g. "01 - Intro", "Track 04.flac".
    let lower = s.to_ascii_lowercase();
    let rest = if let Some(after_track) = lower.strip_prefix("track") {
        let stripped = after_track.trim_start_matches([' ', '-', '_', '.', '#']);
        if stripped.len() < after_track.len() || stripped.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            stripped
        } else {
            return (None, None);
        }
    } else {
        s
    };

    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && digits <= 4 {
        let tail = &rest[digits..];
        if tail.is_empty() || tail.starts_with([' ', '-', '_', '.', ')']) {
            if let Ok(track) = rest[..digits].parse::<u32>() {
                if track > 0 {
                    return (None, Some(track));
                }
            }
        }
    }

    (None, None)
}

fn compare_groups(a: &[String], b: &[String]) -> Ordering {
    for (sa, sb) in a.iter().zip(b.iter()) {
        let ord = natural_cmp(sa, sb).then_with(|| sa.cmp(sb));
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

fn trim_leading_zeros(digits: &[u8]) -> &[u8] {
    let first_non_zero = digits.iter().position(|&b| b != b'0').unwrap_or(digits.len());
    &digits[first_non_zero..]
}

fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);

    while i < ab.len() && j < bb.len() {
        let a_digit = ab[i].is_ascii_digit();
        let b_digit = bb[j].is_ascii_digit();
        if a_digit && b_digit {
            let a_start = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let b_start = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let a_num = &ab[a_start..i];
            let b_num = &bb[b_start..j];
            let a_trim = trim_leading_zeros(a_num);
            let b_trim = trim_leading_zeros(b_num);
            let ord = a_trim
                .len()
                .cmp(&b_trim.len())
                .then_with(|| a_trim.cmp(b_trim))
                .then_with(|| a_num.len().cmp(&b_num.len()));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ord = ab[i].to_ascii_lowercase().cmp(&bb[j].to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
        }
    }

    ab.len().cmp(&bb.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::InstallState;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "aurora-soundtrack-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_file(path: &Path, content: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(path, content).expect("write test file");
    }

    #[cfg(unix)]
    #[test]
    fn redirected_music_directory_is_not_an_installed_album() {
        let tmp = TempDir::new("music-link");
        let steamapps = tmp.path().join("Lib/steamapps");
        let media = tmp.path().join("other");
        write_file(&media.join("OST/01 Intro.flac"), b"audio");
        fs::create_dir_all(&steamapps).unwrap();
        std::os::unix::fs::symlink(&media, steamapps.join("music")).unwrap();
        assert!(matches!(enumerate_soundtrack_tracks(&steamapps.join("music/OST")),
                         Err(SoundtrackError::MissingDirectory(_))));
    }

    #[test]
    fn enumerates_supported_audio_formats_and_ignores_executables_or_other_files() {
        let tmp = TempDir::new("formats");
        let ost_dir = tmp.path().join("Lib/steamapps/music/Example OST");

        write_file(&ost_dir.join("01 - Intro.mp3"), b"mp3-bytes");
        write_file(&ost_dir.join("02 - Theme.FLAC"), b"flac-bytes");
        write_file(&ost_dir.join("03 - Ambient.wav"), b"wav-bytes");
        write_file(&ost_dir.join("04 - Forest.ogg"), b"ogg-bytes");
        write_file(&ost_dir.join("05 - Finale.M4A"), b"m4a-bytes");

        // Non-audio files and executables must never be discovered or treated as launchable.
        write_file(&ost_dir.join("launcher.exe"), b"MZ");
        write_file(&ost_dir.join("play.sh"), b"#!/bin/sh");
        write_file(&ost_dir.join("cover.jpg"), b"jpeg");
        write_file(&ost_dir.join("booklet.pdf"), b"pdf");

        let album = enumerate_soundtrack_tracks(&ost_dir).expect("enumerate soundtrack");
        assert!(!album.is_launchable());
        assert_eq!(album.len(), 5);
        assert_eq!(
            album
                .tracks
                .iter()
                .map(|t| (t.track_number, t.format))
                .collect::<Vec<_>>(),
            vec![
                (Some(1), AudioFormat::Mp3),
                (Some(2), AudioFormat::Flac),
                (Some(3), AudioFormat::Wav),
                (Some(4), AudioFormat::Ogg),
                (Some(5), AudioFormat::M4a),
            ]
        );
        assert!(album.tracks.iter().all(|t| !t.is_launchable()));
        assert_eq!(
            album.total_bytes(),
            (b"mp3-bytes".len()
                + b"flac-bytes".len()
                + b"wav-bytes".len()
                + b"ogg-bytes".len()
                + b"m4a-bytes".len()) as u64
        );
    }

    #[test]
    fn sorts_discs_and_tracks_in_deterministic_numeric_order() {
        let tmp = TempDir::new("ordering");
        let ost_dir = tmp.path().join("Lib/steamapps/music/MultiDisc OST");

        // Intentionally create out of order including multi-digit disc/track numbers.
        write_file(&ost_dir.join("Disc 10/01 - Secret.mp3"), b"a");
        write_file(&ost_dir.join("Disc 2/10 - Boss.mp3"), b"b");
        write_file(&ost_dir.join("Disc 2/2 - Town.mp3"), b"c");
        write_file(&ost_dir.join("Disc 1/10 - Climax.mp3"), b"d");
        write_file(&ost_dir.join("Disc 1/02 - Journey.mp3"), b"e");
        write_file(&ost_dir.join("Disc 1/01 - Overture.mp3"), b"f");

        let album = enumerate_soundtrack_tracks(&ost_dir).expect("enumerate multi-disc");
        let rels: Vec<&str> = album.tracks.iter().map(|t| t.relative_path.as_str()).collect();
        assert_eq!(
            rels,
            vec![
                "Disc 1/01 - Overture.mp3",
                "Disc 1/02 - Journey.mp3",
                "Disc 1/10 - Climax.mp3",
                "Disc 2/2 - Town.mp3",
                "Disc 2/10 - Boss.mp3",
                "Disc 10/01 - Secret.mp3",
            ]
        );
        assert_eq!(album.tracks[0].disc_number, Some(1));
        assert_eq!(album.tracks[0].track_number, Some(1));
        assert_eq!(album.tracks[5].disc_number, Some(10));
        assert_eq!(album.tracks[5].track_number, Some(1));
    }

    #[test]
    fn sorts_flat_disc_dash_track_filenames_deterministically() {
        let tmp = TempDir::new("flat-disc");
        let ost_dir = tmp.path().join("Lib/steamapps/music/Flat OST");

        write_file(&ost_dir.join("2-01 Act II.flac"), b"a");
        write_file(&ost_dir.join("1-10 Act I End.flac"), b"b");
        write_file(&ost_dir.join("1-02 Act I Mid.flac"), b"c");
        write_file(&ost_dir.join("1-01 Act I Start.flac"), b"d");

        let album = enumerate_soundtrack_tracks(&ost_dir).expect("enumerate flat ost");
        let order: Vec<(Option<u32>, Option<u32>, &str)> = album
            .tracks
            .iter()
            .map(|t| (t.disc_number, t.track_number, t.relative_path.as_str()))
            .collect();
        assert_eq!(
            order,
            vec![
                (Some(1), Some(1), "1-01 Act I Start.flac"),
                (Some(1), Some(2), "1-02 Act I Mid.flac"),
                (Some(1), Some(10), "1-10 Act I End.flac"),
                (Some(2), Some(1), "2-01 Act II.flac"),
            ]
        );
    }

    #[test]
    fn rejects_non_music_directories_and_resolves_for_installed_game() {
        let tmp = TempDir::new("validation");
        let lib = tmp.path().join("Lib");
        let common_game = lib.join("steamapps/common/RegularGame");
        let music_ost = lib.join("steamapps/music/CoolOST");

        write_file(&common_game.join("01 - NotAnOst.mp3"), b"x");
        write_file(&music_ost.join("01 - RealTrack.ogg"), b"y");

        // common/<game> must be rejected as not a steamapps/music directory.
        assert_eq!(
            enumerate_soundtrack_tracks(&common_game).unwrap_err(),
            SoundtrackError::NotAMusicDirectory(common_game.clone())
        );

        let game_row = InstalledGame {
            app_id: 9001,
            name: "Cool OST".into(),
            install_dir: music_ost.clone(),
            library: lib,
            size_on_disk: 1,
            last_updated: None,
            last_update_bytes: None,
            last_played: None,
            playtime_minutes: None,
            state: InstallState::Installed,
        };
        assert_eq!(cover_directory(9001, &game_row), Some(music_ost.clone()));
        assert!(cover_directory(9002, &game_row).is_none());
        let mut mismatched = game_row.clone();
        mismatched.install_dir = tmp.path().join("Other/steamapps/music/CoolOST");
        assert!(cover_directory(9001, &mismatched).is_none());
        let album = enumerate_soundtrack_for_game(&game_row, true).expect("enumerate game ost");
        assert!(!album.is_launchable());
        assert_eq!(album.len(), 1);
        assert_eq!(album.tracks[0].relative_path, "01 - RealTrack.ogg");
    }

    #[test]
    fn sorts_mixed_numbered_unnumbered_and_grouped_format_subfolders_deterministically() {
        let tmp = TempDir::new("mixed-ordering");
        let ost_dir = tmp.path().join("Lib/steamapps/music/Mixed OST");

        write_file(&ost_dir.join("Bonus 10.mp3"), b"b10");
        write_file(&ost_dir.join("Bonus 2.mp3"), b"b2");
        write_file(&ost_dir.join("Track 10.mp3"), b"t10");
        write_file(&ost_dir.join("Track 2.mp3"), b"t2");
        write_file(&ost_dir.join("Track 01.flac"), b"t1f");
        write_file(&ost_dir.join("Track 01.mp3"), b"t1m");
        write_file(&ost_dir.join("FLAC/Disc 2/01 - Encore.flac"), b"fd2");
        write_file(&ost_dir.join("FLAC/Disc 1/01 - Opening.flac"), b"fd1");
        write_file(&ost_dir.join("MP3/Disc 1/01 - Opening.mp3"), b"md1");

        let album = enumerate_soundtrack_tracks(&ost_dir).expect("enumerate mixed ost");
        let rels: Vec<&str> = album.tracks.iter().map(|t| t.relative_path.as_str()).collect();
        assert_eq!(
            rels,
            vec![
                "Track 01.mp3",
                "Track 01.flac",
                "Track 2.mp3",
                "Track 10.mp3",
                "Bonus 2.mp3",
                "Bonus 10.mp3",
                "FLAC/Disc 1/01 - Opening.flac",
                "FLAC/Disc 2/01 - Encore.flac",
                "MP3/Disc 1/01 - Opening.mp3",
            ]
        );
    }

    #[test]
    fn keeps_same_title_on_distinct_discs_in_numeric_track_order() {
        let tmp = TempDir::new("distinct-disc-paths");
        let ost_dir = tmp.path().join("Lib/steamapps/music/Path Identity OST");
        write_file(&ost_dir.join("Disc 10/Track 2.flac"), b"last");
        write_file(&ost_dir.join("Disc 2/Track 11.flac"), b"middle");
        write_file(&ost_dir.join("Disc 2/Track 2.flac"), b"first");

        let album = enumerate_soundtrack_tracks(&ost_dir).expect("enumerate synthetic album");
        let tracks: Vec<_> = album
            .tracks
            .iter()
            .map(|track| {
                (
                    track.disc_number,
                    track.track_number,
                    track.title.as_str(),
                    track.relative_path.as_str(),
                    track.path.as_path(),
                    track.size_bytes,
                )
            })
            .collect();
        assert_eq!(
            tracks,
            vec![
                (
                    Some(2),
                    Some(2),
                    "Track 2",
                    "Disc 2/Track 2.flac",
                    ost_dir.join("Disc 2/Track 2.flac").as_path(),
                    5
                ),
                (
                    Some(2),
                    Some(11),
                    "Track 11",
                    "Disc 2/Track 11.flac",
                    ost_dir.join("Disc 2/Track 11.flac").as_path(),
                    6
                ),
                (
                    Some(10),
                    Some(2),
                    "Track 2",
                    "Disc 10/Track 2.flac",
                    ost_dir.join("Disc 10/Track 2.flac").as_path(),
                    4
                ),
            ]
        );
    }

    #[test]
    fn fresh_scan_removes_only_the_exact_track_then_reads_its_replacement() {
        let tmp = TempDir::new("fresh-rescan");
        let ost_dir = tmp.path().join("Lib/steamapps/music/Fresh Scan OST");
        let removed = ost_dir.join("CD 1/01 - Shared.ogg");
        let survivor = ost_dir.join("CD 2/01 - Shared.ogg");
        write_file(&removed, b"old");
        write_file(&survivor, b"survivor");

        let initial = enumerate_soundtrack_tracks(&ost_dir).expect("initial scan");
        assert_eq!(initial.len(), 2);
        assert_eq!(initial.tracks[0].path, removed);
        assert_eq!(initial.tracks[1].path, survivor);
        assert_eq!(initial.total_bytes(), 11);

        fs::remove_file(&removed).expect("remove only one synthetic track");
        let rescanned = enumerate_soundtrack_tracks(&ost_dir).expect("scan after removal");
        assert_eq!(rescanned.tracks.as_slice(), &initial.tracks[1..]);
        assert_eq!(rescanned.total_bytes(), 8);

        write_file(&removed, b"replacement");
        let replaced = enumerate_soundtrack_tracks(&ost_dir).expect("scan after replacement");
        assert_eq!(replaced.len(), 2);
        assert_eq!(replaced.tracks[0].path, initial.tracks[0].path);
        assert_eq!(
            replaced.tracks[0].relative_path,
            initial.tracks[0].relative_path
        );
        assert_eq!(replaced.tracks[0].size_bytes, 11);
        assert_eq!(replaced.tracks[1], initial.tracks[1]);
        assert_eq!(replaced.total_bytes(), 19);
    }

    #[test]
    fn skips_zero_byte_tracks_without_collapsing_duplicate_discs() {
        let tmp = TempDir::new("zero-byte-multi-disc");
        let ost_dir = tmp.path().join("Lib/steamapps/music/Synthetic OST");
        let paths = [
            "CD 10/Track 01.flac",
            "CD 2/Track 02.flac",
            "CD 2/Track 01.flac",
        ];
        for rel in paths {
            write_file(&ost_dir.join(rel), b"fixture");
        }
        let empty = ost_dir.join("CD 2/Track 03.flac");
        write_file(&empty, b"");

        let initial = enumerate_soundtrack_tracks(&ost_dir).expect("scan with empty file");
        let rels = |album: &SoundtrackAlbum| {
            album.tracks.iter().map(|row| row.relative_path.clone()).collect::<Vec<_>>()
        };
        assert_eq!(rels(&initial), [paths[2], paths[1], paths[0]]);
        assert_eq!(initial.tracks[0].title, initial.tracks[2].title);
        assert_ne!(initial.tracks[0].path, initial.tracks[2].path);
        assert_eq!(initial.total_bytes(), 21);

        write_file(&empty, b"ready");
        let filled = enumerate_soundtrack_tracks(&ost_dir).expect("rescan after file fills");
        assert_eq!(rels(&filled), [paths[2], paths[1], "CD 2/Track 03.flac", paths[0]]);
        assert_eq!(filled.total_bytes(), 26);

        fs::remove_file(&empty).expect("remove only the synthetic file");
        let removed = enumerate_soundtrack_tracks(&ost_dir).expect("rescan missing file");
        assert_eq!(removed.tracks, initial.tracks);
    }

    #[test]
    fn zero_byte_only_album_has_no_tracks() {
        let tmp = TempDir::new("zero-byte-only");
        let ost_dir = tmp.path().join("Lib/steamapps/music/Synthetic Empty OST");
        write_file(&ost_dir.join("Disc 1/Track 01.OGG"), b"");
        let album = enumerate_soundtrack_tracks(&ost_dir).expect("enumerate valid album dir");
        assert!(album.is_empty());
        assert_eq!(album.total_bytes(), 0);
    }

    #[test]
    fn empty_soundtrack_dir_and_symlink_cycles_are_handled_safely() {
        let tmp = TempDir::new("empty-and-symlink");
        let empty_ost = tmp.path().join("Lib/steamapps/music/Empty OST");
        fs::create_dir_all(&empty_ost).expect("create empty ost");
        let empty_album = enumerate_soundtrack_tracks(&empty_ost).expect("enumerate empty ost");
        assert!(empty_album.is_empty());
        assert_eq!(empty_album.total_bytes(), 0);

        let cyclic_ost = tmp.path().join("Lib/steamapps/music/Cyclic OST");
        write_file(&cyclic_ost.join("01 - Safe.mp3"), b"safe");
        let loop_link = cyclic_ost.join("Disc 1/loop_self");
        fs::create_dir_all(loop_link.parent().unwrap()).expect("create disc dir");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&cyclic_ost, &loop_link).expect("create symlink loop");
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(&cyclic_ost, &loop_link).is_err() {
                return;
            }
        }

        let album = enumerate_soundtrack_tracks(&cyclic_ost).expect("enumerate cyclic ost");
        assert_eq!(album.len(), 1);
        assert_eq!(album.tracks[0].relative_path, "01 - Safe.mp3");
    }
}
