//! Shared measured-rate conversion and trusted status-file I/O for the HUD and Decky host.

/// The standalone HUD may use an old producer during an AppID's first
/// observed launch. After a same-app handoff, mtime cannot identify which
/// process wrote that shared slot, even if the writes are fresh and advancing.
/// Keep that boundary across hide, output changes, and intervening titles.
#[cfg(any(test, target_os = "linux"))]
#[derive(Default)]
pub(super) struct LegacyLayerLaunches(std::collections::BTreeMap<u32, Option<u64>>);

#[cfg(any(test, target_os = "linux"))]
impl LegacyLayerLaunches {
    pub(super) fn observe(&mut self, (app, revision): (u32, u64)) {
        let first = self.0.entry(app).or_insert(Some(revision));
        if *first != Some(revision) {
            *first = None;
        }
    }

    /// A fresh revision-bearing receipt proves this slot can carry ownership.
    /// A later revisionless writer cannot downgrade that proof, even if the
    /// sampler missed the prior process or recreates its output scope.
    pub(super) fn require_versioned(&mut self, app: u32) {
        self.0.insert(app, None);
    }

    pub(super) fn allows(&self, (app, revision): (u32, u64)) -> bool {
        self.0.get(&app).copied().flatten() == Some(revision)
    }
}

/// Shared conversion for independently measured real/output rates. Never
/// interpret a configuration multiple, target refresh, or counter as FPS.
#[cfg(any(test, target_os = "linux"))]
pub(crate) fn measured_layer_mfps(fps: f64) -> Option<u32> {
    (fps.is_finite() && (0.0..=9999.0).contains(&fps)).then(|| {
        // Preserve the distinction between a tiny measured rate and real zero.
        let mfps = (fps * 1000.0).round() as u32;
        if fps > 0.0 { mfps.max(1) } else { 0 }
    })
}

/// An egid match alone does not prove a private group: shared primary groups
/// and named POSIX ACL writers must not be allowed to supply measurements.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn trusted_mode(uid: u32, gid: u32, mode: u32, euid: u32, egid: u32,
    private_group_no_acl: impl FnOnce() -> bool) -> bool {
    uid == euid && mode & 0o002 == 0
        && (mode & 0o020 == 0 || (gid == egid && private_group_no_acl()))
}

#[cfg(any(test, target_os = "linux"))]
pub(super) fn local_user_private_group(nss: &str, passwd: &str, groups: &str, uid: u32, gid: u32) -> bool {
    // Flat files can establish exclusive membership only when they are the authoritative
    // account source. Non-local or ambiguous NSS configurations keep the owner-write rule.
    for key in ["passwd", "group", "initgroups"] {
        let mut rows = nss.lines().filter_map(|line| {
            let (name, providers) = line.split('#').next()?.split_once(':')?;
            (name.trim() == key).then_some(providers.trim())
        });
        match (key, rows.next(), rows.next()) {
            ("initgroups", None, None) | (_, Some("files"), None) => {}
            _ => return false,
        }
    }
    let mut owner = None;
    for row in passwd.lines().filter(|r| !r.is_empty() && !r.starts_with('#')) {
        let mut f = row.split(':');
        let (Some(name), Some(_), Some(id), Some(primary)) = (f.next(), f.next(), f.next(), f.next()) else { return false };
        let (Ok(id), Ok(primary)) = (id.parse::<u32>(), primary.parse::<u32>()) else { return false };
        if primary == gid || id == uid {
            if id != uid || primary != gid || name.is_empty() || owner.replace(name).is_some() { return false; }
        }
    }
    let Some(owner) = owner else { return false };
    let mut found = false;
    for row in groups.lines().filter(|r| !r.is_empty() && !r.starts_with('#')) {
        let mut f = row.split(':');
        let (Some(name), Some(_), Some(id), Some(members)) = (f.next(), f.next(), f.next(), f.next()) else { return false };
        let Ok(id) = id.parse::<u32>() else { return false };
        if name == owner || id == gid {
            if found || name != owner || id != gid || f.next().is_some()
                || (!members.is_empty() && !members.split(',').all(|member| member == owner)) { return false; }
            found = true;
        }
    }
    found
}

