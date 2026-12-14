//! Strict view of schema 3 saved profiles and the layer's per-game reports.
//! This path never imports the plugin, migrates files or polls the device.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

const MAX_BYTES: u64 = 128 * 1024;
const FRESH: Duration = Duration::from_secs(4);
const SECTIONS: [&[&str]; 3] = [
    &[
        "r31_tail_admission",
        "r25_phase_horizon",
        "fg_backend",
        "odin_model",
        "fg_enabled",
        "multiplier",
        "performance_mode",
        "fp16_enabled",
        "passthrough_only",
        "flow_scale",
        "uncapped_present",
        "smooth_divisor_pacing",
        "low_latency_pacing",
        "phase_fifo_pacing",
        "odin_paired_4x",
        "odin_batch_4x",
    ],
    &[
        "r25_outer_all",
        "sgsr_enabled",
        "sgsr_sharpness",
        "sgsr_edge_dir",
        "scale_mode",
        "pipeline_order",
        "vela_override_sgsr",
    ],
    &["cpu_boost_enabled", "thermal_target_c", "steam_tamer_enabled"],
];

pub(super) const MODELS: &[&str] = &[
    "r38_h1",
    "motion_contour",
    "r22_hinge",
    "r20_narrow",
    "phase_line_balanced",
    "phase_line_quality",
    "phase_line_fast",
    "thin_center",
    "thin_visibility",
    "aperture",
    "joint",
    "subpixel",
    "visibility",
    "pyramid",
    "r1",
];
const OVERRIDES: [&str; 3] = ["override_lsfg", "override_sgsr", "override_opt"];

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Issue {
    Missing,
    Unreadable,
    Invalid,
    Version,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub(super) struct Profile {
    pub fg_enabled: bool,
    pub fg_backend: String,
    pub odin_model: String,
    pub multiplier: u8,
    pub performance_mode: bool,
    pub fp16_enabled: bool,
    pub flow_scale: f64,
    pub passthrough_only: bool,
    pub uncapped_present: bool,
    pub smooth_divisor_pacing: bool,
    pub low_latency_pacing: bool,
    pub phase_fifo_pacing: bool,
    pub sgsr_enabled: bool,
    pub sgsr_sharpness: f64,
    pub scale_mode: String,
    pub pipeline_order: String,
    pub sgsr_edge_dir: bool,
    pub vela_override_sgsr: bool,
    pub cpu_boost_enabled: bool,
    pub steam_tamer_enabled: bool,
    pub thermal_target_c: Option<u8>,
}

#[derive(Debug)]
pub(super) struct Selected {
    pub profile: Profile,
    pub overrides: [bool; 3],
    pub inferred: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Revision {
    pub base: String,
    pub game: Option<String>,
}

#[derive(Debug)]
pub(super) struct Snapshot {
    pub revision: Option<Revision>,
    pub global: Result<Profile, Issue>,
    pub game: Option<Result<Selected, Issue>>,
    pub sample: Option<Sample>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Report {
    app_id: String,
    pub native_fps: f64,
    pub output_fps: f64,
    pub render_width: u32,
    pub render_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub fg_active: bool,
    pub sgsr_active: bool,
    pub passthrough_active: bool,
    pub vela_detected: bool,
    pub vela_yielded_sgsr: bool,
    pub output_frametime_p95_ms: f64,
    pub actual_gen_frames: Option<u64>,
    pub expected_gen_frames: Option<u64>,
}

#[derive(Clone, Debug)]
pub(super) struct Sample {
    pub report: Report,
    pub expires: Instant,
}

fn check_version(value: &Value) -> Result<(), Issue> {
    if !value.is_object() {
        return Err(Issue::Invalid);
    }
    if value.get("schema_version").and_then(Value::as_u64) != Some(3) {
        return Err(Issue::Version);
    }
    Ok(())
}

fn parse(raw: &Value) -> Result<Profile, Issue> {
    check_version(raw)?;
    // Optional experimental flags only affect inference of a legacy row.
    // Reject wrongly typed fields instead of treating string "false" as true.
    for &key in SECTIONS.iter().flat_map(|section| section.iter()) {
        if !matches!(
            key,
            "fg_backend"
                | "odin_model"
                | "multiplier"
                | "flow_scale"
                | "scale_mode"
                | "pipeline_order"
                | "thermal_target_c"
                | "sgsr_sharpness"
        ) && raw.get(key).is_some_and(|v| !v.is_boolean())
        {
            return Err(Issue::Invalid);
        }
    }
    let p: Profile = serde_json::from_value(raw.clone()).map_err(|_| Issue::Invalid)?;
    if !matches!(p.fg_backend.as_str(), "lsfg" | "odin")
        || !MODELS.contains(&p.odin_model.as_str())
        || !matches!(p.scale_mode.as_str(), "auto" | "540p" | "720p" | "810p" | "900p" | "off")
        || !matches!(p.pipeline_order.as_str(), "pre_fg" | "post_fg")
        || !(2..=4).contains(&p.multiplier)
        || !(0.25..=1.).contains(&p.flow_scale)
        || !(0.0..=2.0).contains(&p.sgsr_sharpness)
        || !raw.as_object().unwrap().contains_key("thermal_target_c")
        || p.thermal_target_c.is_some_and(|x| !(90..=125).contains(&x))
    {
        return Err(Issue::Invalid);
    }
    Ok(p)
}

fn select(base: &Value, saved: Option<&Value>) -> Result<Selected, Issue> {
    let Some(raw) = saved else {
        return Ok(Selected {
            profile: parse(base)?,
            overrides: [false; 3],
            inferred: false,
        });
    };
    check_version(raw)?;
    let mut flags = [false; 3];
    let inferred = !OVERRIDES.iter().any(|&k| raw.get(k).is_some());
    if inferred {
        for (i, keys) in SECTIONS.iter().enumerate() {
            flags[i] = keys.iter().any(|&key| {
                raw.get(key).is_some_and(|value| {
                    let reference = base.get(key).unwrap_or(&Value::Bool(false));
                    if let (Some(a), Some(b)) = (value.as_f64(), reference.as_f64()) {
                        a != b
                    } else {
                        value != reference
                    }
                })
            });
        }
        // Matches get_section_overrides for old, identical schema-3 profiles.
        if !flags.iter().any(|&b| b) {
            flags[0] = true;
        }
    } else {
        for (i, key) in OVERRIDES.into_iter().enumerate() {
            if let Some(v) = raw.get(key) {
                flags[i] = v.as_bool().ok_or(Issue::Invalid)?;
            }
        }
    }
    let mut merged = base.clone();
    for (i, keys) in SECTIONS.iter().enumerate() {
        if flags[i] {
            for &key in *keys {
                if let Some(value) = raw.get(key) {
                    merged[key] = value.clone();
                }
            }
        }
    }
    Ok(Selected {
        profile: parse(&merged)?,
        overrides: flags,
        inferred,
    })
}

// Only fixed components and decimal app IDs are passed to this helper.
// Open each component relative to an already-open directory. Do not
// traverse symlinks, block on a FIFO, read another user's report or load
// files of unbounded size.
fn open_node(root: &Path, parts: &[&str], directory: bool) -> Result<File, Issue> {
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_PATH | libc::O_CLOEXEC)
        .open(root)
        .map_err(map_io)?;
    for (index, &part) in parts.iter().enumerate() {
        if part.is_empty() || part.contains('/') || matches!(part, "." | "..") {
            return Err(Issue::Invalid);
        }
        let path = std::ffi::CString::new(part).map_err(|_| Issue::Invalid)?;
        let dir_flags = if directory || index + 1 < parts.len() {
            libc::O_DIRECTORY | libc::O_PATH
        } else {
            libc::O_RDONLY
        };
        let flags = dir_flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY;
        // SAFETY: file owns the directory fd, path is a live NUL-terminated
        // component and flags never include O_CREAT or O_TMPFILE.
        let fd = unsafe { libc::openat(file.as_raw_fd(), path.as_ptr(), flags) };
        if fd < 0 {
            return Err(map_io(io::Error::last_os_error()));
        }
        // SAFETY: successful openat returns a fresh, owned descriptor.
        file = unsafe { File::from_raw_fd(fd) };
    }
    Ok(file)
}

fn read(root: &Path, parts: &[&str]) -> Result<(Value, SystemTime, String), Issue> {
    let file = open_node(root, parts, false)?;
    let meta = file.metadata().map_err(map_io)?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !meta.is_file() || meta.len() > MAX_BYTES || meta.uid() != unsafe { libc::geteuid() } {
        return Err(Issue::Invalid);
    }
    let mut buffer = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut buffer).map_err(map_io)?;
    if buffer.len() as u64 > MAX_BYTES {
        return Err(Issue::Invalid);
    }
    Ok((
        serde_json::from_slice(&buffer).map_err(|_| Issue::Invalid)?,
        meta.modified().map_err(map_io)?,
        format!("{:x}", sha2::Sha256::digest(&buffer)),
    ))
}

fn map_io(error: io::Error) -> Issue {
    if error.kind() == io::ErrorKind::NotFound {
        Issue::Missing
    } else {
        Issue::Unreadable
    }
}

fn report(id: u32, value: Value, modified: SystemTime, now: SystemTime) -> Option<Sample> {
    let remaining = FRESH.checked_sub(now.duration_since(modified).ok()?)?;
    let r: Report = serde_json::from_value(value).ok()?;
    if id == 0
        || r.app_id != id.to_string()
        || remaining.is_zero()
        || ![r.native_fps, r.output_fps, r.output_frametime_p95_ms]
            .iter()
            .all(|v| (0.0..=100_000.0).contains(v))
        || ![r.render_width, r.render_height, r.output_width, r.output_height]
            .iter()
            .all(|v| (1..=32768).contains(v))
    {
        return None;
    }
    Some(Sample {
        report: r,
        expires: Instant::now() + remaining,
    })
}

fn sources<'a>(home: &'a Path, runtime: Option<&'a Path>) -> impl Iterator<Item = (&'a Path, &'static [&'static str])> {
    const CACHE: &[&str] = &[".cache", "lsfg-vk-sgsr", "live"];
    const RUN: &[&str] = &["lsfg-vk-sgsr", "live"];
    const TMP: &[&str] = &["lsfg-sgsr-live"];
    [
        Some((home, CACHE)),
        runtime.filter(|p| p.is_absolute()).map(|root| (root, RUN)),
        Some((Path::new("/tmp"), TMP)),
    ]
    .into_iter()
    .flatten()
}

