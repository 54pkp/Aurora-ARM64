//! A Wine release is a constraint on an explicitly selected Proton's payload.
//! Never derive it from a registration/build name, execute a probe, or choose a carrier.
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Artifact {
    pub(super) version: String,
    name: String,
    dir: PathBuf,
    // device, inode, size and Linux ctime of every file used to establish the binding
    stamps: Vec<(u64, u64, u64, i64, i64)>,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn matches_selection(proof: &Artifact, version: &str, explicit_host: Option<&str>) -> bool {
    proof.version == version && explicit_host == Some(proof.name.as_str())
}

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn for_registered_host(_: &str) -> Option<Artifact> { None }

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn release(bytes: &[u8], prefix: &[u8]) -> Option<String> {
    let mut found = None;
    for i in bytes.iter().enumerate().filter_map(|(i, &b)| (b == prefix[0]).then_some(i)) {
        let Some(tail) = bytes[i..].strip_prefix(prefix) else { continue; };
        if i != 0 && (bytes[i-1].is_ascii_alphanumeric() || b"_./-".contains(&bytes[i-1])) { continue; }
        if !tail.first().is_some_and(u8::is_ascii_digit) { continue; }
        let n = tail.iter().position(|b| !b.is_ascii_digit() && *b != b'.').unwrap_or(tail.len());
        if n > 23 || tail.get(n).is_some_and(|b| !b.is_ascii_whitespace() && !b"\0\"',;)]".contains(b)) { return None; }
        let value = std::str::from_utf8(&tail[..n]).ok()?;
        let mut parts = 0;
        for part in value.split('.') {
            if part.is_empty() || part.len() > 5 || (part.len() > 1 && part.starts_with('0')) { return None; }
            parts += 1;
        }
        if !(2..=3).contains(&parts) || found.is_some_and(|old| old != value) { return None; }
        found = Some(value);
    }
    found.map(str::to_owned)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn agree(inf: &[u8], server: &[u8], ntdll: &[u8]) -> Option<String> {
    let decoded;
    let inf = if let Some(raw) = inf.strip_prefix(&[0xff, 0xfe]) {
        if raw.len() % 2 != 0 { return None; }
        decoded = String::from_utf16(&raw.chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).ok()?;
        decoded.as_bytes()
    } else { inf };
    let v = release(inf, b"Wine ")?;
    (release(server, b"Wine ").as_deref() == Some(v.as_str())
        && release(ntdll, b"wine-").as_deref() == Some(v.as_str())).then_some(v)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod native {
    use super::{agree, matches_selection, Artifact};
    use crate::launch::{private_arm64, runtime_config, UserOptions};
    use local::compat::CompatTool;
    use std::{ffi::{OsStr, OsString}, fs::{self, File, Metadata, OpenOptions}, io::Read,
        os::{fd::AsRawFd, unix::fs::{MetadataExt, OpenOptionsExt}}, path::{Path, PathBuf}, process::Command};

    const FILES: [(&str, bool); 5] = [("proton", true), ("files/bin-arm64/wine", true),
        ("files/bin-arm64/wineserver", true), ("files/lib/wine/aarch64-unix/ntdll.so", false),
        ("files/share/wine/wine.inf", false)];
    const LIMIT: u64 = 32 * 1024 * 1024;
    pub(in crate::launch) const DENIED: &str = "Selected Wine version is unavailable or conflicts with the per-game ARM64 Proton. Refresh the Wine selection or clear it.";
    type Stamp = (u64, u64, u64, i64, i64);
    fn stamp(m: &Metadata) -> Stamp { (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec()) }

    // Check the actual FD before opening for data. A replaced symlink, FIFO or
    // device cannot cause a read outside this registered carrier (or hang Play).
    fn open(dir: &Path, rel: &str, executable: bool) -> Option<(File, Stamp)> {
        let path = dir.join(rel);
        if fs::canonicalize(&path).ok()? != path { return None; }
        let pin = OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&path).ok()?;
        let fdpath = PathBuf::from(format!("/proc/self/fd/{}", pin.as_raw_fd()));
        let m = pin.metadata().ok()?;
        if fs::read_link(&fdpath).ok()? != path || !m.is_file() || m.len() == 0 || m.len() > LIMIT
            || !(m.uid() == 0 || m.uid() == unsafe { libc::geteuid() }) || m.mode() & 0o022 != 0
            || (executable && (m.mode() & 0o111 == 0 || m.mode() & 0o6000 != 0)) { return None; }
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(fdpath).ok()?;
        (stamp(&file.metadata().ok()?) == stamp(&m)).then_some((file, stamp(&m)))
    }

    fn payload(file: &File, expected: Stamp) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        file.take(expected.2 + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 == expected.2 && stamp(&file.metadata().ok()?) == expected).then_some(bytes)
    }

    fn inspect(tool: &CompatTool, fresh: bool) -> Option<Artifact> {
        static LAST: std::sync::Mutex<Option<Artifact>> = std::sync::Mutex::new(None);
        if !tool.is_arm64() || tool.runtime_app != Some(4_185_400) { return None; }
        let dir = fs::canonicalize(&tool.dir).ok()?;
        let (script, template) = tool.commandline()?;
        let args = crate::launch::expand_compat_tool_template_args(&template, "waitforexitandrun");
        // Never equate another installed tool or a naked Wine wrapper with Proton.
        if fs::canonicalize(script).ok()? != dir.join("proton") || args != ["waitforexitandrun"] { return None; }
        let pins: Vec<_> = FILES.iter().map(|(rel, x)| open(&dir, rel, *x)).collect::<Option<_>>()?;
        let stamps = pins.iter().map(|p| p.1).collect::<Vec<_>>();
        if !fresh {
            if let Some(old) = LAST.lock().ok()?.as_ref().filter(|p| p.name == tool.name && p.dir == dir && p.stamps == stamps) {
                return Some(old.clone());
            }
        }
        let loader = payload(&pins[1].0, pins[1].1)?;
        let server = payload(&pins[2].0, pins[2].1)?;
        let ntdll = payload(&pins[3].0, pins[3].1)?;
        if !private_arm64::native_payload(&loader) || !private_arm64::native_payload(&server)
            || !private_arm64::shared_payload(&ntdll) { return None; }
        let version = agree(&payload(&pins[4].0, pins[4].1)?, &server, &ntdll)?;
        // Reopen all named paths together after parsing; an update cannot mix generations.
        for ((rel, exec), old) in FILES.iter().zip(&stamps) { if open(&dir, rel, *exec)?.1 != *old { return None; } }
        let proof = Artifact { name: tool.name.clone(), dir, version, stamps };
        *LAST.lock().ok()? = Some(proof.clone());
        Some(proof)
    }

    pub(in crate::launch) fn for_registered_host(name: &str) -> Option<Artifact> { registered(name, false) }

    fn registered(name: &str, fresh: bool) -> Option<Artifact> {
        let root = local::find_steam_root()?;
        let tool = local::compat::named_tool(&root, name)?;
        if tool.name != name { return None; } // not a display alias, global default or inferred host
        inspect(&tool, fresh)
    }

    pub(in crate::launch) fn validate_plan(app: model::AppId, tool: Option<&CompatTool>, runtime: Option<&Path>) -> Result<(), String> {
        let Some(version) = runtime_config::required_wine_version(app).map_err(|_| DENIED)? else { return Ok(()); };
        let name = crate::launch::app_proton(app).ok_or(DENIED)?;
        let tool = tool.filter(|t| t.name == name && runtime.is_some()).ok_or(DENIED)?;
        if inspect(tool, false).is_some_and(|p| matches_selection(&p, &version, Some(&name))) { Ok(()) } else { Err(DENIED.into()) }
    }

    pub(in crate::launch) fn binding(app: model::AppId) -> Result<Option<Artifact>, String> { current(app, false) }

    fn current(app: model::AppId, fresh: bool) -> Result<Option<Artifact>, String> {
        let Some(version) = runtime_config::required_wine_version(app).map_err(|_| DENIED)? else { return Ok(None); };
        let selected = crate::launch::app_proton(app);
        let pin = selected.as_deref().and_then(|n| registered(n, fresh))
            .filter(|p| matches_selection(p, &version, selected.as_deref())).ok_or(DENIED)?;
        Ok(Some(pin))
    }

    fn env(cmd: &Command, key: &str) -> Option<OsString> {
        match cmd.get_envs().find(|(k, _)| k == &OsStr::new(key)) {
            Some((_, v)) => v.map(OsStr::to_owned),
            None => std::env::var_os(key),
        }
    }

    pub(in crate::launch) fn check_options(pin: Option<&Artifact>, opts: &UserOptions) -> Result<(), String> {
        if pin.is_none() { return Ok(()); }
        // A user command wrapper or a different guest cannot attest this binding.
        if !opts.wrapper.is_empty() || opts.env.iter().any(|(k, v)|
            k == "WINELOADER" || k == "WINESERVER" || k == "WINEDLLPATH" || (k == "PROTON_USE_ARM64" && v != "1"))
        { return Err(DENIED.into()); }
        Ok(())
    }

    pub(in crate::launch) fn recheck(app: model::AppId, initial: Option<&Artifact>, cmd: &Command) -> Result<(), String> {
        if current(app, true)?.as_ref() != initial { return Err(DENIED.into()); }
        let Some(pin) = initial else { return Ok(()); };
        if env(cmd, "PROTON_USE_ARM64").as_deref() != Some(OsStr::new("1"))
            || ["WINELOADER", "WINESERVER", "WINEDLLPATH"].iter().any(|k| env(cmd, k).is_some()) { return Err(DENIED.into()); }
        // finish() may add a product-owned outer wrapper; preserve the SLR verb,
        // separator and actual carrier's fixed script as one ordered sequence.
        let argv: Vec<_> = cmd.get_args().collect();
        let routes: Vec<_> = argv.windows(4).filter(|a| a[0] == OsStr::new("--verb=waitforexitandrun")
            && a[1] == OsStr::new("--") && a[3] == OsStr::new("waitforexitandrun")).collect();
        if routes.len() != 1 || fs::canonicalize(routes[0][2]).ok().as_deref() != Some(pin.dir.join("proton").as_path()) { return Err(DENIED.into()); }
        Ok(())
    }
    #[cfg(test)]
    #[test]
    fn version_file_under_spaced_carrier_is_absent_then_readable_after_restore() {
        let tmp = tempfile::Builder::new().prefix("Proton metadata ").tempdir().unwrap();
        let dir = fs::canonicalize(tmp.path()).unwrap();
        let (rel, executable) = FILES[4];
        let entry = dir.join(rel);
        fs::create_dir_all(entry.parent().unwrap()).unwrap();
        assert!(open(&dir, rel, executable).is_none());
        let bytes = b"; Wine 11.0\n";
        fs::write(&entry, bytes).unwrap();
        let (file, stamp) = open(&dir, rel, executable).expect("space is part of the carrier path");
        assert_eq!(payload(&file, stamp).as_deref(), Some(bytes.as_slice()));
        assert_eq!(agree(bytes, b"Wine 11.0", b"wine-11.0").as_deref(), Some("11.0"));
        fs::remove_file(&entry).unwrap();
        assert!(open(&dir, rel, executable).is_none(), "a prior successful read is not a current file");
        let updated = b"; Wine 11.1\n";
        fs::write(&entry, updated).unwrap();
        let (file, stamp) = open(&dir, rel, executable).unwrap();
        let contents = payload(&file, stamp).unwrap();
        assert!(agree(&contents, b"Wine 11.0", b"wine-11.0").is_none());
        assert_eq!(agree(&contents, b"Wine 11.1", b"wine-11.1").as_deref(), Some("11.1"));
    }

}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(super) use native::{binding, check_options, for_registered_host, recheck, validate_plan, DENIED};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_pin_never_selects_a_carrier_or_accepts_a_version_mismatch() {
        let p = Artifact { version: "11.0".into(), name: "GE-Proton11-7-aarch64".into(), dir: PathBuf::from("fixture"), stamps: vec![] };
        assert!(matches_selection(&p, "11.0", Some("GE-Proton11-7-aarch64")));
        assert!(!matches_selection(&p, "10.0", Some("GE-Proton11-7-aarch64")));
        assert!(!matches_selection(&p, "11.0", None));
        assert!(!matches_selection(&p, "11.0", Some("different-carrier-with-the-same-wine")));
    }

    #[test]
    fn official_release_from_independent_sources_not_host_name() {
        assert_eq!(agree(b"\"Wine 11.0\"", b"\0Wine 11.0\n", b"\0wine-11.0\0").as_deref(), Some("11.0"));
        assert!(agree(b"GE-Proton11-7", b"Wine 11.0", b"wine-11.0").is_none());
        assert!(agree(b"Wine 11.0", b"Wine 11.1", b"wine-11.0").is_none());
        assert!(agree(b"Wine 11.0", b"Wine 11.0", b"wine-11.0-rc1").is_none());
        assert!(agree(b"Wine 11.0; Wine 10.0", b"Wine 11.0", b"wine-11.0").is_none());
        assert!(agree(b"Wine 11.0", b"", b"wine-11.0").is_none());
    }

    #[test]
    fn metadata_label_uses_utf16_inf_and_not_spaced_carrier_display() {
        let carrier = "Fixture Proton 99 ARM64";
        let directory = PathBuf::from("fixture library").join(carrier);
        let mut inf = vec![0xff, 0xfe];
        inf.extend("; Métadonnées\r\n\"Wine 11.0\"\r\n".encode_utf16().flat_map(u16::to_le_bytes));
        let version = agree(&inf, b"\0Wine 11.0\0", b"\0wine-11.0\0").expect("the three native sources agree");
        let p = Artifact { version, name: carrier.into(), dir: directory, stamps: vec![] };
        assert_eq!(p.version, "11.0");
        assert!(matches_selection(&p, "11.0", Some(carrier)));
        assert!(!matches_selection(&p, "11.0", Some("Fixture Proton 99 ARM64 ")));
        assert!(!matches_selection(&p, "99.0", Some(carrier)));
    }

    #[test]
    fn missing_or_truncated_inf_never_inherits_a_label_from_the_payload_or_name() {
        let server = b"\0Wine 11.0\0";
        let ntdll = b"\0wine-11.0\0";
        for inf in [b"".as_slice(), b"[Version]\r\n", b"Fixture Proton 11.0 ARM64", b"\xff\xfeW\x00i"] {
            assert_eq!(agree(inf, server, ntdll), None, "unverified metadata: {inf:?}");
        }
        assert_eq!(agree(b"Wine 11.0\n", server, ntdll).as_deref(), Some("11.0"));
    }
}