#[cfg(target_os = "linux")]
fn private_local_group(uid: u32, gid: u32) -> bool {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    fn system_file(path: &str) -> Option<String> {
        let f = std::fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC).open(path).ok()?;
        let meta = f.metadata().ok()?;
        if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 { return None; }
        const LIMIT: u64 = 1024 * 1024;
        if meta.len() > LIMIT { return None; }
        let mut text = String::new();
        f.take(LIMIT + 1).read_to_string(&mut text).ok()?;
        (text.len() as u64 <= LIMIT).then_some(text)
    }
    let verified = || Some(local_user_private_group(&system_file("/etc/nsswitch.conf")?,
        &system_file("/etc/passwd")?, &system_file("/etc/group")?, uid, gid));
    verified() == Some(true)
}

#[cfg(target_os = "linux")]
fn no_extended_access_acl(file: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor is live and a zero-length buffer only asks for the attribute size.
    let result = unsafe { libc::fgetxattr(file.as_raw_fd(), c"system.posix_acl_access".as_ptr(), std::ptr::null_mut(), 0) };
    result < 0 && matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ENODATA | libc::EOPNOTSUPP))
}

/// Canonical per-app producer sample, kept separate from consumer scope and
/// presentation. Both native HUD/QAM and the approved Decky host snapshot use
/// this bounded, trusted file read; each proves its own observation window.
#[cfg(target_os = "linux")]
pub(crate) fn read_layer_status_bytes(
    app: u32, since: std::time::SystemTime, max_age: std::time::Duration,
) -> Option<(std::time::SystemTime, Vec<u8>)> {
    use std::fs::OpenOptions;
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::time::SystemTime;

    if app == 0 { return None; }
    // Anchor both opens on file descriptors, do not follow links, and never
    // read pipes/devices or a file owned by another user.
    let dir = OpenOptions::new().read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/tmp/lsfg-sgsr-live").ok()?;
    // SAFETY: geteuid and getegid have no preconditions.
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    // Usually neither file is group writable; do not touch account data in that case.
    let private = std::cell::OnceCell::new();
    let trusted = |f: &std::fs::File, m: &std::fs::Metadata| trusted_mode(m.uid(), m.gid(), m.mode(), uid, gid, ||
        *private.get_or_init(|| private_local_group(uid, gid)) && no_extended_access_acl(f));
    let dm = dir.metadata().ok()?;
    if !dm.is_dir() || !trusted(&dir, &dm) { return None; }
    let path = format!("/proc/self/fd/{}/status-{app}.json", dir.as_raw_fd());
    let file = OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path).ok()?;
    let m = file.metadata().ok()?;
    let when = m.modified().ok()?;
    if !m.is_file() || !trusted(&file, &m) || m.len() > 128 * 1024
        || when < since || SystemTime::now().duration_since(when).ok()? > max_age
    { return None; }
    let mut raw = Vec::new();
    (&file).take(128 * 1024 + 1).read_to_end(&mut raw).ok()?;
    // Refuse a mixed snapshot if the producer or its permissions changed during the read.
    let end = file.metadata().ok()?;
    if end.len() != m.len() || end.ctime() != m.ctime() || end.ctime_nsec() != m.ctime_nsec()
        || end.modified().ok()? != when { return None; }
    if raw.len() > 128 * 1024 { return None; }
    Some((when, raw))
}