pub(super) fn report_dirs<'a>(home: &'a Path, runtime: Option<&'a Path>) -> impl Iterator<Item = File> + 'a {
    sources(home, runtime).filter_map(|(root, parts)| {
        let dir = open_node(root, parts, true).ok()?;
        let meta = dir.metadata().ok()?;
        // SAFETY: geteuid has no arguments and cannot fail.
        (meta.is_dir() && meta.uid() == unsafe { libc::geteuid() }).then_some(dir)
    })
}

pub(super) fn telemetry(home: &Path, runtime: Option<&Path>, id: u32) -> Option<Sample> {
    let filename = format!("status-{id}.json");
    // Preserve the layer's per-app lookup order. Never read status-active.
    sources(home, runtime).find_map(|(root, parts)| {
        let mut path = parts.to_vec();
        path.push(filename.as_str());
        let (value, modified, _) = read(root, &path).ok()?;
        report(id, value, modified, SystemTime::now())
    })
}

pub(super) fn snapshot(id: Option<u32>) -> Result<Snapshot, Issue> {
    let dirs = directories::BaseDirs::new().ok_or(Issue::Unreadable)?;
    let home = dirs.home_dir();
    let id = id.filter(|x| *x != 0);
    let sample = id.and_then(|id| telemetry(home, dirs.runtime_dir(), id));
    let (global, game, revision) = profiles(home, id);
    Ok(Snapshot {
        global,
        game,
        sample,
        revision,
    })
}