#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{parse_current_file, parse_layer_report, HUD_MAX_AGE};
    use std::time::{Duration, Instant, UNIX_EPOCH};

    #[test]
    fn m54g_versioned_evidence_survives_unobserved_gap_relaunch_and_interleaved_app() {
        let a = (42, 8);
        let restarted = (42, 9);
        let b = (43, 8);
        let mut history = LegacyLayerLaunches::default();
        let since = UNIX_EPOCH + Duration::from_secs(100);
        let stamp = since + Duration::from_secs(2);
        let typed = br#"{"app_id":"42","launch_revision":8,"fg_active":true,"multiplier":2,"native_fps":23.976,"output_fps":47.808,"actual_gen_frames":20}"#;
        let legacy = br#"{"app_id":"42","fg_active":true,"multiplier":2,"native_fps":25,"output_fps":50,"actual_gen_frames":21}"#;
        let now = Instant::now();
        let elapsed = HUD_MAX_AGE - Duration::from_millis(1);
        let wall = stamp + elapsed;
        let proof = parse_current_file(typed, a, since, stamp, wall).unwrap()
            .seal_sample(stamp, wall, now).unwrap();
        assert!(!proof.legacy && proof.fresh_at(stamp, wall, now));
        assert_eq!((proof.native_mfps, proof.output_mfps),
            (Some(23_976), Some(47_808)), "configured 2x is not a measured rate");

        // A revision-bearing receipt can be the first evidence available
        // to this layer helper. It must permanently prohibit a later
        // revisionless downgrade even before the first scope observation.
        history.require_versioned(a.0);
        history.observe(a);
        assert!(!history.allows(a), "versioned ownership is not lost before first observation");
        assert!(parse_current_file(legacy, a, since, stamp, wall).unwrap().legacy);
        // Parser time validity alone is not ownership; history rejects it.
        assert!(!history.allows(a));

        // Merely browsing (no observe call) cannot create a proof, and a
        // second title can have its own first-legacy window without
        // erasing the previous title's versioned-only history.
        assert!(!history.allows(b));
        history.observe(b);
        assert!(history.allows(b));
        history.observe(a);
        assert!(!history.allows(a));
        history.observe(restarted);
        assert!(!history.allows(restarted));
        assert!(!history.allows(a));
        assert!(history.allows(b));
        assert!(parse_current_file(typed, restarted, since, stamp, wall).is_none(),
            "late old revision cannot be read as a restarted app");
        assert!(parse_current_file(typed, b, since, stamp, wall).is_none());

        // The last millisecond of validity may never be renewed by
        // repaints or a wall-clock rollback. The real seal is monotonic.
        // A 100ns step is representable on both Windows FILETIME and Linux.
        assert!(proof.fresh_at(stamp, stamp + HUD_MAX_AGE, now + Duration::from_millis(1)));
        assert!(!proof.fresh_at(stamp, stamp + HUD_MAX_AGE + Duration::from_nanos(100), now));
        assert!(!proof.fresh_at(stamp, stamp, now + Duration::from_millis(2)));
        assert!(!proof.fresh_at(stamp, stamp - Duration::from_nanos(100), now));
        assert!(parse_current_file(typed, a, since, stamp,
            stamp + HUD_MAX_AGE + Duration::from_nanos(100)).is_none());

        // A first legacy-only title also loses that privilege at handoff
        // and must not regain it through A→B→A revision reuse.
        let b_restart = (b.0, b.1 + 1);
        history.observe(b_restart);
        history.observe(a);
        history.observe(b);
        assert!(!history.allows(b));
        assert!(!history.allows(b_restart));
        assert!(!history.allows(a));
    }

    #[test]
    fn m54g_nondefault_measured_rates_keep_tiny_output_separate_from_zero_native() {
        let key = (42, 8);
        for (input, expected) in [
            (0.0, Some(0)), (-0.0, Some(0)), (0.000_01, Some(1)),
            (0.001_49, Some(1)), (23.976, Some(23_976)),
            (47.807_6, Some(47_808)), (9999.0, Some(9_999_000)),
            (9999.001, None), (-0.000_01, None), (f64::NAN, None), (f64::INFINITY, None),
        ] {
            assert_eq!(measured_layer_mfps(input), expected);
        }
        let slow = parse_layer_report(
            br#"{"app_id":"42","launch_revision":8,"fg_active":true,"multiplier":2,"native_fps":0,"output_fps":0.00001,"actual_gen_frames":0}"#,
            key).unwrap();
        assert_eq!((slow.native_mfps, slow.output_mfps, slow.generated_count),
            (Some(0), Some(1), Some(0)));
        let missing = parse_layer_report(
            br#"{"app_id":"42","launch_revision":8,"fg_active":true,"multiplier":2,"output_fps":47.8076}"#,
            key).unwrap();
        assert_eq!((missing.native_mfps, missing.output_mfps, missing.generated_count),
            (None, Some(47_808), None));
        let bypass = parse_layer_report(
            br#"{"app_id":"42","launch_revision":8,"fg_active":true,"passthrough_active":true,"multiplier":2,"native_fps":23.976,"output_fps":47.8076,"actual_gen_frames":25}"#,
            key).unwrap();
        assert_eq!((bypass.native_mfps, bypass.output_mfps, bypass.generated_count),
            (Some(23_976), Some(47_808), None));
    }
}