type Profiles = (Result<Profile, Issue>, Option<Result<Selected, Issue>>, Option<Revision>);

// Keep the digest of the very bytes rendered in the drawer. Rereading here
// could allow a stale edit to overwrite a change made between the two reads.
fn profiles(home: &Path, id: Option<u32>) -> Profiles {
    let (base, _, hash) = match read(home, &[".config", "lsfg-vk-sgsr", "global.json"]) {
        Ok(file) => file,
        Err(issue) => return (Err(issue), None, None),
    };
    let global = parse(&base);
    if global.is_err() {
        return (global, None, None);
    }
    let mut revision = Revision { base: hash, game: None };
    let game =
        id.filter(|id| *id != 0).map(
            |id| match read(home, &[".config", "lsfg-vk-sgsr", "profiles", &format!("{id}.json")]) {
                Ok((stored, _, digest)) => {
                    revision.game = Some(digest);
                    select(&base, Some(&stored))
                }
                Err(Issue::Missing) => select(&base, None),
                Err(e) => Err(e),
            },
        );
    (global, game, Some(revision))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn global() -> Value {
        json!({
            "schema_version": 3, "fg_enabled": true, "multiplier": 2, "fg_backend": "lsfg",
            "odin_model": "r38_h1", "performance_mode": true, "fp16_enabled": true,
            "flow_scale": 0.75, "passthrough_only": false, "uncapped_present": false,
            "smooth_divisor_pacing": false, "low_latency_pacing": false, "phase_fifo_pacing": false,
            "sgsr_enabled": true, "sgsr_sharpness": 2, "sgsr_edge_dir": true,
            "scale_mode": "auto", "pipeline_order": "post_fg", "vela_override_sgsr": false,
            "cpu_boost_enabled": true, "thermal_target_c": 95, "steam_tamer_enabled": true,
            "dll_path": "never-display-this"
        })
    }

    #[test]
    fn independent_scopes_match_all_eight_combinations() {
        let base = global();
        for mask in 0..8 {
            let flags = [mask & 1 != 0, mask & 2 != 0, mask & 4 != 0];
            let game = json!({"schema_version":3, "override_lsfg":flags[0], "override_sgsr":flags[1],
                "override_opt":flags[2],"multiplier":3, "scale_mode":"810p", "thermal_target_c":null,
                "fg_backend":"odin", "steam_tamer_enabled":false, "sgsr_sharpness":1.1});
            let selected = select(&base, Some(&game)).unwrap();
            assert_eq!(selected.overrides, flags);
            assert!(!selected.inferred);
            let profile = selected.profile;
            assert_eq!(profile.multiplier, if flags[0] { 3 } else { 2 });
            assert_eq!(profile.fg_backend == "odin", flags[0]);
            assert_eq!(profile.scale_mode == "810p", flags[1]);
            assert_eq!(profile.sgsr_sharpness, if flags[1] { 1.1 } else { 2.0 });
            assert_eq!(profile.thermal_target_c.is_none(), flags[2]);
            assert_eq!(profile.steam_tamer_enabled, !flags[2]);
            assert!(!format!("{profile:?}").contains("never-display-this"));
        }
    }

    #[test]
    fn refuse_migration_and_distinguish_absence_from_inferred_flags() {
        let base = global();
        assert_eq!(select(&base, None).unwrap().overrides, [false; 3]);
        let same = select(&base, Some(&base)).unwrap();
        assert!(same.inferred);
        assert_eq!(same.overrides, [true, false, false]);
        let changed = json!({"schema_version":3, "sgsr_sharpness":2.0, "steam_tamer_enabled":false});
        assert_eq!(select(&base, Some(&changed)).unwrap().overrides, [false, false, true]);
        for raw in [json!({}), json!({"schema_version":2}), json!({"schema_version":4})] {
            assert_eq!(parse(&raw).unwrap_err(), Issue::Version);
            assert_eq!(select(&base, Some(&raw)).unwrap_err(), Issue::Version);
        }
        for raw in [
            json!({"schema_version":3, "override_lsfg":"true"}),
            json!({"schema_version":3, "override_sgsr":true, "sgsr_enabled":0}),
            json!({"schema_version":3, "multiplier":44}),
            json!({"schema_version":3, "scale_mode":"path"}),
        ] {
            assert_eq!(select(&base, Some(&raw)).unwrap_err(), Issue::Invalid);
        }
    }

    #[test]
    fn telemetry_requires_current_matching_title_and_valid_units() {
        let raw = json!({"app_id":"70300","native_fps":30.2,"output_fps":60.4,"output_frametime_p95_ms":19.1,
            "render_width":1280,"render_height":720,"output_width":1920,"output_height":1080,
            "fg_active":true,"sgsr_active":true,"passthrough_active":false,"vela_detected":false,"vela_yielded_sgsr":false});
        let now = SystemTime::now();
        let s = report(70300, raw.clone(), now, now).unwrap();
        assert_eq!(s.report.native_fps, 30.2);
        assert_eq!(s.report.output_fps, 60.4);
        assert!(s.report.actual_gen_frames.is_none());
        let mut counted = raw.clone();
        counted["actual_gen_frames"] = json!(173);
        counted["expected_gen_frames"] = json!(174);
        let counts = report(70300, counted, now, now).unwrap().report;
        assert_eq!(counts.actual_gen_frames.zip(counts.expected_gen_frames), Some((173, 174)));
        assert!(report(553420, raw.clone(), now, now).is_none());
        assert!(report(70300, raw.clone(), now - FRESH, now).is_none());
        assert!(report(70300, raw.clone(), now + FRESH, now).is_none());
        for (key, v) in [("app_id", json!("")), ("output_fps", json!(-1)), ("render_width", json!(0))] {
            let mut data = raw.clone();
            data[key] = v;
            assert!(report(70300, data, now, now).is_none());
        }
    }

    #[test]
    fn saved_settings_are_read_only_even_when_missing_old_or_unsafe() {
        let dir = std::env::temp_dir().join(format!(
            "aurora-lsfg-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir).unwrap();
        let config = dir.join(".config/lsfg-vk-sgsr");
        let folder = config.join("profiles");
        assert_eq!(profiles(&dir, None).0.unwrap_err(), Issue::Missing);
        assert!(!config.exists());
        fs::create_dir_all(&folder).unwrap();
        let file = config.join("global.json");
        let saved = serde_json::to_vec(&global()).unwrap();
        fs::write(&file, &saved).unwrap();
        let target = folder.join("3000000123.json");
        let old = br#"{"schema_version":1,"multiplier":4}"#;
        fs::write(&target, old).unwrap();
        assert_eq!(profiles(&dir, Some(3000000123)).1.unwrap().unwrap_err(), Issue::Version);
        assert_eq!(fs::read(&target).unwrap(), old);
        assert_eq!(fs::read(&file).unwrap(), saved);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        assert_eq!(profiles(&dir, Some(42)).1.unwrap().unwrap().overrides, [false; 3]);
        let revision = profiles(&dir, Some(42)).2.unwrap();
        assert_eq!(revision.game, None);
        assert_eq!(revision.base, format!("{:x}", sha2::Sha256::digest(&saved)));
        fs::write(folder.join("42.json"), &saved).unwrap();
        assert_eq!(profiles(&dir, Some(42)).2.unwrap().game, Some(revision.base));
        symlink(&file, folder.join("1.json")).unwrap();
        assert_eq!(profiles(&dir, Some(1)).1.unwrap().unwrap_err(), Issue::Unreadable);
        fs::write(folder.join("2.json"), vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        assert_eq!(profiles(&dir, Some(2)).1.unwrap().unwrap_err(), Issue::Invalid);
        assert!(read(&dir, &["..", "global.json"]).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
